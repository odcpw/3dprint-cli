//! Immutable semantic feature declarations; membership stays in exact source selections.
use super::document::{
    DocumentManifest, RevisionRecord, invalid_document, valid_digest, valid_revision,
};
use super::mesh::{ModelError, ModelResult};
use super::observation::ModelBinding;
use super::select_store::{self, SelectionRef, SelectionStoreLimits};
use super::store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeatureLimits {
    pub selection: SelectionStoreLimits,
    pub max_features: usize,
    pub max_selections_per_feature: usize,
    /// Declaration: per feature. Resolve/carry: AGGREGATE over every retained output set.
    pub max_total_faces: u64,
    pub max_elapsed_ms: u64,
    /// FM03 resolve/carry: aggregate working bytes of every retained set plus transient
    /// union, member and pin buffers. New field; serde default keeps old requests valid.
    pub max_working_bytes: u64,
}
impl Default for FeatureLimits {
    fn default() -> Self {
        Self {
            selection: SelectionStoreLimits::default(),
            max_features: 4096,
            max_selections_per_feature: 64,
            max_total_faces: 5_000_000,
            max_elapsed_ms: 60_000,
            max_working_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureInput {
    #[serde(default)]
    pub constraints: Vec<super::intent::FeatureConstraint>,
    #[serde(default)]
    pub source_bindings: Vec<super::intent::FeatureSourceBinding>,
    pub name: String,
    pub selections: Vec<String>,
    pub protect: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
}

/// Saved alongside each selection reference in the revision. The hash covers
/// the compared all-buffer/all-instance/all-appearance identity inventory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CarryProof {
    pub source: ModelBinding,
    pub parent: ModelBinding,
    pub inventory_sha256: String,
    pub mesh_count: u64,
    pub object_count: u64,
    pub material_count: u64,
    pub texture_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureDeclaration {
    #[serde(default)]
    pub constraints: Vec<super::intent::FeatureConstraint>,
    #[serde(default)]
    pub source_bindings: Vec<super::intent::FeatureSourceBinding>,
    pub id: String,
    pub name: String,
    pub selections: Vec<SelectionRef>,
    pub carry: Vec<CarryProof>,
    pub protect: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    /// Explicit revisions of this declaration (rename, re-select, protection or kind change),
    /// oldest first. The feature ID never changes; each entry keeps what it replaced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisions: Vec<FeatureRevisionRecord>,
}

/// What one explicit feature revision replaced, bound to the revision it was applied on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureRevisionRecord {
    pub at: ModelBinding,
    pub reason: String,
    /// Recorded only for a separately confirmed change to existing protection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protection_change_sha256: Option<String>,
    pub changed: Vec<String>,
    pub previous_name: String,
    pub previous_protect: bool,
    #[serde(default)]
    pub previous_kind: Option<String>,
    #[serde(default)]
    pub previous_description: Option<String>,
    pub previous_selections: Vec<SelectionRef>,
    /// The carried/unresolved state the revision replaced, when re-selection dropped it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_state: Option<Box<FeatureState>>,
}

/// An explicit revision of one existing feature (`3dp/model-feature-revise-request/1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureRevisionInput {
    /// Current name of the feature to revise.
    pub feature: String,
    /// Why (the conversation's instruction); recorded in the lineage.
    pub reason: String,
    #[serde(default)]
    pub rename: Option<String>,
    #[serde(default)]
    pub protect: Option<bool>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// Replace the membership with these stored selections on the current geometry.
    #[serde(default)]
    pub selections: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeaturePublication {
    pub model: ModelBinding,
    pub feature: FeatureDeclaration,
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("feature_invalid", message, 2);
    e.field = Some(field.into());
    e
}
fn changed(message: impl Into<String>) -> ModelError {
    ModelError::new("model_artifact_changed", message, 5)
}
fn budget(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("feature_budget_exceeded", message, 2);
    e.field = Some(field.into());
    e
}
fn check_time(start: Instant, limits: &FeatureLimits) -> ModelResult<()> {
    if limits
        .selection
        .cancellation
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
    {
        return Err(ModelError::new(
            "selection_cancelled",
            "Feature declaration cancelled.",
            130,
        ));
    }
    if start.elapsed() > Duration::from_millis(limits.max_elapsed_ms) {
        return Err(budget(
            "max_elapsed_ms",
            "Feature declaration time budget exhausted.",
        ));
    }
    Ok(())
}
fn validate_input(input: &FeatureInput, limits: &FeatureLimits) -> ModelResult<()> {
    super::intent::validate_feature_constraints(&input.constraints, 64)?;
    super::intent::validate_feature_source_bindings(&input.source_bindings, 64)?;
    if input.name.trim() != input.name
        || input.name.is_empty()
        || input.name.len() > 160
        || input.name.chars().any(char::is_control)
    {
        return Err(invalid(
            "name",
            "Feature name must be nonempty, trimmed, printable and at most 160 bytes.",
        ));
    }
    if input.selections.is_empty() || input.selections.len() > limits.max_selections_per_feature {
        return Err(invalid(
            "selections",
            "Feature needs 1..max_selections_per_feature stored selections.",
        ));
    }
    if input
        .description
        .as_ref()
        .is_some_and(|x| x.len() > 1024 || x.chars().any(char::is_control))
    {
        return Err(invalid(
            "description",
            "Description must be printable and at most 1024 bytes.",
        ));
    }
    if input
        .kind
        .as_ref()
        .is_some_and(|x| x.is_empty() || x.len() > 80 || x.chars().any(char::is_control))
    {
        return Err(invalid(
            "kind",
            "Kind must be printable and at most 80 bytes.",
        ));
    }
    let mut handles = BTreeSet::new();
    if input
        .selections
        .iter()
        .any(|id| !handles.insert(id.as_str()))
    {
        return Err(invalid("selections", "Duplicate selection handle."));
    }
    Ok(())
}

#[derive(Serialize)]
struct IdentityInventory<'a> {
    source_format: &'a str,
    source_blob: &'a super::document::BufferRef,
    counts: &'a super::document::AssetCounts,
    meshes: &'a [super::document::MeshRecord],
    objects: &'a [super::mesh::ModelObject],
    materials: &'a [super::mesh::Material],
    textures: &'a [super::document::TextureRecord],
    source_to_mm_z_up: &'a super::mesh::Matrix4,
    normalization: &'a super::mesh::Matrix4,
}
fn inventory(record: &RevisionRecord) -> IdentityInventory<'_> {
    IdentityInventory {
        source_format: &record.source.format,
        source_blob: &record.source.blob,
        counts: &record.counts,
        meshes: &record.meshes,
        objects: &record.objects,
        materials: &record.materials,
        textures: &record.textures,
        source_to_mm_z_up: &record.source_to_mm_z_up,
        normalization: &record.normalization,
    }
}
fn inventory_bytes(record: &RevisionRecord) -> ModelResult<Vec<u8>> {
    serde_json::to_vec(&inventory(record)).map_err(|e| {
        invalid(
            "selections",
            format!("Cannot encode identity inventory: {e}"),
        )
    })
}

/// Exact serialized inventory equality covers every mesh BufferRef, all object
/// identities/transforms and material/texture definitions. Hash equality alone
/// is never used as the proof: equal bytes are checked before a digest is made.
pub fn prove_carry(
    source_binding: &ModelBinding,
    source: &RevisionRecord,
    parent_binding: &ModelBinding,
    parent: &RevisionRecord,
) -> ModelResult<CarryProof> {
    if source.document_id != parent.document_id
        || source.document_id != source_binding.document_id
        || parent.document_id != parent_binding.document_id
        || source.revision != source_binding.revision
        || parent.revision != parent_binding.revision
        || !valid_digest(&source_binding.revision_sha256)
        || !valid_digest(&parent_binding.revision_sha256)
    {
        return Err(changed(
            "Selection and parent revision identities disagree.",
        ));
    }
    let from = inventory_bytes(source)?;
    let to = inventory_bytes(parent)?;
    if from != to {
        return Err(changed(
            "Selection's source geometry, attributes or instances differ from feature parent.",
        ));
    }
    Ok(CarryProof {
        source: source_binding.clone(),
        parent: parent_binding.clone(),
        inventory_sha256: crate::evidence::hex_lower(&Sha256::digest(&from)),
        mesh_count: parent.meshes.len() as u64,
        object_count: parent.objects.len() as u64,
        material_count: parent.materials.len() as u64,
        texture_count: parent.textures.len() as u64,
    })
}
fn binding(manifest: &DocumentManifest, revision: &str) -> ModelResult<ModelBinding> {
    let reference = manifest
        .revisions
        .get(revision)
        .ok_or_else(|| changed("Revision missing from head manifest."))?;
    Ok(ModelBinding {
        document_id: manifest.document_id.clone(),
        revision: revision.into(),
        revision_sha256: reference.sha256.clone(),
    })
}
fn next_feature_id(features: &[FeatureDeclaration], max_features: usize) -> ModelResult<String> {
    if features.len() >= max_features {
        return Err(budget("max_features", "Feature count limit reached."));
    }
    let mut highest = 0u64;
    let mut seen = BTreeSet::new();
    for feature in features {
        let digits = feature
            .id
            .strip_prefix('f')
            .ok_or_else(|| changed("Existing feature id is malformed."))?;
        let number = digits
            .parse::<u64>()
            .map_err(|_| changed("Existing feature id is malformed."))?;
        if number == 0 || !seen.insert(number) {
            return Err(changed("Existing feature ids are duplicated or invalid."));
        }
        highest = highest.max(number);
    }
    let next = highest
        .checked_add(1)
        .ok_or_else(|| budget("max_features", "Feature id overflow."))?;
    Ok(format!("f{next:04}"))
}

/// Cheap structural validation on every revision reopen. Referenced selection
/// bytes are checked by the selection reader when a feature is consumed.
pub(crate) fn validate_stored_features(record: &RevisionRecord) -> ModelResult<()> {
    if record.features.len() > 4096 || (record.parent.is_none() && !record.features.is_empty()) {
        return Err(invalid_document(
            "Invalid feature count or feature ancestry.",
        ));
    }
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut total_constraints = 0usize;
    for feature in &record.features {
        super::intent::validate_feature_constraints(&feature.constraints, 64)?;
        super::intent::validate_feature_source_bindings(&feature.source_bindings, 64)?;
        total_constraints = total_constraints
            .checked_add(feature.constraints.len())
            .and_then(|n| n.checked_add(feature.source_bindings.len()))
            .filter(|n| *n <= 8192)
            .ok_or_else(|| invalid_document("Stored feature constraints exceed 8192"))?;
        let digits = feature
            .id
            .strip_prefix('f')
            .ok_or_else(|| invalid_document("Invalid feature id."))?;
        if !(4..=20).contains(&digits.len())
            || !digits.bytes().all(|b| b.is_ascii_digit())
            || (digits.len() > 4 && digits.starts_with('0'))
            || !digits.parse::<u64>().is_ok_and(|n| n != 0)
            || !ids.insert(&feature.id)
            || !names.insert(&feature.name)
            || feature.name.is_empty()
            || feature.name.len() > 160
            || feature.selections.is_empty()
            || feature.selections.len() > 64
            || feature.selections.len() != feature.carry.len()
        {
            return Err(invalid_document(
                "Invalid, duplicate or unbound feature declaration.",
            ));
        }
        for (selection, proof) in feature.selections.iter().zip(&feature.carry) {
            if !select_store::valid_handle(&selection.id)
                || !valid_digest(&selection.record_sha256)
                || !valid_digest(&selection.membership_sha256)
                || !valid_digest(&selection.model.revision_sha256)
                || !valid_revision(&selection.model.revision)
                || selection.model.document_id != record.document_id
                || proof.source != selection.model
                || proof.parent.document_id != record.document_id
                || !valid_revision(&proof.parent.revision)
                || !valid_digest(&proof.parent.revision_sha256)
                || !valid_digest(&proof.inventory_sha256)
            {
                return Err(invalid_document(
                    "Feature selection or carry proof is malformed.",
                ));
            }
        }
    }
    Ok(())
}

/// The store helper acquires the SAME document lock used by selection save,
/// rereads the exact head, runs this closure, and atomically publishes a new
/// metadata revision. The source buffers are never rewritten here.
pub fn declare_feature(
    document: &Path,
    expected_parent: &ModelBinding,
    input: FeatureInput,
    limits: &FeatureLimits,
) -> ModelResult<FeaturePublication> {
    validate_input(&input, limits)?;
    let start = Instant::now();
    let mut published: Option<FeatureDeclaration> = None;
    let model = store::publish_metadata_revision(
        document,
        expected_parent,
        |manifest, parent| {
            check_time(start, limits)?;
            if parent.features.iter().any(|f| f.name == input.name) {
                return Err(invalid(
                    "name",
                    "Feature name already exists in the expected parent.",
                ));
            }
            let parent_binding = binding(manifest, &parent.revision)?;
            if &parent_binding != expected_parent {
                return Err(changed("Expected parent is no longer the document head."));
            }
            if !input.source_bindings.is_empty() {
                let metadata = super::transaction_budget::json_reserve(
                    parent,
                    super::document::MAX_MANIFEST_BYTES,
                )?;
                let available = limits
                    .max_working_bytes
                    .checked_sub(metadata.peak_bytes)
                    .filter(|value| *value > 0)
                    .ok_or_else(|| {
                        budget(
                            "max_working_bytes",
                            "No remaining allowance for source-binding verification.",
                        )
                    })?;
                let remaining_ms = limits
                    .max_elapsed_ms
                    .saturating_sub(start.elapsed().as_millis().min(u64::MAX as u128) as u64);
                if remaining_ms == 0 {
                    return Err(budget(
                        "max_elapsed_ms",
                        "Feature declaration deadline exhausted.",
                    ));
                }
                let mut intent_limits = super::intent::IntentLimits {
                    max_admitted_bytes: available,
                    max_elapsed_ms: remaining_ms,
                    cancellation: limits.selection.cancellation.clone(),
                    ..Default::default()
                };
                let sources = super::intent_store::read_sources(
                    document,
                    &parent.intent_sources,
                    &intent_limits,
                )?;
                let raw_bytes = sources
                    .iter()
                    .try_fold(0_u64, |sum, bytes| sum.checked_add(bytes.len() as u64))
                    .ok_or_else(|| {
                        budget("max_working_bytes", "Source-byte accounting overflow.")
                    })?;
                intent_limits.max_admitted_bytes = available
                    .checked_sub(raw_bytes)
                    .filter(|value| *value > 0)
                    .ok_or_else(|| {
                        budget(
                            "max_working_bytes",
                            "Source bytes leave no allowance for binding verification.",
                        )
                    })?;
                check_time(start, limits)?;
                intent_limits.max_elapsed_ms = limits
                    .max_elapsed_ms
                    .saturating_sub(start.elapsed().as_millis().min(u64::MAX as u128) as u64);
                let documents: Vec<_> = parent
                    .intent_sources
                    .iter()
                    .zip(&sources)
                    .map(|(source, bytes)| super::intent::IntentDocument { source, bytes })
                    .collect();
                super::intent::validate_bindings_for_declaration(
                    &documents,
                    &input.source_bindings,
                    &intent_limits,
                )?;
                check_time(start, limits)?;
            }
            let id = next_feature_id(&parent.features, limits.max_features)?;
            let mut selections = Vec::new();
            let mut carry = Vec::new();
            selections
                .try_reserve_exact(input.selections.len())
                .map_err(|_| {
                    budget(
                        "max_selections_per_feature",
                        "Cannot reserve feature references.",
                    )
                })?;
            carry
                .try_reserve_exact(input.selections.len())
                .map_err(|_| {
                    budget("max_selections_per_feature", "Cannot reserve carry proofs.")
                })?;
            let mut total_faces = 0u64;
            for handle in &input.selections {
                check_time(start, limits)?;
                let (reference, record) =
                    select_store::resolve_handle(document, handle, &limits.selection)?;
                if record.membership.count == 0 {
                    return Err(invalid(
                        "selections",
                        "An empty selection cannot declare a feature.",
                    ));
                }
                total_faces = total_faces
                    .checked_add(record.membership.count)
                    .ok_or_else(|| budget("max_total_faces", "Feature face count overflows."))?;
                if total_faces > limits.max_total_faces {
                    return Err(budget(
                        "max_total_faces",
                        "Feature selection faces exceed budget.",
                    ));
                }
                // Stream all bytes, validating hashes, tuple ordering, index binding and provenance.
                select_store::page_selection(document, &reference, 0, 1, &limits.selection)?;
                let (source_manifest, source) = store::read_records(
                    document,
                    Some(&reference.model.revision),
                    &store::unbounded_limits(),
                )?;
                if source_manifest.document_id != reference.model.document_id
                    || source_manifest.revisions[&reference.model.revision].sha256
                        != reference.model.revision_sha256
                {
                    return Err(changed("Stored selection source revision changed."));
                }
                carry.push(prove_carry(
                    &reference.model,
                    &source,
                    &parent_binding,
                    parent,
                )?);
                selections.push(reference);
            }
            let feature = FeatureDeclaration {
                constraints: input.constraints.clone(),
                source_bindings: input.source_bindings.clone(),
                id,
                name: input.name.clone(),
                selections,
                carry,
                protect: input.protect,
                description: input.description.clone(),
                kind: input.kind.clone(),
                revisions: Vec::new(),
            };
            let mut next = parent.clone();
            // A metadata revision carries no edit trace; feature_states copy forward unchanged.
            next.edit = None;
            next.features.push(feature.clone());
            published = Some(feature);
            Ok(next)
        },
        || check_time(start, limits),
    )?;
    Ok(FeaturePublication {
        model,
        feature: published.expect("publisher completed its update closure"),
    })
}

/// Revise one declared feature in a new metadata revision: rename, change protection, kind or
/// description, or replace its membership with fresh selections on the current geometry. The
/// feature ID stays; `revisions` records exactly what was replaced and why. Geometry is never
/// touched, and a protected feature can only be (re)protected on exact current membership.
pub fn revise_feature(
    document: &Path,
    expected_parent: &ModelBinding,
    input: FeatureRevisionInput,
    confirmation: Option<&str>,
    limits: &FeatureLimits,
) -> ModelResult<FeaturePublication> {
    if input.reason.trim().is_empty()
        || input.reason.len() > 1024
        || input.reason.chars().any(char::is_control)
    {
        return Err(invalid("reason", "A revision needs a printable reason of at most 1024 bytes."));
    }
    if input.rename.is_none()
        && input.protect.is_none()
        && input.kind.is_none()
        && input.description.is_none()
        && input.selections.is_none()
    {
        return Err(invalid(
            "revision",
            "Nothing to revise: give rename, protect, kind, description or selections.",
        ));
    }
    let start = Instant::now();
    let mut published: Option<FeatureDeclaration> = None;
    // The feature ID is fixed by the expected parent; the store re-proves it under its lock.
    let (_, current) = store::read_records(document, Some(&expected_parent.revision), &store::unbounded_limits())?;
    let feature_id = current
        .features
        .iter()
        .find(|f| f.name == input.feature)
        .map(|f| f.id.clone())
        .ok_or_else(|| {
            let mut e = invalid(
                "feature",
                format!("No feature named {:?} on the expected parent.", input.feature),
            );
            e.hint = "List features with model feature --document DOC.".into();
            e
        })?;
    let model = store::publish_feature_revision(
        document,
        expected_parent,
        &feature_id,
        |manifest, parent| {
            check_time(start, limits)?;
            let parent_binding = binding(manifest, &parent.revision)?;
            if &parent_binding != expected_parent {
                return Err(changed("Expected parent is no longer the document head."));
            }
            let index = parent
                .features
                .iter()
                .position(|f| f.name == input.feature)
                .ok_or_else(|| {
                    let mut e = invalid(
                        "feature",
                        format!("No feature named {:?} on the expected parent.", input.feature),
                    );
                    e.hint = "List features with model feature --document DOC.".into();
                    e
                })?;
            let old = parent.features[index].clone();
            let mut next_decl = old.clone();
            let mut changed_fields = Vec::new();
            if let Some(name) = &input.rename {
                if parent.features.iter().any(|f| &f.name == name && f.id != old.id) {
                    return Err(invalid("rename", "Another feature already has that name."));
                }
                if name != &old.name {
                    next_decl.name = name.clone();
                    changed_fields.push("name".to_string());
                }
            }
            if let Some(kind) = &input.kind
                && Some(kind) != old.kind.as_ref()
            {
                next_decl.kind = Some(kind.clone());
                changed_fields.push("kind".into());
            }
            if let Some(description) = &input.description
                && Some(description) != old.description.as_ref()
            {
                next_decl.description = Some(description.clone());
                changed_fields.push("description".into());
            }
            if let Some(protect) = input.protect
                && protect != old.protect
            {
                next_decl.protect = protect;
                changed_fields.push("protect".into());
            }
            // Validate the revised declaration exactly like a new one.
            let probe = FeatureInput {
                constraints: next_decl.constraints.clone(),
                source_bindings: next_decl.source_bindings.clone(),
                name: next_decl.name.clone(),
                selections: input
                    .selections
                    .clone()
                    .unwrap_or_else(|| old.selections.iter().map(|s| s.id.clone()).collect()),
                protect: next_decl.protect,
                description: next_decl.description.clone(),
                kind: next_decl.kind.clone(),
            };
            validate_input(&probe, limits)?;
            let mut states = parent.feature_states.clone();
            let state_index = states.iter().position(|s| s.feature_id() == old.id);
            let mut previous_state = None;
            if let Some(handles) = &input.selections {
                let mut selections = Vec::new();
                let mut carry = Vec::new();
                let mut total_faces = 0u64;
                for handle in handles {
                    check_time(start, limits)?;
                    let (reference, record) =
                        select_store::resolve_handle(document, handle, &limits.selection)?;
                    if record.membership.count == 0 {
                        return Err(invalid("selections", "An empty selection cannot define a feature."));
                    }
                    total_faces = total_faces
                        .checked_add(record.membership.count)
                        .filter(|t| *t <= limits.max_total_faces)
                        .ok_or_else(|| budget("max_total_faces", "Feature selection faces exceed budget."))?;
                    select_store::page_selection(document, &reference, 0, 1, &limits.selection)?;
                    let (source_manifest, source) = store::read_records(
                        document,
                        Some(&reference.model.revision),
                        &store::unbounded_limits(),
                    )?;
                    if source_manifest.document_id != reference.model.document_id
                        || source_manifest.revisions[&reference.model.revision].sha256
                            != reference.model.revision_sha256
                    {
                        return Err(changed("Stored selection source revision changed."));
                    }
                    // Refuses unless the selection is on exactly the current geometry.
                    carry.push(prove_carry(&reference.model, &source, &parent_binding, parent)?);
                    selections.push(reference);
                }
                if selections.iter().map(|s| &s.membership_sha256).ne(old.selections.iter().map(|s| &s.membership_sha256))
                    || state_index.is_some()
                {
                    changed_fields.push("selections".into());
                }
                next_decl.selections = selections;
                next_decl.carry = carry;
                // The fresh selections now define the membership: drop the carried state.
                if let Some(i) = state_index {
                    previous_state = Some(Box::new(states.remove(i)));
                }
            } else if let Some(i) = state_index {
                match &mut states[i] {
                    FeatureState::Carried(c) => {
                        if next_decl.protect
                            && !c.protect
                            && (c.changed_members != 0
                                || (c.before_geometry_sha256 != c.after_geometry_sha256
                                    && c.declared_mapping.is_none()))
                        {
                            let mut e = invalid(
                                "protect",
                                format!(
                                    "Feature {} changed shape while unprotected; protect it again with fresh selections on the current geometry (give selections).",
                                    old.name
                                ),
                            );
                            e.exit_code = 1;
                            e.code = "feature_revise_reselect_required".into();
                            return Err(e);
                        }
                        c.protect = next_decl.protect;
                        if !c.protect {
                            c.shape_permitted = false;
                        }
                    }
                    FeatureState::Unresolved(_) => {
                        if next_decl.protect {
                            let mut e = invalid(
                                "protect",
                                format!(
                                    "Feature {} is unresolved on this revision; give fresh selections to protect it again.",
                                    old.name
                                ),
                            );
                            e.exit_code = 1;
                            e.code = "feature_revise_reselect_required".into();
                            return Err(e);
                        }
                    }
                }
            }
            if changed_fields.is_empty() {
                return Err(invalid(
                    "revision",
                    "The revision changes nothing on the expected parent.",
                ));
            }
            // A reason (including one in an automatically generated repair template)
            // is not consent. Bind a separate confirmation to this parent and exact edit.
            let changes_protection = old.protect
                && (!next_decl.protect || next_decl.selections != old.selections);
            let mut protection_change_sha256 = None;
            if changes_protection {
                if input.reason.contains("QUOTE THE USER") {
                    return Err(invalid("reason", "Replace the review placeholder with the user's actual decision."));
                }
                let change = serde_json::json!({
                    "parent":parent_binding, "feature_id":old.id, "feature":old.name,
                    "previous_selections":old.selections, "new_selections":next_decl.selections,
                    "protected_after":next_decl.protect, "revision":input,
                });
                let digest = crate::evidence::digest_bytes(change.to_string().as_bytes());
                if confirmation != Some(digest.as_str()) {
                    let mut e = ModelError::new("feature_protection_change_pending",
                        format!("Changing protection on {} needs a separate confirmation.", old.name), 5);
                    e.field = Some("confirm_protection_change".into());
                    e.hint = "Show the exact change to the user. Only after explicit agreement, repeat this request with --confirm-protection-change SHA256 from protection_review. A changed revision or selection requires a new review.".into();
                    e.details = Some(serde_json::json!({"protection_review":{"change":change,"sha256":digest}}));
                    return Err(e);
                }
                protection_change_sha256 = Some(digest);
            } else if confirmation.is_some() {
                return Err(invalid("confirm_protection_change", "This revision does not change protected membership or release protection."));
            }
            next_decl.revisions.push(FeatureRevisionRecord {
                at: parent_binding.clone(),
                reason: input.reason.clone(),
                protection_change_sha256,
                changed: changed_fields,
                previous_name: old.name.clone(),
                previous_protect: old.protect,
                previous_kind: old.kind.clone(),
                previous_description: old.description.clone(),
                previous_selections: old.selections.clone(),
                previous_state,
            });
            if next_decl.revisions.len() > 256 {
                return Err(budget("revisions", "A feature keeps at most 256 revisions."));
            }
            let mut next = parent.clone();
            next.edit = None;
            next.features[index] = next_decl.clone();
            next.feature_states = states;
            published = Some(next_decl);
            Ok(next)
        },
        || check_time(start, limits),
    )?;
    Ok(FeaturePublication {
        model,
        feature: published.expect("publisher completed its update closure"),
    })
}

// ------------------------------------------------------------------ FM03 carried feature states

pub mod edit_carry;

use super::document::{BufferKind, BufferRef, ComponentType};
use super::mesh::ModelAsset;
use super::select::FaceSet;
use super::spatial::FaceRef;
use std::io::{BufReader, Read};

const FACE_SET_DOMAIN: &[u8] = b"3dp/face-set/1\0";

/// What a carried or unresolved feature was resolved from in the edit's parent revision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CarrySource {
    /// The declaration's FM02 selections, as a deduplicated union.
    DeclaredSelections { selections: Vec<SelectionRef> },
    /// The membership carried by an earlier edit and stored in the parent record.
    PriorCarry {
        revision: ModelBinding,
        membership_sha256: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CarriedFeature {
    pub feature_id: String,
    /// The already published revision the edit started from; never the child itself.
    pub parent: ModelBinding,
    pub edit_request_id: String,
    pub source: CarrySource,
    pub parent_union_sha256: String,
    /// Child-indexed sorted unique u64le (object, mesh, face) triples.
    pub membership: BufferRef,
    pub membership_sha256: String,
    pub faces: u64,
    pub changed_members: u64,
    pub before_geometry_sha256: String,
    pub after_geometry_sha256: String,
    pub protect: bool,
    /// The edit explicitly released this protected feature for shape-preserving reshaping
    /// (an `inflate` permit): its members moved, none was removed, and the declaration stays
    /// protected for later edits. Absent (false) for every exact carry.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shape_permitted: bool,
    /// The edit moved this feature's object by a declared whole-object similarity. Every member
    /// is unchanged up to this mapping (local bytes identical, or exactly `world(baked, p)`), so
    /// a protected feature's world geometry digest may differ only through it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_mapping: Option<crate::modeller::operations::DeclaredMapping>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnresolvedFeature {
    pub feature_id: String,
    pub parent: ModelBinding,
    pub edit_request_id: String,
    pub source: CarrySource,
    pub parent_union_sha256: String,
    pub parent_faces: u64,
    pub removed_members: u64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FeatureState {
    Carried(CarriedFeature),
    Unresolved(UnresolvedFeature),
}

impl FeatureState {
    pub fn feature_id(&self) -> &str {
        match self {
            Self::Carried(c) => &c.feature_id,
            Self::Unresolved(u) => &u.feature_id,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Resolution {
    Resolved { set: FaceSet, source: CarrySource },
    Unresolved { reason: String },
}

#[derive(Debug, Clone)]
pub struct ResolvedFeature {
    pub feature_id: String,
    pub name: String,
    pub protect: bool,
    pub status: Resolution,
}

fn state_invalid(message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("feature_state_invalid", message, 2);
    e.field = Some("feature_states".into());
    e
}

fn binding_ok(binding: &ModelBinding, document_id: &str) -> bool {
    binding.document_id == document_id
        && valid_revision(&binding.revision)
        && valid_digest(&binding.revision_sha256)
}

fn source_ok(source: &CarrySource, document_id: &str) -> bool {
    match source {
        CarrySource::DeclaredSelections { selections } => {
            !selections.is_empty()
                && selections.iter().all(|s| {
                    binding_ok(&s.model, document_id) && valid_digest(&s.membership_sha256)
                })
        }
        CarrySource::PriorCarry {
            revision,
            membership_sha256,
        } => binding_ok(revision, document_id) && valid_digest(membership_sha256),
    }
}

/// Structural reopen check: states name declared features in declaration order, at most once;
/// an edit revision has exactly one state per feature; protection and counts are consistent.
pub fn validate_feature_states(record: &RevisionRecord) -> ModelResult<()> {
    let mut last: Option<usize> = None;
    for state in &record.feature_states {
        let id = state.feature_id();
        let position = record
            .features
            .iter()
            .position(|f| f.id == id)
            .ok_or_else(|| state_invalid(format!("State {id} names no declared feature.")))?;
        if last.is_some_and(|l| position <= l) {
            return Err(state_invalid(
                "Feature states must follow declaration order, once each.",
            ));
        }
        last = Some(position);
        let declaration = &record.features[position];
        match state {
            FeatureState::Carried(c) => {
                c.membership
                    .validate(BufferKind::SelectionFaces, ComponentType::U64, 3)
                    .map_err(|_| state_invalid("Carried membership buffer has the wrong type."))?;
                if c.protect != declaration.protect
                    || c.membership.count != c.faces
                    || c.faces == 0
                    || c.changed_members > c.faces
                    || !binding_ok(&c.parent, &record.document_id)
                    || !source_ok(&c.source, &record.document_id)
                    || c.edit_request_id.is_empty()
                    || c.edit_request_id.len() > 256
                    || ![
                        &c.parent_union_sha256,
                        &c.membership_sha256,
                        &c.before_geometry_sha256,
                        &c.after_geometry_sha256,
                    ]
                    .iter()
                    .all(|d| valid_digest(d))
                    || (c.shape_permitted && !c.protect)
                    || (c.protect
                        && !c.shape_permitted
                        && (c.changed_members != 0
                            || (c.before_geometry_sha256 != c.after_geometry_sha256
                                && c.declared_mapping.is_none())))
                {
                    return Err(state_invalid(format!(
                        "Carried state {id} is inconsistent."
                    )));
                }
            }
            FeatureState::Unresolved(u) => {
                if declaration.protect
                    || u.removed_members == 0
                    || u.removed_members > u.parent_faces
                    || !binding_ok(&u.parent, &record.document_id)
                    || !source_ok(&u.source, &record.document_id)
                    || u.edit_request_id.is_empty()
                    || u.edit_request_id.len() > 256
                    || !valid_digest(&u.parent_union_sha256)
                    || u.reason.is_empty()
                    || u.reason.len() > 512
                {
                    return Err(state_invalid(format!(
                        "Unresolved state {id} is inconsistent."
                    )));
                }
            }
        }
    }
    // Subset/order/uniqueness only: metadata revisions add stateless declarations, and undo
    // restores an earlier snapshot. Full coverage is an Edit/Propose publication rule.
    Ok(())
}

/// Aggregate budget for resolving and carrying features: faces and bytes of EVERY retained
/// output set plus transient union/member/pin buffers, admitted before allocation; periodic
/// deadline and cancellation checks. A refused admission leaves the counts unchanged.
pub(crate) struct CarryBudget<'a> {
    limits: &'a FeatureLimits,
    start: Instant,
    faces: u64,
    bytes: u64,
}

pub(crate) const FACE_REF_BYTES: u64 = std::mem::size_of::<FaceRef>() as u64;

impl<'a> CarryBudget<'a> {
    pub(crate) fn new(limits: &'a FeatureLimits) -> Self {
        Self {
            limits,
            start: Instant::now(),
            faces: 0,
            bytes: 0,
        }
    }
    pub(crate) fn check(&self) -> ModelResult<()> {
        check_time(self.start, self.limits)
    }
    /// Check every 4096 items (including item 0).
    pub(crate) fn tick(&self, i: usize) -> ModelResult<()> {
        if i % 4096 == 0 { self.check() } else { Ok(()) }
    }
    pub(crate) fn admit_faces(&mut self, n: u64) -> ModelResult<()> {
        let total = self
            .faces
            .checked_add(n)
            .filter(|&t| t <= self.limits.max_total_faces)
            .ok_or_else(|| {
                budget(
                    "max_total_faces",
                    format!(
                        "Retained feature faces would reach {} in aggregate; limit {}.",
                        self.faces.saturating_add(n),
                        self.limits.max_total_faces
                    ),
                )
            })?;
        self.faces = total;
        Ok(())
    }
    pub(crate) fn admit_bytes(&mut self, n: u64) -> ModelResult<()> {
        let total = self
            .bytes
            .checked_add(n)
            .filter(|&t| t <= self.limits.max_working_bytes)
            .ok_or_else(|| {
                budget(
                    "max_working_bytes",
                    format!(
                        "Feature working bytes would reach {}; limit {}.",
                        self.bytes.saturating_add(n),
                        self.limits.max_working_bytes
                    ),
                )
            })?;
        self.bytes = total;
        Ok(())
    }
    pub(crate) fn release_bytes(&mut self, n: u64) {
        self.bytes = self.bytes.saturating_sub(n);
    }
    pub(crate) fn remaining_bytes(&self) -> u64 {
        self.limits.max_working_bytes.saturating_sub(self.bytes)
    }
    pub(crate) fn remaining_faces(&self) -> u64 {
        self.limits.max_total_faces.saturating_sub(self.faces)
    }
}

fn budget_error_alloc() -> ModelError {
    budget("max_working_bytes", "Feature working allocation refused.")
}

/// An empty vector with exactly `n` reserved, admitted to the budget first.
pub(crate) fn budgeted_vec<T>(budget: &mut CarryBudget, n: usize) -> ModelResult<Vec<T>> {
    let bytes = (n as u64).saturating_mul(std::mem::size_of::<T>() as u64);
    budget.admit_bytes(bytes)?;
    let mut v = Vec::new();
    if v.try_reserve_exact(n).is_err() {
        budget.release_bytes(bytes);
        return Err(budget_error_alloc());
    }
    Ok(v)
}

/// Union of two retained sets. The transient output (acc + input) is admitted beside every
/// retained set before allocating; the consumed inputs are released afterwards.
pub(crate) fn union_budgeted(
    acc: FaceSet,
    set: FaceSet,
    budget: &mut CarryBudget,
) -> ModelResult<FaceSet> {
    budget.check()?;
    let upper = (acc.len() as u64)
        .saturating_add(set.len() as u64)
        .saturating_mul(FACE_REF_BYTES);
    budget.admit_bytes(upper)?;
    let out = match acc.union(&set) {
        Ok(out) => out,
        Err(e) => {
            budget.release_bytes(upper);
            return Err(e);
        }
    };
    let actual = out.allocated_bytes();
    if actual > upper {
        budget.admit_bytes(actual - upper)?;
    } else {
        budget.release_bytes(upper - actual);
    }
    budget.release_bytes(acc.allocated_bytes().saturating_add(set.allocated_bytes()));
    Ok(out)
}

/// FaceSet domain digest (domain, N, u64le triples) with periodic checks; equal to
/// `FaceSet::membership_sha256` by construction.
pub(crate) fn domain_sha256(faces: &[FaceRef], budget: &CarryBudget) -> ModelResult<String> {
    let mut h = Sha256::new();
    h.update(FACE_SET_DOMAIN);
    h.update((faces.len() as u64).to_le_bytes());
    for (i, f) in faces.iter().enumerate() {
        budget.tick(i)?;
        for v in [f.object as u64, f.mesh as u64, f.face as u64] {
            h.update(v.to_le_bytes());
        }
    }
    Ok(crate::evidence::hex_lower(&h.finalize()))
}

/// Digest of members' current geometry bytes, in the given (sorted) order: world corners
/// (object transform applied once, f64 LE), authored corner rows with presence flags, and face
/// material (u32::MAX for none). Used for carried before/after digests and resolver checks.
pub(crate) fn member_geometry_sha256(
    asset: &ModelAsset,
    faces: &[FaceRef],
    budget: &CarryBudget,
) -> ModelResult<String> {
    let mut h = Sha256::new();
    h.update(b"3dp/feature-geometry/1\0");
    h.update((faces.len() as u64).to_le_bytes());
    for (i, f) in faces.iter().enumerate() {
        budget.tick(i)?;
        let object = &asset.objects[f.object];
        let mesh = &asset.meshes[f.mesh];
        let m = &object.transform;
        for &v in &mesh.triangles[f.face] {
            let p = mesh.positions[v as usize];
            for r in 0..3 {
                let w = m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3];
                h.update(w.to_le_bytes());
            }
        }
        let corners = f.face * 3..f.face * 3 + 3;
        match &mesh.corner_normals {
            Some(rows) => {
                h.update([1u8]);
                rows[corners.clone()]
                    .iter()
                    .flatten()
                    .for_each(|x| h.update(x.to_le_bytes()));
            }
            None => h.update([0u8]),
        }
        match &mesh.corner_uv0 {
            Some(rows) => {
                h.update([1u8]);
                rows[corners.clone()]
                    .iter()
                    .flatten()
                    .for_each(|x| h.update(x.to_le_bytes()));
            }
            None => h.update([0u8]),
        }
        match &mesh.corner_colours {
            Some(rows) => {
                h.update([1u8]);
                rows[corners]
                    .iter()
                    .flatten()
                    .for_each(|x| h.update(x.to_le_bytes()));
            }
            None => h.update([0u8]),
        }
        h.update(
            mesh.face_materials[f.face]
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
    }
    Ok(crate::evidence::hex_lower(&h.finalize()))
}

/// Record-level publication check (safe under .model.lock: no asset load or geometry kernel).
/// The geometric proof is `edit_carry::plan_carry`, run by the caller outside the lock.
pub fn validate_edit_feature_states(
    document: &Path,
    parent_binding: &ModelBinding,
    parent: &RevisionRecord,
    candidate: &RevisionRecord,
) -> ModelResult<()> {
    if parent.document_id != parent_binding.document_id
        || parent.revision != parent_binding.revision
        || candidate.document_id != parent.document_id
    {
        return Err(state_invalid(
            "Parent binding, parent and candidate disagree.",
        ));
    }
    let encode = |f: &[FeatureDeclaration]| {
        serde_json::to_vec(f).map_err(|e| state_invalid(format!("Cannot encode features: {e}")))
    };
    if encode(parent.features.as_slice())? != encode(candidate.features.as_slice())? {
        return Err(state_invalid(
            "An edit must copy feature declarations unchanged.",
        ));
    }
    let edit = candidate
        .edit
        .as_ref()
        .ok_or_else(|| state_invalid("Candidate is not a geometry edit revision."))?;
    validate_feature_states(parent)?;
    validate_feature_states(candidate)?;
    if candidate.feature_states.len() != candidate.features.len() {
        return Err(state_invalid(
            "An Edit/Propose revision needs exactly one state per declared feature.",
        ));
    }
    for (declaration, state) in candidate.features.iter().zip(&candidate.feature_states) {
        let prior = parent
            .feature_states
            .iter()
            .find(|s| s.feature_id() == declaration.id);
        if let Some(FeatureState::Unresolved(_)) = prior {
            if Some(state) != prior {
                return Err(state_invalid(format!(
                    "Unresolved feature {} must be copied unchanged.",
                    declaration.id
                )));
            }
            continue;
        }
        let (expected_source, expected_union) = match prior {
            Some(FeatureState::Carried(c)) => (
                CarrySource::PriorCarry {
                    revision: parent_binding.clone(),
                    membership_sha256: c.membership_sha256.clone(),
                },
                Some(c.membership_sha256.clone()),
            ),
            _ => (
                CarrySource::DeclaredSelections {
                    selections: declaration.selections.clone(),
                },
                None,
            ),
        };
        let (parent_ref, request, source, union) = match state {
            FeatureState::Carried(c) => (
                &c.parent,
                &c.edit_request_id,
                &c.source,
                &c.parent_union_sha256,
            ),
            FeatureState::Unresolved(u) => (
                &u.parent,
                &u.edit_request_id,
                &u.source,
                &u.parent_union_sha256,
            ),
        };
        if parent_ref != parent_binding
            || request != &edit.request_id
            || source != &expected_source
            || expected_union.as_ref().is_some_and(|u| u != union)
        {
            return Err(state_invalid(format!(
                "State for {} is not bound to this edit's exact parent, request and source.",
                declaration.id
            )));
        }
        if let FeatureState::Carried(c) = state {
            store::verify_blob(document, &c.membership)?;
        }
    }
    Ok(())
}

/// Read and verify one carried membership blob against the record's own asset. Its faces and
/// bytes are admitted to the aggregate budget BEFORE the vector is reserved.
fn read_carried_membership(
    document: &Path,
    carried: &CarriedFeature,
    asset: &ModelAsset,
    budget: &mut CarryBudget,
) -> ModelResult<FaceSet> {
    budget.admit_faces(carried.faces)?;
    let path = document.join(&carried.membership.path);
    let file = store::open_document_file(document, &carried.membership.path)?;
    let io = |e: std::io::Error| {
        ModelError::new("model_store_io", format!("{}: {e}", path.display()), 4)
    };
    if file.metadata().map_err(&io)?.len() != carried.membership.byte_length {
        return Err(changed("Carried membership blob length changed."));
    }
    let count = usize::try_from(carried.faces).map_err(|_| budget_error_alloc())?;
    let mut faces: Vec<FaceRef> = budgeted_vec(budget, count)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let (mut raw, mut domain) = (Sha256::new(), Sha256::new());
    domain.update(FACE_SET_DOMAIN);
    domain.update(carried.faces.to_le_bytes());
    let mut tuple = [0u8; 24];
    for index in 0..count {
        budget.tick(index)?;
        reader.read_exact(&mut tuple).map_err(&io)?;
        raw.update(tuple);
        domain.update(tuple);
        let mut value = [0usize; 3];
        for (v, bytes) in value.iter_mut().zip(tuple.chunks_exact(8)) {
            *v = usize::try_from(u64::from_le_bytes(bytes.try_into().expect("8 bytes")))
                .map_err(|_| changed("Carried face index does not fit this platform."))?;
        }
        faces.push(FaceRef {
            object: value[0],
            mesh: value[1],
            face: value[2],
        });
    }
    let mut extra = [0u8];
    if reader.read(&mut extra).map_err(&io)? != 0 {
        return Err(changed("Carried membership blob grew."));
    }
    if crate::evidence::hex_lower(&raw.finalize()) != carried.membership.sha256
        || crate::evidence::hex_lower(&domain.finalize()) != carried.membership_sha256
    {
        return Err(changed("Carried membership bytes or digest changed."));
    }
    // Consumes the admitted vector; no second allocation.
    FaceSet::from_sorted_unique(asset, faces)
}

/// Resolve every declared feature on `record`, whose loaded asset is `asset`.
/// A stored state wins; a feature without one resolves through its FM02 selections only after
/// `prove_carry` shows each selection's source inventory is byte-equal to this record.
/// `limits.max_total_faces` and `limits.max_working_bytes` bound the AGGREGATE of all returned
/// sets plus transient union buffers: many overlapping features cannot retain unbounded copies.
pub fn resolve_features(
    document: &Path,
    record: &RevisionRecord,
    binding: &ModelBinding,
    asset: &ModelAsset,
    limits: &FeatureLimits,
) -> ModelResult<Vec<ResolvedFeature>> {
    if binding.document_id != record.document_id || binding.revision != record.revision {
        return Err(changed("Resolver binding does not name this record."));
    }
    validate_feature_states(record)?;
    let mut work = CarryBudget::new(limits);
    let mut out: Vec<ResolvedFeature> = budgeted_vec(&mut work, record.features.len())?;
    for declaration in &record.features {
        work.check()?;
        let state = record
            .feature_states
            .iter()
            .find(|s| s.feature_id() == declaration.id);
        let status = match state {
            Some(FeatureState::Unresolved(u)) => Resolution::Unresolved {
                reason: u.reason.clone(),
            },
            Some(FeatureState::Carried(c)) => {
                // Valid after metadata revisions or undo too: the stored membership must index
                // THIS asset and its members' current geometry bytes must equal what the edit
                // produced. No assumption that c.parent is this record's parent.
                let set = read_carried_membership(document, c, asset, &mut work)?;
                if member_geometry_sha256(asset, set.faces(), &work)? != c.after_geometry_sha256 {
                    return Err(changed(format!(
                        "Carried feature {} no longer matches the current geometry.",
                        declaration.id
                    )));
                }
                Resolution::Resolved {
                    set,
                    source: CarrySource::PriorCarry {
                        revision: binding.clone(),
                        membership_sha256: c.membership_sha256.clone(),
                    },
                }
            }
            None => {
                let mut union: Option<FaceSet> = None;
                for selection in &declaration.selections {
                    work.check()?;
                    let (_, source) = store::read_records(
                        document,
                        Some(&selection.model.revision),
                        &store::unbounded_limits(),
                    )?;
                    // Refuses unless the selection's source inventory equals this record's.
                    prove_carry(&selection.model, &source, binding, record)?;
                    // The reader may not exceed what the aggregate budget still admits.
                    let mut read_limits = limits.selection.clone();
                    read_limits.max_bytes = read_limits.max_bytes.min(work.remaining_bytes());
                    read_limits.max_faces = read_limits.max_faces.min(work.remaining_faces());
                    let capped = read_limits.max_faces < limits.selection.max_faces
                        || read_limits.max_bytes < limits.selection.max_bytes;
                    let (_, set) = select_store::read_selection(
                        document,
                        selection,
                        asset,
                        &selection.model,
                        &read_limits,
                    )
                    .map_err(|e| {
                        // The reader refused under the aggregate cap: report the feature limit.
                        if capped && e.code == "selection_store_budget_exceeded" {
                            let field = if e.field.as_deref() == Some("max_bytes") {
                                "max_working_bytes"
                            } else {
                                "max_total_faces"
                            };
                            budget(
                                field,
                                format!(
                                    "Feature {} exceeds the aggregate feature budget: {}",
                                    declaration.id, e.message
                                ),
                            )
                        } else {
                            e
                        }
                    })?;
                    work.admit_bytes(set.allocated_bytes())?;
                    union = Some(match union {
                        None => set,
                        Some(acc) => union_budgeted(acc, set, &mut work)?,
                    });
                }
                let set = union.ok_or_else(|| state_invalid("Feature has no selections."))?;
                work.admit_faces(set.len() as u64)?;
                Resolution::Resolved {
                    set,
                    source: CarrySource::DeclaredSelections {
                        selections: declaration.selections.clone(),
                    },
                }
            }
        };
        out.push(ResolvedFeature {
            feature_id: declaration.id.clone(),
            name: declaration.name.clone(),
            protect: declaration.protect,
            status,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::document::{
        AssetCounts, BufferKind, BufferRef, ComponentType, MeshRecord, SourceRecord, TextureRecord,
    };
    use super::super::mesh::{IDENTITY, Material, Mesh, ModelAsset, ModelObject};
    use super::super::select::{self, Query, SelectOptions};
    use super::super::select_store::{QueryProvenance, save_selection};
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn buffer(
        kind: BufferKind,
        ty: ComponentType,
        arity: u32,
        count: u64,
        hashchar: char,
    ) -> BufferRef {
        let sha256 = hashchar.to_string().repeat(64);
        BufferRef {
            path: format!("blobs/{sha256}"),
            sha256,
            byte_length: count * arity as u64 * ty.byte_width(),
            count,
            component_type: ty,
            arity,
            kind,
        }
    }
    fn record() -> RevisionRecord {
        RevisionRecord {
            intent_sources: Vec::new(),
            lineage: None,
            schema: "3dp/model-revision/1".into(),
            document_id: "doc".into(),
            revision: "r0001".into(),
            parent: None,
            features: vec![],
            feature_states: vec![],
            edit: None,
            source: SourceRecord {
                original_path: "x".into(),
                format: "glb".into(),
                blob: buffer(BufferKind::Source, ComponentType::U8, 1, 1, 'a'),
            },
            counts: AssetCounts {
                meshes: 1,
                vertices: 3,
                triangles: 1,
                objects: 1,
                materials: 1,
                textures: 1,
                texture_bytes: 1,
            },
            meshes: vec![MeshRecord {
                id: "mesh".into(),
                positions: buffer(BufferKind::Positions, ComponentType::F64, 3, 3, 'b'),
                triangles: buffer(BufferKind::Triangles, ComponentType::U32, 3, 1, 'c'),
                corner_normals: Some(buffer(
                    BufferKind::CornerNormals,
                    ComponentType::F64,
                    3,
                    3,
                    'd',
                )),
                corner_uv0: Some(buffer(BufferKind::CornerUv0, ComponentType::F64, 2, 3, 'e')),
                corner_colours: None,
                face_materials: buffer(BufferKind::FaceMaterials, ComponentType::U32, 1, 1, 'f'),
            }],
            objects: vec![ModelObject {
                id: "inst".into(),
                name: "Instance".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![Material {
                name: "paint".into(),
                definition: json!({"baseColorFactor":[1,0,0,1]}),
            }],
            textures: vec![TextureRecord {
                name: "image".into(),
                mime_type: "image/png".into(),
                blob: buffer(BufferKind::Texture, ComponentType::U8, 1, 1, '1'),
            }],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    fn binding(revision: &str) -> ModelBinding {
        ModelBinding {
            document_id: "doc".into(),
            revision: revision.into(),
            revision_sha256: "a".repeat(64),
        }
    }

    fn declared(id: &str, protect: bool) -> FeatureDeclaration {
        FeatureDeclaration {
            revisions: Vec::new(),
            constraints: Vec::new(),
            source_bindings: Vec::new(),
            id: id.into(),
            name: format!("name-{id}"),
            selections: vec![SelectionRef {
                id: "s0001".into(),
                record_sha256: "b".repeat(64),
                membership_sha256: "c".repeat(64),
                model: binding("r0001"),
            }],
            carry: vec![CarryProof {
                source: binding("r0001"),
                parent: binding("r0001"),
                inventory_sha256: "d".repeat(64),
                mesh_count: 1,
                object_count: 1,
                material_count: 1,
                texture_count: 1,
            }],
            protect,
            description: None,
            kind: None,
        }
    }
    fn membership_ref(bytes: &[u8]) -> BufferRef {
        let sha256 = crate::evidence::hex_lower(&Sha256::digest(bytes));
        BufferRef {
            path: format!("blobs/{sha256}"),
            sha256,
            byte_length: bytes.len() as u64,
            count: bytes.len() as u64 / 24,
            component_type: ComponentType::U64,
            arity: 3,
            kind: BufferKind::SelectionFaces,
        }
    }
    fn carried_state(d: &FeatureDeclaration, parent: ModelBinding, request: &str) -> FeatureState {
        FeatureState::Carried(CarriedFeature {
            feature_id: d.id.clone(),
            parent,
            edit_request_id: request.into(),
            source: CarrySource::DeclaredSelections {
                selections: d.selections.clone(),
            },
            parent_union_sha256: "f".repeat(64),
            membership: membership_ref(&[0u8; 48]),
            membership_sha256: "9".repeat(64),
            faces: 2,
            changed_members: 0,
            before_geometry_sha256: "2".repeat(64),
            after_geometry_sha256: "2".repeat(64),
            protect: d.protect,
            shape_permitted: false,
            declared_mapping: None,
        })
    }
    fn unresolved_state(
        d: &FeatureDeclaration,
        parent: ModelBinding,
        request: &str,
    ) -> FeatureState {
        FeatureState::Unresolved(UnresolvedFeature {
            feature_id: d.id.clone(),
            parent,
            edit_request_id: request.into(),
            source: CarrySource::DeclaredSelections {
                selections: d.selections.clone(),
            },
            parent_union_sha256: "f".repeat(64),
            parent_faces: 3,
            removed_members: 1,
            reason: "1 of 3 members removed by the edit".into(),
        })
    }
    fn trace(request: &str) -> super::super::transaction_store::EditTrace {
        super::super::transaction_store::EditTrace {
            request_id: request.into(),
            request_sha256: "7".repeat(64),
            canonical_request: json!({}),
            bound_sources: vec![],
            effects: json!({}),
            restored_from: None,
        }
    }

    #[test]
    fn structural_states_allow_subsets_and_refuse_inconsistency() {
        let mut r = record();
        r.parent = Some(binding("r0001"));
        r.features = vec![declared("f0001", true), declared("f0002", false)];
        validate_feature_states(&r).unwrap(); // metadata revision: stateless declarations
        r.feature_states = vec![carried_state(&r.features[1], binding("r0001"), "req")];
        validate_feature_states(&r).unwrap(); // subset, even for an edit record (undo snapshot)
        r.edit = Some(trace("req"));
        validate_feature_states(&r).unwrap();
        let (p, u) = (r.features[0].clone(), r.features[1].clone());
        for (why, states) in [
            (
                "unknown feature",
                vec![carried_state(
                    &declared("f0009", false),
                    binding("r0001"),
                    "req",
                )],
            ),
            (
                "order",
                vec![
                    carried_state(&u, binding("r0001"), "req"),
                    carried_state(&p, binding("r0001"), "req"),
                ],
            ),
            (
                "duplicate",
                vec![
                    carried_state(&u, binding("r0001"), "req"),
                    carried_state(&u, binding("r0001"), "req"),
                ],
            ),
            (
                "protected unresolved",
                vec![unresolved_state(&p, binding("r0001"), "req")],
            ),
        ] {
            r.feature_states = states;
            assert!(validate_feature_states(&r).is_err(), "{why}");
        }
        let mut changed_protected = carried_state(&p, binding("r0001"), "req");
        if let FeatureState::Carried(c) = &mut changed_protected {
            c.changed_members = 1;
        }
        let mut wrong_kind = carried_state(&u, binding("r0001"), "req");
        if let FeatureState::Carried(c) = &mut wrong_kind {
            c.membership.kind = BufferKind::Positions;
        }
        for state in [changed_protected, wrong_kind] {
            r.feature_states = vec![state];
            assert!(validate_feature_states(&r).is_err());
        }
    }

    #[test]
    fn edit_publication_binds_parent_request_source_blob_and_exact_unresolved_copies() {
        let root = std::env::temp_dir().join(format!("fm03-carry-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("blobs")).unwrap();
        let bytes = [0u8; 48];
        let blob = membership_ref(&bytes);
        fs::write(root.join(&blob.path), bytes).unwrap();

        let mut parent = record();
        parent.revision = "r0002".into();
        parent.parent = Some(binding("r0001"));
        parent.features = vec![declared("f0001", true), declared("f0002", false)];
        let old = unresolved_state(&parent.features[1], binding("r0001"), "earlier");
        parent.feature_states = vec![old.clone()];
        let pb = binding("r0002");
        let mut child = parent.clone();
        child.revision = "r0003".into();
        child.edit = Some(trace("req"));
        child.feature_states = vec![
            carried_state(&parent.features[0], pb.clone(), "req"),
            old.clone(),
        ];
        // Kept Unresolved retains its ORIGINAL parent and request id: accepted as an exact copy.
        validate_edit_feature_states(&root, &pb, &parent, &child).unwrap();

        let mut bad = Vec::new();
        let mut c = child.clone();
        c.feature_states[1] = unresolved_state(&parent.features[1], pb.clone(), "req"); // rewritten copy
        bad.push(("rewritten unresolved", c));
        let mut c = child.clone();
        c.edit = None;
        bad.push(("no edit trace", c));
        let mut c = child.clone();
        c.feature_states.pop();
        bad.push(("missing state", c));
        let mut c = child.clone();
        c.features[0].name = "renamed".into();
        bad.push(("declarations changed", c));
        let mut c = child.clone();
        c.feature_states[0] = carried_state(&parent.features[0], binding("r0001"), "req");
        bad.push(("wrong parent", c));
        let mut c = child.clone();
        c.feature_states[0] = carried_state(&parent.features[0], pb.clone(), "other");
        bad.push(("wrong request", c));
        let mut c = child.clone();
        if let FeatureState::Carried(s) = &mut c.feature_states[0] {
            s.source = CarrySource::PriorCarry {
                revision: pb.clone(),
                membership_sha256: "9".repeat(64),
            };
        }
        bad.push(("source not from declaration", c));
        let mut c = child.clone();
        if let FeatureState::Carried(s) = &mut c.feature_states[0] {
            s.membership = membership_ref(&[1u8; 24]); // valid type, but no such blob
        }
        bad.push(("missing blob", c));
        for (why, candidate) in bad {
            assert!(
                validate_edit_feature_states(&root, &pb, &parent, &candidate).is_err(),
                "{why}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }
    #[test]
    fn semantic_ancestor_carries_only_exact_whole_asset() {
        let source = record();
        let mut parent = source.clone();
        parent.revision = "r0002".into();
        let proof = prove_carry(&binding("r0001"), &source, &binding("r0002"), &parent).unwrap();
        assert_eq!(proof.mesh_count, 1);
        assert_eq!(proof.object_count, 1);
        assert_eq!(proof.source.revision, "r0001");
        assert_eq!(proof.parent.revision, "r0002");
        parent.meshes[0].corner_uv0.as_mut().unwrap().sha256 = "2".repeat(64);
        assert!(prove_carry(&binding("r0001"), &source, &binding("r0002"), &parent).is_err());
        parent = source.clone();
        parent.revision = "r0002".into();
        parent.objects[0].transform[0][3] = 0.001;
        assert!(prove_carry(&binding("r0001"), &source, &binding("r0002"), &parent).is_err());
        parent = source.clone();
        parent.revision = "r0002".into();
        parent.materials[0].definition = json!({"baseColorFactor":[0,1,0,1]});
        assert!(prove_carry(&binding("r0001"), &source, &binding("r0002"), &parent).is_err());
        parent = source.clone();
        parent.revision = "r0002".into();
        parent.textures[0].blob.sha256 = "2".repeat(64);
        assert!(prove_carry(&binding("r0001"), &source, &binding("r0002"), &parent).is_err());
    }
    #[test]
    fn declaration_refuses_empty_duplicate_and_unbounded_names() {
        let limits = FeatureLimits::default();
        let mut input = FeatureInput {
            constraints: Vec::new(),
            source_bindings: Vec::new(),
            name: "rim".into(),
            selections: vec![],
            protect: true,
            description: None,
            kind: None,
        };
        assert!(validate_input(&input, &limits).is_err());
        input.selections = vec!["s0001".into(), "s0001".into()];
        assert!(validate_input(&input, &limits).is_err());
        input.selections.pop();
        input.name = " rim ".into();
        assert!(validate_input(&input, &limits).is_err());
        input.name = "rim".into();
        validate_input(&input, &limits).unwrap();
    }

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-feature-tests"));
            let root = base.join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn document(&self) -> PathBuf {
            self.0.join("document")
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!("Retained feature test at {}", self.0.display());
            } else {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }
    #[test]
    fn feature_publishes_semantic_revision_preserves_orphan_and_refuses_stale_parent() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let asset = ModelAsset {
            meshes: vec![Mesh {
                id: "surface".into(),
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
            objects: vec![ModelObject {
                id: "inst".into(),
                name: "inst".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        };
        let status = store::create_document(
            &document,
            Path::new("source.stl"),
            b"preserved source",
            "stl",
            &asset,
        )
        .unwrap();
        let original = ModelBinding::from_status(&status).unwrap();
        let result = select::select(&asset, &Query::All, &SelectOptions::default()).unwrap();
        let saved = save_selection(
            &document,
            &original,
            &result.set,
            QueryProvenance {
                request: json!({"kind":"all"}),
                query_sha256: result.report.query_sha256.clone(),
                bound_selections: vec![],
            },
            &result.report,
            None,
            &SelectionStoreLimits::default(),
        )
        .unwrap();
        let orphan = document.join("revisions/r0002");
        fs::create_dir(&orphan).unwrap();
        fs::write(orphan.join("retained.txt"), b"orphan evidence").unwrap();
        let input = |name: &str| FeatureInput {
            constraints: Vec::new(),
            source_bindings: Vec::new(),
            name: name.into(),
            selections: vec![saved.id.clone()],
            protect: true,
            description: None,
            kind: None,
        };
        let first = declare_feature(
            &document,
            &original,
            input("rim"),
            &FeatureLimits::default(),
        )
        .unwrap();
        assert_eq!(first.model.revision, "r0003");
        assert_eq!(first.feature.selections[0].model, original);
        assert_eq!(first.feature.carry[0].source.revision, "r0001");
        assert_eq!(
            fs::read(orphan.join("retained.txt")).unwrap(),
            b"orphan evidence"
        );
        assert_eq!(
            declare_feature(
                &document,
                &original,
                input("stale"),
                &FeatureLimits::default()
            )
            .unwrap_err()
            .exit_code,
            5
        );
        let second = declare_feature(
            &document,
            &first.model,
            input("ridge"),
            &FeatureLimits::default(),
        )
        .unwrap();
        assert_eq!(second.feature.carry[0].source.revision, "r0001");
        assert_eq!(second.feature.carry[0].parent.revision, "r0003");
        assert_eq!(second.model.revision, "r0004");
        let reopened = store::load_document(&document, None, &store::unbounded_limits()).unwrap();
        assert_eq!(reopened, asset);
        let status = store::status_revision(&document, None).unwrap();
        assert_eq!(status["feature_count"], 2);
        assert_eq!(status["protected_feature_count"], 2);
        assert!(
            status["integrity_scope"]
                .as_str()
                .unwrap()
                .contains("verified on resolution")
        );
        let head = ModelBinding::from_status(&status).unwrap();
        assert_eq!(head, second.model);

        // Cancellation raised after the update closure has prepared an immutable
        // candidate is observed at the final pre-head check; r0005 may remain
        // orphaned, while model.json still points at r0004.
        let cancellation = Arc::new(AtomicBool::new(false));
        let raised = cancellation.clone();
        let mut cancel_limits = FeatureLimits::default();
        cancel_limits.selection.cancellation = Some(cancellation);
        let start = Instant::now();
        let err = store::publish_metadata_revision(
            &document,
            &second.model,
            |_, parent| {
                let mut next = parent.clone();
                let mut candidate = next.features[0].clone();
                candidate.id = "f0003".into();
                candidate.name = "cancelled".into();
                candidate.carry[0].parent = second.model.clone();
                next.features.push(candidate);
                raised.store(true, Ordering::Relaxed);
                Ok(next)
            },
            || check_time(start, &cancel_limits),
        )
        .unwrap_err();
        assert_eq!(err.exit_code, 130);
        let still_head =
            ModelBinding::from_status(&store::status_revision(&document, None).unwrap()).unwrap();
        assert_eq!(still_head, second.model);
    }

    struct Same;
    impl edit_carry::MembershipMap for Same {
        fn map(&self, parent: FaceRef) -> Option<FaceRef> {
            Some(parent)
        }
    }

    /// Real plan -> persist -> resolve round trip. Three unprotected features of ONE face each:
    /// every feature alone fits `max_total_faces = 2`, the three together do not, in the planner
    /// and in the resolver. Persistence observes cancellation even for an empty plan, refuses
    /// aggregate blob bytes above `selection.max_publication_bytes` before writing, and commits
    /// no blob on either refusal.
    #[test]
    fn carry_round_trip_bounds_aggregates_and_persistence_refuses_before_writing() {
        let dir = TestDirectory::new();
        let document = dir.document();
        fs::create_dir_all(document.join("blobs")).unwrap();
        let asset = ModelAsset {
            meshes: vec![Mesh {
                id: "surface".into(),
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
            objects: vec![ModelObject {
                id: "inst".into(),
                name: "inst".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        };
        let face = FaceRef {
            object: 0,
            mesh: 0,
            face: 0,
        };
        let features: Vec<FeatureDeclaration> = ["f0001", "f0002", "f0003"]
            .iter()
            .map(|id| declared(id, false))
            .collect();
        let resolved: Vec<ResolvedFeature> = features
            .iter()
            .map(|d| ResolvedFeature {
                feature_id: d.id.clone(),
                name: d.name.clone(),
                protect: false,
                status: Resolution::Resolved {
                    set: FaceSet::from_faces(&asset, [face]).unwrap(),
                    source: CarrySource::DeclaredSelections {
                        selections: d.selections.clone(),
                    },
                },
            })
            .collect();
        let parent = binding("r0001");
        let plan = |limits: &FeatureLimits| {
            edit_carry::plan_carry(&edit_carry::CarryInput {
                parent_binding: &parent,
                parent_features: &features,
                parent_states: &[],
                parent: &asset,
                child: &asset,
                mapping: &Same,
                resolved: &resolved,
                shape_permitted: &[],
                declared: &[],
                edit_request_id: "req",
                limits,
            })
        };
        let committed = || {
            fs::read_dir(document.join("blobs"))
                .unwrap()
                .filter(|e| {
                    !e.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with('.')
                })
                .count()
        };
        let defaults = FeatureLimits::default();
        let tight = FeatureLimits {
            max_total_faces: 2,
            ..FeatureLimits::default()
        };
        let cancelled = FeatureLimits {
            selection: SelectionStoreLimits {
                cancellation: Some(Arc::new(AtomicBool::new(true))),
                ..SelectionStoreLimits::default()
            },
            ..FeatureLimits::default()
        };
        let aggregate = |e: ModelError| (e.code, e.field);
        let refused = (
            "feature_budget_exceeded".to_string(),
            Some("max_total_faces".to_string()),
        );

        assert_eq!(aggregate(plan(&tight).unwrap_err()), refused);

        let e =
            edit_carry::persist_carry(&document, plan(&defaults).unwrap(), &cancelled).unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("selection_cancelled", 130));
        let empty = edit_carry::CarryPlan {
            parent: parent.clone(),
            edit_request_id: "req".into(),
            states: vec![],
        };
        let e = edit_carry::persist_carry(&document, empty, &cancelled).unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("selection_cancelled", 130));
        // Three 24-byte blobs need 72 publication bytes in aggregate; 71 refuses up front.
        let publication = |bytes| FeatureLimits {
            selection: SelectionStoreLimits {
                max_publication_bytes: bytes,
                ..SelectionStoreLimits::default()
            },
            ..FeatureLimits::default()
        };
        let e = edit_carry::persist_carry(&document, plan(&defaults).unwrap(), &publication(71))
            .unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.field.as_deref()),
            ("feature_budget_exceeded", Some("max_publication_bytes"))
        );
        assert_eq!(committed(), 0);

        let (states, summary) =
            edit_carry::persist_carry(&document, plan(&defaults).unwrap(), &publication(72))
                .unwrap();
        assert_eq!((summary.carried, summary.carried_faces), (3, 3));
        assert_eq!(committed(), 1); // equal memberships share one content-addressed blob

        let mut r = record();
        r.features = features.clone();
        r.feature_states = states;
        r.edit = Some(trace("req"));
        let all = resolve_features(&document, &r, &parent, &asset, &defaults).unwrap();
        assert_eq!(all.len(), 3);
        for feature in &all {
            match &feature.status {
                Resolution::Resolved {
                    set,
                    source: CarrySource::PriorCarry { .. },
                } => assert_eq!(set.faces(), &[face]),
                other => panic!("expected a carried resolution, got {other:?}"),
            }
        }
        assert_eq!(
            aggregate(resolve_features(&document, &r, &parent, &asset, &tight).unwrap_err()),
            refused
        );
        let e = resolve_features(&document, &r, &parent, &asset, &cancelled).unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("selection_cancelled", 130));
    }
}
