//! FM05 exact export correspondence for resolved FM02/FM03 features.
//!
//! The codec (Sol1, `super::codec`) flattens every object of the exported revision, in object
//! order, and every face of that object's current mesh, in stored order: exporter triangle
//! `first_face + face`. This module never flattens by itself; it validates the codec's ranges
//! against the asset and the bound revision, then maps each feature resolved by
//! `feature::resolve_features` on THAT revision to exact exporter triangle indices. A feature
//! that FM03 left unresolved (or partially removed) stays unresolved with its recorded counts;
//! no subset of indices and no identity is invented. Protection and lineage are carried
//! explicitly. The map binds the exact model revision and the exact exported bytes.
use super::codec::ObjectFaceRange;
use crate::modeller::document::{
    BufferKind, BufferRef, ComponentType, RevisionRecord, valid_digest, valid_revision,
};
use crate::modeller::feature::{
    CarrySource, FeatureState, Resolution, ResolvedFeature, prove_carry,
};
use crate::modeller::mesh::{Matrix4, ModelAsset, ModelError, ModelResult};
use crate::modeller::observation::ModelBinding;
use crate::modeller::select::FaceSet;
use crate::modeller::select_store::{SELECTION_SCHEMA, SelectionRecord, valid_handle};
use crate::modeller::spatial::FaceRef;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const FEATURE_MAP_SCHEMA: &str = "3dp/model-feature-map/1";
const MODEL_FACE_SET_DOMAIN: &[u8] = b"3dp/face-set/1\0";
const EXPORT_FACE_SET_DOMAIN: &[u8] = b"3dp/export-face-set/1\0";
const CHUNK: usize = 4096;
const FACE_ORDER: &str = "objects in asset order; each object's current mesh faces in stored order; exporter triangle = first_face + face, with its current world corner order (no re-winding)";
const DOES_NOT_ESTABLISH: &[&str] = &[
    "geometric coverage or faithfulness of a feature beyond exact face identity",
    "satisfaction of any requirement bound to a feature",
    "colour, material or attribute retention in the exported bytes",
    "identity for features FM03 left unresolved",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeatureMapLimits {
    pub max_features: usize,
    /// Aggregate exported face memberships across every mapped feature.
    pub max_mapped_faces: u64,
    /// Retained map bytes (ranges, runs, lineage, identifiers), admitted before allocation.
    pub max_bytes: u64,
    pub max_elapsed_ms: u64,
    /// Source proof: largest selection record or source revision record read (JSON bytes).
    pub max_manifest_bytes: u64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}

impl Default for FeatureMapLimits {
    fn default() -> Self {
        Self {
            max_features: 4096,
            max_mapped_faces: 20_000_000,
            max_bytes: 256 * 1024 * 1024,
            max_elapsed_ms: 60_000,
            max_manifest_bytes: 4 * 1024 * 1024,
            cancellation: None,
        }
    }
}

/// The actual exported bytes, supplied by root after the codec's reopen check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportIdentity {
    pub format: String,
    pub sha256: String,
    pub byte_length: u64,
    pub triangles: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportFaceRange {
    pub object: usize,
    pub object_id: String,
    pub mesh: usize,
    pub first_face: u64,
    pub face_count: u64,
    pub winding_reversed: bool,
}

/// Stored FM03 state behind a feature, when the revision has one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum StateLineage {
    Carried {
        parent: ModelBinding,
        edit_request_id: String,
        membership_sha256: String,
        changed_members: u64,
    },
    Unresolved {
        parent: ModelBinding,
        edit_request_id: String,
        parent_faces: u64,
        removed_members: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureLineage {
    /// What the membership was resolved from: FM02 selections or an FM03 carried blob.
    pub source: Option<CarrySource>,
    pub state: Option<StateLineage>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mapping", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExportMapping {
    /// Exact exporter triangle indices as sorted, disjoint, non-adjacent half-open runs.
    Direct {
        faces: u64,
        runs: Vec<[u64; 2]>,
        /// "3dp/export-face-set/1\0" + count + u64le indices.
        export_face_set_sha256: String,
        /// The FaceSet domain digest of the model membership (equals FaceSet::membership_sha256).
        model_face_set_sha256: String,
    },
    /// No exporter identity: FM03 left the feature unresolved or partially removed.
    Unresolved {
        reason: String,
        parent_faces: Option<u64>,
        removed_members: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MappedFeature {
    pub feature_id: String,
    pub name: String,
    pub protect: bool,
    pub lineage: FeatureLineage,
    pub mapping: ExportMapping,
}

/// Serialized as `feature-map.json`; `verify_feature_map` re-checks a parsed copy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureMap {
    pub schema: String,
    pub model: ModelBinding,
    pub export: ExportIdentity,
    pub face_order: String,
    pub ranges: Vec<ExportFaceRange>,
    pub features: Vec<MappedFeature>,
    /// Every feature has a direct mapping.
    pub complete: bool,
    pub unresolved_features: u64,
    pub protected_unresolved: Vec<String>,
    pub mapped_faces: u64,
    /// Builder accounting only; informational in the serialized record.
    pub retained_bytes: u64,
    pub does_not_establish: Vec<String>,
}

fn error(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    error("feature_map_binding_invalid", field, message, 2)
}
fn budget_error(field: &str, message: impl Into<String>) -> ModelError {
    error("feature_map_budget_exceeded", field, message, 2)
}
fn changed(message: impl Into<String>) -> ModelError {
    ModelError::new("model_artifact_changed", message, 5)
}

struct Budget<'a> {
    limits: &'a FeatureMapLimits,
    start: Instant,
    bytes: u64,
    faces: u64,
}

impl<'a> Budget<'a> {
    fn new(limits: &'a FeatureMapLimits) -> ModelResult<Self> {
        for (field, zero) in [
            ("max_features", limits.max_features == 0),
            ("max_mapped_faces", limits.max_mapped_faces == 0),
            ("max_bytes", limits.max_bytes == 0),
            ("max_elapsed_ms", limits.max_elapsed_ms == 0),
            ("max_manifest_bytes", limits.max_manifest_bytes == 0),
        ] {
            if zero {
                return Err(invalid(field, "Feature-map limits must be positive."));
            }
        }
        let budget = Self {
            limits,
            start: Instant::now(),
            bytes: 0,
            faces: 0,
        };
        budget.check()?;
        Ok(budget)
    }
    fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(error(
                "feature_map_cancelled",
                "cancellation",
                "Feature mapping was cancelled.",
                130,
            ));
        }
        if self.start.elapsed() > Duration::from_millis(self.limits.max_elapsed_ms) {
            return Err(budget_error(
                "max_elapsed_ms",
                "Feature mapping deadline exceeded.",
            ));
        }
        Ok(())
    }
    fn tick(&self, i: usize) -> ModelResult<()> {
        if i % CHUNK == 0 { self.check() } else { Ok(()) }
    }
    fn admit(&mut self, bytes: u64) -> ModelResult<()> {
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .filter(|&b| b <= self.limits.max_bytes)
            .ok_or_else(|| budget_error("max_bytes", "Feature-map bytes exceed max_bytes."))?;
        Ok(())
    }
    /// Return a transient admission (never more than was admitted).
    fn release(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_sub(bytes);
    }
    fn admit_faces(&mut self, faces: u64) -> ModelResult<()> {
        self.faces = self
            .faces
            .checked_add(faces)
            .filter(|&f| f <= self.limits.max_mapped_faces)
            .ok_or_else(|| {
                budget_error(
                    "max_mapped_faces",
                    "Mapped feature faces exceed max_mapped_faces in aggregate.",
                )
            })?;
        Ok(())
    }
    /// Empty vector with exactly `n` reserved, admitted first.
    fn vec<T>(&mut self, n: usize) -> ModelResult<Vec<T>> {
        self.admit((n as u64).saturating_mul(size_of::<T>() as u64))?;
        let mut v = Vec::new();
        v.try_reserve_exact(n)
            .map_err(|_| budget_error("max_bytes", "Feature-map allocation failed."))?;
        Ok(v)
    }
    /// Clone a string after admitting its bytes.
    fn string(&mut self, s: &str) -> ModelResult<String> {
        self.admit(s.len() as u64)?;
        Ok(s.to_owned())
    }
}

fn binding_bytes(b: &ModelBinding) -> u64 {
    (b.document_id.len() + b.revision.len() + b.revision_sha256.len()) as u64
}
/// Heap bytes of a cloned CarrySource (exact element capacities of a fresh clone).
fn source_bytes(source: &CarrySource) -> u64 {
    match source {
        CarrySource::DeclaredSelections { selections } => selections
            .iter()
            .map(|s| {
                size_of::<crate::modeller::select_store::SelectionRef>() as u64
                    + (s.id.len() + s.record_sha256.len() + s.membership_sha256.len()) as u64
                    + binding_bytes(&s.model)
            })
            .sum(),
        CarrySource::PriorCarry {
            revision,
            membership_sha256,
        } => binding_bytes(revision) + membership_sha256.len() as u64,
    }
}

fn det3(m: &Matrix4) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

/// Check the codec's ranges are exactly the declared flattening of this asset.
fn validate_ranges(
    asset: &ModelAsset,
    ranges: &[ObjectFaceRange],
    export: &ExportIdentity,
) -> ModelResult<()> {
    if ranges.len() != asset.objects.len() {
        return Err(invalid(
            "ranges",
            format!(
                "{} ranges for {} objects; every object must be exported in order.",
                ranges.len(),
                asset.objects.len()
            ),
        ));
    }
    let mut next = 0_u64;
    for (i, (object, range)) in asset.objects.iter().zip(ranges).enumerate() {
        let triangles = asset
            .meshes
            .get(object.mesh)
            .map(|m| m.triangles.len() as u64)
            .ok_or_else(|| invalid("asset", format!("object {i} names a missing mesh")))?;
        let det = det3(&object.transform);
        if range.object != i
            || range.mesh != object.mesh
            || range.face_count != triangles
            || range.first_face != next
        {
            return Err(invalid(
                "ranges",
                format!(
                    "range {i} is object {} mesh {} faces [{}, +{}); expected object {i} mesh {} faces [{next}, +{triangles})",
                    range.object, range.mesh, range.first_face, range.face_count, object.mesh
                ),
            ));
        }
        if !(det.is_finite() && det != 0.0) {
            return Err(invalid(
                "ranges",
                format!("object {i} has a singular or nonfinite transform"),
            ));
        }
        // Root decision: the codec preserves each world triangle's current corner order; a
        // reflected instance is NOT silently re-wound (FM04 reports it as world-inverted).
        if range.winding_reversed {
            return Err(invalid(
                "ranges",
                format!(
                    "range {i} declares reversed winding; exported corner order must be the current world order"
                ),
            ));
        }
        next = next
            .checked_add(triangles)
            .ok_or_else(|| invalid("ranges", "exported face count overflows"))?;
    }
    if next != export.triangles {
        return Err(invalid(
            "export.triangles",
            format!(
                "ranges cover {next} faces but the exported bytes hold {} triangles",
                export.triangles
            ),
        ));
    }
    Ok(())
}

fn validate_binding(
    record: &RevisionRecord,
    binding: &ModelBinding,
    asset: &ModelAsset,
    export: &ExportIdentity,
) -> ModelResult<()> {
    if binding.document_id != record.document_id
        || binding.revision != record.revision
        || !valid_digest(&binding.revision_sha256)
    {
        return Err(changed(
            "Feature-map binding does not name the exported revision.",
        ));
    }
    if asset.objects != record.objects
        || asset.meshes.len() != record.meshes.len()
        || asset
            .meshes
            .iter()
            .zip(&record.meshes)
            .any(|(mesh, stored)| mesh.id != stored.id)
    {
        return Err(changed(
            "The supplied asset's objects/meshes differ from the bound revision.",
        ));
    }
    if export.format.is_empty() || export.format.len() > 64 {
        return Err(invalid("export.format", "Export format must be named."));
    }
    if !valid_digest(&export.sha256) || export.byte_length == 0 {
        return Err(invalid(
            "export.sha256",
            "Export identity needs the actual bytes' SHA-256 and length.",
        ));
    }
    Ok(())
}

/// Exporter triangle index of a model face under validated ranges.
pub fn export_index(ranges: &[ExportFaceRange], face: FaceRef) -> Option<u64> {
    let range = ranges.get(face.object)?;
    (range.mesh == face.mesh && (face.face as u64) < range.face_count)
        .then(|| range.first_face + face.face as u64)
}

/// The model face behind an exporter triangle index (the inverse of `export_index`).
pub fn face_of(ranges: &[ExportFaceRange], index: u64) -> Option<FaceRef> {
    let at = ranges.partition_point(|r| r.first_face + r.face_count <= index);
    let range = ranges.get(at)?;
    (index >= range.first_face && index < range.first_face + range.face_count).then(|| FaceRef {
        object: range.object,
        mesh: range.mesh,
        face: (index - range.first_face) as usize,
    })
}

/// Expand direct runs into the exact indices for `Selector::Faces` (bounded by the caller).
pub fn indices(runs: &[[u64; 2]]) -> impl Iterator<Item = u64> + '_ {
    runs.iter().flat_map(|&[start, end]| start..end)
}

fn state_lineage(state: &FeatureState, budget: &mut Budget) -> ModelResult<StateLineage> {
    Ok(match state {
        FeatureState::Carried(c) => {
            budget.admit(
                binding_bytes(&c.parent)
                    + (c.edit_request_id.len() + c.membership_sha256.len()) as u64,
            )?;
            StateLineage::Carried {
                parent: c.parent.clone(),
                edit_request_id: c.edit_request_id.clone(),
                membership_sha256: c.membership_sha256.clone(),
                changed_members: c.changed_members,
            }
        }
        FeatureState::Unresolved(u) => {
            budget.admit(binding_bytes(&u.parent) + u.edit_request_id.len() as u64)?;
            StateLineage::Unresolved {
                parent: u.parent.clone(),
                edit_request_id: u.edit_request_id.clone(),
                parent_faces: u.parent_faces,
                removed_members: u.removed_members,
            }
        }
    })
}

fn clone_source(source: &CarrySource, budget: &mut Budget) -> ModelResult<CarrySource> {
    budget.admit(source_bytes(source))?;
    Ok(source.clone())
}

/// Map one resolved membership: validate every face against the ranges, hash both domains,
/// then build exact runs in a second pass (the run count is known before allocation).
fn map_direct(
    set: &FaceSet,
    ranges: &[ExportFaceRange],
    budget: &mut Budget,
) -> ModelResult<ExportMapping> {
    let faces = set.len() as u64;
    budget.admit_faces(faces)?;
    let mut model = Sha256::new();
    model.update(MODEL_FACE_SET_DOMAIN);
    model.update(faces.to_le_bytes());
    let mut export = Sha256::new();
    export.update(EXPORT_FACE_SET_DOMAIN);
    export.update(faces.to_le_bytes());
    let mut runs_needed = 0_usize;
    let mut previous: Option<u64> = None;
    for (i, &face) in set.faces().iter().enumerate() {
        budget.tick(i)?;
        let index = export_index(ranges, face).ok_or_else(|| {
            changed(format!(
                "Resolved face {face:?} does not index the exported asset."
            ))
        })?;
        if previous.is_some_and(|p| index <= p) {
            return Err(changed("Resolved membership is not in exporter order."));
        }
        if previous != index.checked_sub(1) || previous.is_none() {
            runs_needed += 1;
        }
        previous = Some(index);
        for v in [face.object as u64, face.mesh as u64, face.face as u64] {
            model.update(v.to_le_bytes());
        }
        export.update(index.to_le_bytes());
    }
    let mut runs = budget.vec::<[u64; 2]>(runs_needed)?;
    for (i, &face) in set.faces().iter().enumerate() {
        budget.tick(i)?;
        let index = export_index(ranges, face).expect("validated in the first pass");
        match runs.last_mut() {
            Some(run) if run[1] == index => run[1] = index + 1,
            _ => runs.push([index, index + 1]),
        }
    }
    debug_assert_eq!(runs.len(), runs_needed);
    // 64 hex characters each.
    budget.admit(128)?;
    Ok(ExportMapping::Direct {
        faces,
        runs,
        export_face_set_sha256: crate::evidence::hex_lower(&export.finalize()),
        model_face_set_sha256: crate::evidence::hex_lower(&model.finalize()),
    })
}

/// Build the exact feature map of an exported revision. See the module documentation.
pub fn build_feature_map(
    record: &RevisionRecord,
    binding: &ModelBinding,
    asset: &ModelAsset,
    ranges: &[ObjectFaceRange],
    export: &ExportIdentity,
    resolved: &[ResolvedFeature],
    limits: &FeatureMapLimits,
) -> ModelResult<FeatureMap> {
    let mut budget = Budget::new(limits)?;
    validate_binding(record, binding, asset, export)?;
    validate_ranges(asset, ranges, export)?;
    if resolved.len() != record.features.len() {
        return Err(invalid(
            "resolved",
            "Resolved features must be resolve_features output for this revision, one per declaration.",
        ));
    }
    if resolved.len() > limits.max_features {
        return Err(budget_error(
            "max_features",
            format!(
                "{} features exceed max_features {}",
                resolved.len(),
                limits.max_features
            ),
        ));
    }

    let mut mirror = budget.vec::<ExportFaceRange>(ranges.len())?;
    for (i, (range, object)) in ranges.iter().zip(&asset.objects).enumerate() {
        budget.tick(i)?;
        mirror.push(ExportFaceRange {
            object: range.object,
            object_id: budget.string(&object.id)?,
            mesh: range.mesh,
            first_face: range.first_face,
            face_count: range.face_count,
            winding_reversed: range.winding_reversed,
        });
    }

    let mut features = budget.vec::<MappedFeature>(resolved.len())?;
    let protected_count = resolved
        .iter()
        .filter(|f| f.protect && matches!(f.status, Resolution::Unresolved { .. }))
        .count();
    let mut protected_unresolved = budget.vec::<String>(protected_count)?;
    let mut unresolved = 0_u64;
    for (declaration, feature) in record.features.iter().zip(resolved) {
        budget.check()?;
        if feature.feature_id != declaration.id
            || feature.name != declaration.name
            || feature.protect != declaration.protect
        {
            return Err(invalid(
                "resolved",
                format!(
                    "Resolved feature {} does not match declaration {} in order, name or protection.",
                    feature.feature_id, declaration.id
                ),
            ));
        }
        let state = record
            .feature_states
            .iter()
            .find(|s| s.feature_id() == declaration.id);
        let state_lineage = state.map(|s| state_lineage(s, &mut budget)).transpose()?;
        let (source, mapping) = match &feature.status {
            Resolution::Resolved { set, source } => (
                Some(clone_source(source, &mut budget)?),
                map_direct(set, &mirror, &mut budget)?,
            ),
            Resolution::Unresolved { reason } => {
                unresolved += 1;
                if feature.protect {
                    // Within the capacity counted above.
                    protected_unresolved.push(budget.string(&feature.feature_id)?);
                }
                let (source, parent_faces, removed) = match state {
                    Some(FeatureState::Unresolved(u)) => (
                        Some(clone_source(&u.source, &mut budget)?),
                        Some(u.parent_faces),
                        Some(u.removed_members),
                    ),
                    _ => (None, None, None),
                };
                (
                    source,
                    ExportMapping::Unresolved {
                        reason: budget.string(reason)?,
                        parent_faces,
                        removed_members: removed,
                    },
                )
            }
        };
        features.push(MappedFeature {
            feature_id: budget.string(&feature.feature_id)?,
            name: budget.string(&feature.name)?,
            protect: feature.protect,
            lineage: FeatureLineage {
                source,
                state: state_lineage,
            },
            mapping,
        });
    }
    budget.admit(binding_bytes(binding) + (export.format.len() + export.sha256.len()) as u64)?;
    let schema = budget.string(FEATURE_MAP_SCHEMA)?;
    let face_order = budget.string(FACE_ORDER)?;
    let mut does_not_establish = budget.vec::<String>(DOES_NOT_ESTABLISH.len())?;
    for text in DOES_NOT_ESTABLISH {
        does_not_establish.push(budget.string(text)?);
    }
    budget.check()?;
    Ok(FeatureMap {
        schema,
        model: binding.clone(),
        export: export.clone(),
        face_order,
        ranges: mirror,
        complete: unresolved == 0,
        unresolved_features: unresolved,
        protected_unresolved,
        mapped_faces: budget.faces,
        retained_bytes: budget.bytes,
        features,
        does_not_establish,
    })
}

/// What `verify_feature_map` established about a parsed map.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MapAudit {
    pub direct: u64,
    pub unresolved: u64,
    /// Exporter indices whose both membership digests were recomputed.
    pub faces_rehashed: u64,
    /// Direct features whose model digest equals the stored FM03 carried membership digest.
    pub carried_bound: u64,
    /// Direct single-selection features whose model digest equals that selection's digest.
    pub selection_bound: u64,
    /// Direct multi-selection unions: digests recomputed, but their relation to the source
    /// selections needs those selections' membership blobs, which this check does not read.
    pub union_relation_unverified: u64,
}

fn mismatch(message: impl Into<String>) -> ModelError {
    error("feature_map_mismatch", "feature_map", message, 5)
}

/// Re-check a parsed `feature-map.json` against its bound revision record and the actual
/// export identity, with no geometry or blob loads. Recomputes BOTH membership digests from
/// the runs and the validated ranges (exporter order equals FaceSet order), and checks every
/// feature's lineage against the revision's declarations and FM03 states exactly.
pub fn verify_feature_map(
    map: &FeatureMap,
    revision: &RevisionRecord,
    model: &ModelBinding,
    export: &ExportIdentity,
    limits: &FeatureMapLimits,
) -> ModelResult<MapAudit> {
    let mut budget = Budget::new(limits)?;
    if map.schema != FEATURE_MAP_SCHEMA
        || map.face_order != FACE_ORDER
        || map.does_not_establish.len() != DOES_NOT_ESTABLISH.len()
        || map
            .does_not_establish
            .iter()
            .zip(DOES_NOT_ESTABLISH)
            .any(|(a, b)| a != b)
    {
        return Err(mismatch("Feature-map schema or declared scope changed."));
    }
    if &map.model != model
        || model.document_id != revision.document_id
        || model.revision != revision.revision
        || &map.export != export
    {
        return Err(mismatch(
            "Feature map does not bind this exact revision and exported bytes.",
        ));
    }
    // Ranges: the declared flattening of the revision's objects and stored mesh counts.
    if map.ranges.len() != revision.objects.len() {
        return Err(mismatch("Object range inventory changed."));
    }
    let mut next = 0_u64;
    for (i, (range, object)) in map.ranges.iter().zip(&revision.objects).enumerate() {
        let count = revision
            .meshes
            .get(object.mesh)
            .map(|m| m.triangles.count)
            .ok_or_else(|| mismatch("Revision mesh index invalid."))?;
        if range.object != i
            || range.object_id != object.id
            || range.mesh != object.mesh
            || range.first_face != next
            || range.face_count != count
            || range.winding_reversed
        {
            return Err(mismatch(format!(
                "Range {i} differs from the revision flattening."
            )));
        }
        next = next
            .checked_add(count)
            .ok_or_else(|| mismatch("Triangle inventory overflow."))?;
    }
    if next != export.triangles {
        return Err(mismatch("Ranges do not cover the exported triangles."));
    }
    if map.features.len() != revision.features.len() {
        return Err(mismatch("Feature inventory changed."));
    }
    let mut audit = MapAudit::default();
    let mut protected = 0_usize;
    for (mapped, declaration) in map.features.iter().zip(&revision.features) {
        budget.check()?;
        if mapped.feature_id != declaration.id
            || mapped.name != declaration.name
            || mapped.protect != declaration.protect
        {
            return Err(mismatch(format!(
                "Feature {} identity or protection changed.",
                declaration.id
            )));
        }
        let state = revision
            .feature_states
            .iter()
            .find(|s| s.feature_id() == declaration.id);
        let lineage = &mapped.lineage;
        match (&mapped.mapping, state) {
            (
                ExportMapping::Direct {
                    faces,
                    runs,
                    export_face_set_sha256,
                    model_face_set_sha256,
                },
                _,
            ) => {
                let (count, export_hash, model_hash) =
                    rehash_runs(runs, &map.ranges, export.triangles, &mut budget)?;
                if count == 0
                    || count != *faces
                    || &export_hash != export_face_set_sha256
                    || &model_hash != model_face_set_sha256
                {
                    return Err(mismatch(format!(
                        "Feature {} membership count or digest does not match its runs.",
                        declaration.id
                    )));
                }
                audit.direct += 1;
                audit.faces_rehashed += count;
                match state {
                    Some(FeatureState::Carried(c)) => {
                        let expected_state = StateLineage::Carried {
                            parent: c.parent.clone(),
                            edit_request_id: c.edit_request_id.clone(),
                            membership_sha256: c.membership_sha256.clone(),
                            changed_members: c.changed_members,
                        };
                        let expected_source = CarrySource::PriorCarry {
                            revision: model.clone(),
                            membership_sha256: c.membership_sha256.clone(),
                        };
                        if lineage.state.as_ref() != Some(&expected_state)
                            || lineage.source.as_ref() != Some(&expected_source)
                            || *model_face_set_sha256 != c.membership_sha256
                            || count != c.faces
                        {
                            return Err(mismatch(format!(
                                "Feature {} is not the stored FM03 carried membership.",
                                declaration.id
                            )));
                        }
                        audit.carried_bound += 1;
                    }
                    Some(FeatureState::Unresolved(_)) => {
                        return Err(mismatch(format!(
                            "Feature {} is unresolved in the revision but mapped directly.",
                            declaration.id
                        )));
                    }
                    None => {
                        let expected_source = CarrySource::DeclaredSelections {
                            selections: declaration.selections.clone(),
                        };
                        if lineage.state.is_some()
                            || lineage.source.as_ref() != Some(&expected_source)
                        {
                            return Err(mismatch(format!(
                                "Feature {} lineage differs from its declared selections.",
                                declaration.id
                            )));
                        }
                        match declaration.selections.as_slice() {
                            [only] if only.membership_sha256 == *model_face_set_sha256 => {
                                audit.selection_bound += 1;
                            }
                            [_] => {
                                return Err(mismatch(format!(
                                    "Feature {} membership differs from its only selection.",
                                    declaration.id
                                )));
                            }
                            _ => audit.union_relation_unverified += 1,
                        }
                    }
                }
            }
            (
                ExportMapping::Unresolved {
                    reason,
                    parent_faces,
                    removed_members,
                },
                Some(FeatureState::Unresolved(u)),
            ) => {
                let expected_state = StateLineage::Unresolved {
                    parent: u.parent.clone(),
                    edit_request_id: u.edit_request_id.clone(),
                    parent_faces: u.parent_faces,
                    removed_members: u.removed_members,
                };
                if *reason != u.reason
                    || *parent_faces != Some(u.parent_faces)
                    || *removed_members != Some(u.removed_members)
                    || lineage.state.as_ref() != Some(&expected_state)
                    || lineage.source.as_ref() != Some(&u.source)
                {
                    return Err(mismatch(format!(
                        "Feature {} differs from its stored FM03 unresolved state.",
                        declaration.id
                    )));
                }
                audit.unresolved += 1;
                protected += usize::from(declaration.protect);
            }
            (ExportMapping::Unresolved { .. }, _) => {
                return Err(mismatch(format!(
                    "Feature {} is unresolved without a stored FM03 unresolved state.",
                    declaration.id
                )));
            }
        }
    }
    let protected_ids = map
        .features
        .iter()
        .filter(|f| f.protect && matches!(f.mapping, ExportMapping::Unresolved { .. }))
        .map(|f| f.feature_id.as_str());
    if map.complete != (audit.unresolved == 0)
        || map.unresolved_features != audit.unresolved
        || map.mapped_faces != audit.faces_rehashed
        || map.protected_unresolved.len() != protected
        || !map
            .protected_unresolved
            .iter()
            .map(String::as_str)
            .eq(protected_ids)
    {
        return Err(mismatch("Feature-map summary disagrees with its features."));
    }
    budget.check()?;
    Ok(audit)
}

/// Validate runs (sorted, disjoint, non-adjacent, inside the export) and recompute the export
/// and model digests. Each exporter index maps back through the validated ranges.
fn rehash_runs(
    runs: &[[u64; 2]],
    ranges: &[ExportFaceRange],
    triangles: u64,
    budget: &mut Budget,
) -> ModelResult<(u64, String, String)> {
    let mut count = 0_u64;
    let mut previous_end: Option<u64> = None;
    for &[start, end] in runs {
        // Merged runs never touch: a gap of at least one face separates them.
        if start >= end || end > triangles || previous_end.is_some_and(|p| start <= p) {
            return Err(mismatch(
                "Face runs are unsorted, empty, touching or out of range.",
            ));
        }
        previous_end = Some(end);
        count = count
            .checked_add(end - start)
            .ok_or_else(|| mismatch("Face count overflow."))?;
    }
    budget.admit_faces(count)?;
    let mut export = Sha256::new();
    export.update(EXPORT_FACE_SET_DOMAIN);
    export.update(count.to_le_bytes());
    let mut model = Sha256::new();
    model.update(MODEL_FACE_SET_DOMAIN);
    model.update(count.to_le_bytes());
    for (i, index) in indices(runs).enumerate() {
        budget.tick(i)?;
        let face = face_of(ranges, index).ok_or_else(|| mismatch("Run index outside ranges."))?;
        export.update(index.to_le_bytes());
        for v in [face.object as u64, face.mesh as u64, face.face as u64] {
            model.update(v.to_le_bytes());
        }
    }
    Ok((
        count,
        crate::evidence::hex_lower(&export.finalize()),
        crate::evidence::hex_lower(&model.finalize()),
    ))
}

/// The caller's bounded exact-artifact reader: (document-relative path, expected SHA-256,
/// maximum bytes). It must refuse before allocating more than the maximum, and must not
/// follow symlinks or leave the document root. The digest is re-checked here regardless.
pub type ArtifactRead<'a> = dyn FnMut(&str, &str, u64) -> ModelResult<Vec<u8>> + 'a;

/// What `prove_feature_map_sources` established beyond `verify_feature_map`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SourceProof {
    pub audit: MapAudit,
    /// Direct features whose runs equal, tuple for tuple, the revision's stored FM03 carried
    /// membership blob.
    pub carried_proven: u64,
    /// Direct features whose runs equal, tuple for tuple, the union of their FM02 selection
    /// membership blobs (each selection record hash-bound, each source revision proven by
    /// `prove_carry`). This includes multi-selection unions.
    pub selections_proven: u64,
    pub selection_records_read: u64,
    /// Distinct source revisions other than the exported one, proven by `prove_carry`.
    pub source_revisions_proven: u64,
    pub faces_compared: u64,
    pub does_not_establish: &'static [&'static str],
}

const PROOF_DOES_NOT_ESTABLISH: &[&str] = &[
    "that exported triangle i has the model face's world geometry (codec reopen + FSlicer import own that)",
    "FM03 carried geometry digests (after_geometry_sha256): recomputing them needs positions; this proof reads no geometry",
    "geometric coverage, faithfulness or requirement satisfaction of any feature",
];

/// Fetch one hash-bound artifact under an admitted transient cap.
fn fetch(
    read: &mut ArtifactRead,
    budget: &mut Budget,
    path: &str,
    sha256: &str,
    max: u64,
) -> ModelResult<Vec<u8>> {
    budget.check()?;
    budget.admit(max)?;
    let bytes = read(path, sha256, max);
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(error) => {
            budget.release(max);
            return Err(error);
        }
    };
    if bytes.len() as u64 > max || crate::evidence::digest_bytes(&bytes) != sha256 {
        budget.release(max);
        return Err(mismatch(format!("{path} is not the hash-bound artifact.")));
    }
    Ok(bytes)
}

/// Validate a stored membership buffer reference for `count` faces.
fn membership_ref(buffer: &BufferRef, count: u64) -> ModelResult<()> {
    buffer
        .validate(BufferKind::SelectionFaces, ComponentType::U64, 3)
        .map_err(|_| mismatch("Membership buffer has the wrong type."))?;
    if buffer.count != count || count.checked_mul(24) != Some(buffer.byte_length) {
        return Err(mismatch("Membership buffer count or length disagrees."));
    }
    Ok(())
}

fn tuple(bytes: &[u8], i: usize) -> [u64; 3] {
    std::array::from_fn(|k| {
        let at = i * 24 + k * 8;
        u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
    })
}

/// Decode a membership blob exactly as the FM02/FM03 readers do: strictly increasing tuples,
/// each a valid face of `revision` (object's own mesh, face < stored triangle count), and the
/// FaceSet domain digest must equal `digest`.
fn check_membership(
    bytes: &[u8],
    revision: &RevisionRecord,
    digest: &str,
    budget: &Budget,
) -> ModelResult<()> {
    let count = bytes.len() / 24;
    let mut domain = Sha256::new();
    domain.update(MODEL_FACE_SET_DOMAIN);
    domain.update((count as u64).to_le_bytes());
    let mut previous: Option<[u64; 3]> = None;
    for i in 0..count {
        budget.tick(i)?;
        let t = tuple(bytes, i);
        let object = usize::try_from(t[0])
            .ok()
            .and_then(|o| revision.objects.get(o))
            .ok_or_else(|| mismatch("Stored membership names an absent object."))?;
        let faces = revision
            .meshes
            .get(object.mesh)
            .map(|m| m.triangles.count)
            .ok_or_else(|| mismatch("Stored membership names an absent mesh."))?;
        if t[1] != object.mesh as u64 || t[2] >= faces || previous.is_some_and(|p| p >= t) {
            return Err(mismatch(
                "Stored membership is not a strictly increasing set of this revision's faces.",
            ));
        }
        previous = Some(t);
        for v in t {
            domain.update(v.to_le_bytes());
        }
    }
    if crate::evidence::hex_lower(&domain.finalize()) != digest {
        return Err(mismatch(
            "Stored membership digest disagrees with its bytes.",
        ));
    }
    Ok(())
}

/// The map's direct membership as model tuples, in exporter (= FaceSet) order.
fn map_tuples<'a>(
    runs: &'a [[u64; 2]],
    ranges: &'a [ExportFaceRange],
) -> impl Iterator<Item = Option<[u64; 3]>> + 'a {
    indices(runs).map(move |index| {
        face_of(ranges, index).map(|f| [f.object as u64, f.mesh as u64, f.face as u64])
    })
}

/// Compare the union of sorted memberships (k-way merge, duplicates collapsed) with the map.
fn union_equals(
    blobs: &[Vec<u8>],
    runs: &[[u64; 2]],
    ranges: &[ExportFaceRange],
    budget: &Budget,
) -> ModelResult<u64> {
    let mut cursors = vec![0_usize; blobs.len()];
    let mut expected = map_tuples(runs, ranges);
    let mut compared = 0_u64;
    let mut last: Option<[u64; 3]> = None;
    loop {
        budget.tick(compared as usize)?;
        let next = (0..blobs.len())
            .filter(|&b| cursors[b] < blobs[b].len() / 24)
            .map(|b| (tuple(&blobs[b], cursors[b]), b))
            .min();
        let Some((value, b)) = next else { break };
        cursors[b] += 1;
        if last == Some(value) {
            continue; // the same face in another selection
        }
        last = Some(value);
        if expected.next() != Some(Some(value)) {
            return Err(mismatch(
                "Map runs differ from the stored source membership.",
            ));
        }
        compared += 1;
    }
    if expected.next().is_some() {
        return Err(mismatch(
            "Map runs name faces outside the stored source membership.",
        ));
    }
    Ok(compared)
}

/// `verify_feature_map`, then prove every direct membership against the actual immutable
/// source bytes through `read`. Reads only JSON records and membership blobs; no positions,
/// triangles or asset load. Exact FM02/FM03 semantics: selection records bound by
/// `SelectionRef.record_sha256`, source revisions bound by `revision_sha256` and proven by
/// `feature::prove_carry` against the exported revision, membership tuples validated against
/// the exported revision's stored mesh counts.
pub fn prove_feature_map_sources(
    map: &FeatureMap,
    revision: &RevisionRecord,
    model: &ModelBinding,
    export: &ExportIdentity,
    read: &mut ArtifactRead,
    limits: &FeatureMapLimits,
) -> ModelResult<SourceProof> {
    let audit = verify_feature_map(map, revision, model, export, limits)?;
    let mut budget = Budget::new(limits)?;
    let mut proof = SourceProof {
        audit,
        does_not_establish: PROOF_DOES_NOT_ESTABLISH,
        ..SourceProof::default()
    };
    // Proven source revisions (bounded by the selections read).
    let mut proven: Vec<ModelBinding> = Vec::new();
    for (mapped, declaration) in map.features.iter().zip(&revision.features) {
        budget.check()?;
        let ExportMapping::Direct { faces, runs, .. } = &mapped.mapping else {
            continue; // unresolved: no membership exists to prove
        };
        let state = revision
            .feature_states
            .iter()
            .find(|s| s.feature_id() == declaration.id);
        match state {
            Some(FeatureState::Carried(c)) => {
                membership_ref(&c.membership, c.faces)?;
                let bytes = fetch(
                    read,
                    &mut budget,
                    &c.membership.path,
                    &c.membership.sha256,
                    c.membership.byte_length,
                )?;
                let result = check_membership(&bytes, revision, &c.membership_sha256, &budget)
                    .and_then(|()| {
                        union_equals(std::slice::from_ref(&bytes), runs, &map.ranges, &budget)
                    });
                drop(bytes);
                budget.release(c.membership.byte_length);
                proof.faces_compared += result?;
                proof.carried_proven += 1;
            }
            Some(FeatureState::Unresolved(_)) => {
                return Err(mismatch("A state-unresolved feature is mapped directly."));
            }
            None => {
                let mut blobs: Vec<Vec<u8>> = Vec::new();
                let mut held = 0_u64;
                let outcome = (|| -> ModelResult<u64> {
                    budget.admit((declaration.selections.len() * size_of::<Vec<u8>>()) as u64)?;
                    held += (declaration.selections.len() * size_of::<Vec<u8>>()) as u64;
                    blobs
                        .try_reserve_exact(declaration.selections.len())
                        .map_err(|_| budget_error("max_bytes", "Cannot reserve selections."))?;
                    for selection in &declaration.selections {
                        let record = read_selection_record(
                            read,
                            &mut budget,
                            &selection.id,
                            &selection.record_sha256,
                            limits.max_manifest_bytes,
                        )?;
                        proof.selection_records_read += 1;
                        if record.schema != SELECTION_SCHEMA
                            || record.id != selection.id
                            || record.model != selection.model
                            || record.membership_sha256 != selection.membership_sha256
                        {
                            return Err(mismatch(format!(
                                "Selection {} record disagrees with its reference.",
                                selection.id
                            )));
                        }
                        membership_ref(&record.membership, record.membership.count)?;
                        if selection.model != *model && !proven.contains(&selection.model) {
                            prove_source(
                                read,
                                &mut budget,
                                &selection.model,
                                model,
                                revision,
                                limits.max_manifest_bytes,
                            )?;
                            proven.try_reserve(1).map_err(|_| {
                                budget_error("max_bytes", "Cannot record proven revision.")
                            })?;
                            proven.push(selection.model.clone());
                            proof.source_revisions_proven += 1;
                        }
                        let bytes = fetch(
                            read,
                            &mut budget,
                            &record.membership.path,
                            &record.membership.sha256,
                            record.membership.byte_length,
                        )?;
                        held += record.membership.byte_length;
                        check_membership(&bytes, revision, &selection.membership_sha256, &budget)?;
                        blobs.push(bytes);
                    }
                    union_equals(&blobs, runs, &map.ranges, &budget)
                })();
                drop(blobs);
                budget.release(held);
                let compared = outcome?;
                if compared != *faces {
                    return Err(mismatch("Selection union size differs from the map."));
                }
                proof.faces_compared += compared;
                proof.selections_proven += 1;
            }
        }
    }
    budget.check()?;
    Ok(proof)
}

/// Read and strictly parse `selections/<id>.json`, bound by the reference's record digest.
fn read_selection_record(
    read: &mut ArtifactRead,
    budget: &mut Budget,
    id: &str,
    record_sha256: &str,
    max: u64,
) -> ModelResult<SelectionRecord> {
    if !valid_handle(id) {
        return Err(mismatch("Invalid selection handle."));
    }
    let path = format!("selections/{id}.json");
    let bytes = fetch(read, budget, &path, record_sha256, max)?;
    // The parsed tree is transient and bounded by the admitted manifest cap.
    let parsed = serde_json::from_slice::<SelectionRecord>(&bytes)
        .map_err(|e| mismatch(format!("{path}: {e}")));
    drop(bytes);
    budget.release(max);
    parsed
}

/// Read the selection's exact source revision and prove its inventory byte-equal to the
/// exported revision with the existing `prove_carry` (no geometry load).
fn prove_source(
    read: &mut ArtifactRead,
    budget: &mut Budget,
    source: &ModelBinding,
    model: &ModelBinding,
    revision: &RevisionRecord,
    max: u64,
) -> ModelResult<()> {
    if source.document_id != model.document_id || !valid_revision(&source.revision) {
        return Err(mismatch("Selection source revision identity is invalid."));
    }
    let path = format!("revisions/{}/record.json", source.revision);
    let bytes = fetch(read, budget, &path, &source.revision_sha256, max)?;
    let parsed = serde_json::from_slice::<RevisionRecord>(&bytes)
        .map_err(|e| mismatch(format!("{path}: {e}")));
    drop(bytes);
    budget.release(max);
    prove_carry(source, &parsed?, model, revision).map(|_| ())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::modeller::document::{
        AssetCounts, BufferKind, BufferRef, ComponentType, MeshRecord, SourceRecord,
    };
    use crate::modeller::feature::{
        CarriedFeature, CarryProof, FeatureDeclaration, UnresolvedFeature,
    };
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelObject};
    use crate::modeller::select_store::SelectionRef;

    fn binding() -> ModelBinding {
        ModelBinding {
            document_id: "doc".into(),
            revision: "r0002".into(),
            revision_sha256: "a".repeat(64),
        }
    }
    fn buffer(kind: BufferKind, ty: ComponentType, arity: u32, c: char) -> BufferRef {
        BufferRef {
            path: format!("blobs/{}", c.to_string().repeat(64)),
            sha256: c.to_string().repeat(64),
            byte_length: arity as u64 * ty.byte_width(),
            count: 1,
            component_type: ty,
            arity,
            kind,
        }
    }
    fn mesh(id: &str, positions: Vec<[f64; 3]>, triangles: Vec<[u32; 3]>) -> Mesh {
        let n = triangles.len();
        Mesh {
            id: id.into(),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; n],
        }
    }
    /// "pair": 4 faces placed by object a (identity) and object b (mirrored in x);
    /// "tri2": 2 faces placed by object c. Flattening: a [0,4), b [4,8), c [8,10).
    pub(crate) fn asset() -> ModelAsset {
        let quad = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
            [2.0, 1.0, 0.0],
        ];
        let mut mirror = IDENTITY;
        mirror[0][0] = -1.0;
        let mut shift = IDENTITY;
        shift[0][3] = 10.0;
        let object = |id: &str, mesh, transform| ModelObject {
            id: id.into(),
            name: id.into(),
            mesh,
            transform,
        };
        ModelAsset {
            meshes: vec![
                mesh(
                    "pair",
                    quad,
                    vec![[0, 1, 4], [0, 4, 3], [1, 2, 5], [1, 5, 4]],
                ),
                mesh(
                    "tri2",
                    vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]],
                    vec![[0, 1, 2], [1, 3, 2]],
                ),
            ],
            objects: vec![
                object("a", 0, IDENTITY),
                object("b", 0, mirror),
                object("c", 1, shift),
            ],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    fn ranges() -> Vec<ObjectFaceRange> {
        [(0, 0, 0, 4), (1, 0, 4, 4), (2, 1, 8, 2)]
            .into_iter()
            .map(|(object, mesh, first_face, face_count)| ObjectFaceRange {
                object,
                mesh,
                first_face,
                face_count,
                winding_reversed: false,
            })
            .collect()
    }
    fn export() -> ExportIdentity {
        ExportIdentity {
            format: "binary_stl".into(),
            sha256: "e".repeat(64),
            byte_length: 84 + 10 * 50,
            triangles: 10,
        }
    }
    fn declaration(id: &str, protect: bool) -> FeatureDeclaration {
        let model = ModelBinding {
            revision: "r0001".into(),
            ..binding()
        };
        FeatureDeclaration {
            revisions: Vec::new(),
            id: id.into(),
            name: format!("name-{id}"),
            selections: vec![SelectionRef {
                id: "s0001".into(),
                record_sha256: "b".repeat(64),
                membership_sha256: "c".repeat(64),
                model: model.clone(),
            }],
            carry: vec![CarryProof {
                source: model.clone(),
                parent: model,
                inventory_sha256: "d".repeat(64),
                mesh_count: 2,
                object_count: 3,
                material_count: 0,
                texture_count: 0,
            }],
            protect,
            description: None,
            kind: None,
            constraints: Vec::new(),
            source_bindings: Vec::new(),
        }
    }
    fn record(a: &ModelAsset, features: Vec<FeatureDeclaration>) -> RevisionRecord {
        let parent = ModelBinding {
            revision: "r0001".into(),
            ..binding()
        };
        let unresolved = UnresolvedFeature {
            feature_id: "f0003".into(),
            parent: parent.clone(),
            edit_request_id: "req-1".into(),
            source: CarrySource::DeclaredSelections {
                selections: features[2].selections.clone(),
            },
            parent_union_sha256: "f".repeat(64),
            parent_faces: 3,
            removed_members: 1,
            reason: "1 of 3 members removed by the edit".into(),
        };
        let carried = CarriedFeature {
            declared_mapping: None,
            feature_id: "f0002".into(),
            parent,
            edit_request_id: "req-1".into(),
            source: CarrySource::DeclaredSelections {
                selections: features[1].selections.clone(),
            },
            parent_union_sha256: "f".repeat(64),
            membership: buffer(BufferKind::SelectionFaces, ComponentType::U64, 3, '9'),
            // The stored carried digest is the actual membership's FaceSet digest.
            membership_sha256: set(a, F2).membership_sha256(),
            faces: 4,
            changed_members: 2,
            before_geometry_sha256: "1".repeat(64),
            after_geometry_sha256: "2".repeat(64),
            protect: false,
            shape_permitted: false,
        };
        RevisionRecord {
            schema: "3dp/model-revision/1".into(),
            document_id: "doc".into(),
            revision: "r0002".into(),
            parent: None,
            features,
            feature_states: vec![
                FeatureState::Carried(carried),
                FeatureState::Unresolved(unresolved),
            ],
            edit: None,
            source: SourceRecord {
                original_path: "x".into(),
                format: "glb".into(),
                blob: buffer(BufferKind::Source, ComponentType::U8, 1, '3'),
            },
            counts: AssetCounts {
                meshes: 2,
                vertices: 10,
                triangles: 6,
                objects: 3,
                materials: 0,
                textures: 0,
                texture_bytes: 0,
            },
            meshes: a
                .meshes
                .iter()
                .map(|m| MeshRecord {
                    id: m.id.clone(),
                    positions: buffer(BufferKind::Positions, ComponentType::F64, 3, '4'),
                    triangles: BufferRef {
                        count: m.triangles.len() as u64,
                        ..buffer(BufferKind::Triangles, ComponentType::U32, 3, '5')
                    },
                    corner_normals: None,
                    corner_uv0: None,
                    corner_colours: None,
                    face_materials: buffer(BufferKind::FaceMaterials, ComponentType::U32, 1, '6'),
                })
                .collect(),
            objects: a.objects.clone(),
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
            intent_sources: Vec::new(),
            lineage: None,
        }
    }
    pub(crate) fn set(a: &ModelAsset, faces: &[(usize, usize, usize)]) -> FaceSet {
        FaceSet::from_faces(
            a,
            faces
                .iter()
                .map(|&(object, mesh, face)| FaceRef { object, mesh, face }),
        )
        .unwrap()
    }
    fn resolved(a: &ModelAsset, decls: &[FeatureDeclaration]) -> Vec<ResolvedFeature> {
        resolved_for(a, decls, &binding())
    }
    /// What `resolve_features` returns on the revision bound by `model`.
    fn resolved_for(
        a: &ModelAsset,
        decls: &[FeatureDeclaration],
        model: &ModelBinding,
    ) -> Vec<ResolvedFeature> {
        let direct = |d: &FeatureDeclaration, set: FaceSet, source: CarrySource| ResolvedFeature {
            feature_id: d.id.clone(),
            name: d.name.clone(),
            protect: d.protect,
            status: Resolution::Resolved { set, source },
        };
        vec![
            direct(
                &decls[0],
                set(a, F1),
                CarrySource::DeclaredSelections {
                    selections: decls[0].selections.clone(),
                },
            ),
            direct(
                &decls[1],
                set(a, F2),
                CarrySource::PriorCarry {
                    revision: model.clone(),
                    membership_sha256: set(a, F2).membership_sha256(),
                },
            ),
            ResolvedFeature {
                feature_id: decls[2].id.clone(),
                name: decls[2].name.clone(),
                protect: decls[2].protect,
                status: Resolution::Unresolved {
                    reason: "1 of 3 members removed by the edit".into(),
                },
            },
        ]
    }
    pub(crate) const F1: &[(usize, usize, usize)] =
        &[(0, 0, 1), (0, 0, 2), (1, 0, 0), (1, 0, 3), (2, 1, 1)];
    const F2: &[(usize, usize, usize)] = &[(1, 0, 1), (1, 0, 2), (1, 0, 3), (2, 1, 0)];
    /// f0001's only selection carries its actual membership digest, as FM02 records it.
    /// Sol3's declaration-constraint shape (intent.rs declaration fixture).
    pub(crate) fn opening(id: &str) -> crate::modeller::intent::FeatureConstraint {
        crate::modeller::intent::FeatureConstraint {
            id: id.into(),
            purpose: "Keep passage open".into(),
            class: crate::manufacturing::RequirementClass::HardGeometry,
            stage: crate::manufacturing::AcceptanceStage::AfterRemoval,
            criterion: crate::manufacturing::Criterion::PreserveOpening {
                minimum_clearance_mm: 2.4,
            },
            evidence_method: "measured clearance".into(),
            qualification: None,
            origin: crate::modeller::intent::ConstraintOrigin::Declaration {
                conversation: "print-thread-7".into(),
            },
        }
    }
    fn decls(a: &ModelAsset, protect_third: bool) -> Vec<FeatureDeclaration> {
        let mut first = declaration("f0001", true);
        first.selections[0].membership_sha256 = set(a, F1).membership_sha256();
        // A protected feature carries a complete declared constraint.
        first.constraints = vec![opening("keep-opening")];
        vec![
            first,
            declaration("f0002", false),
            declaration("f0003", protect_third),
        ]
    }
    fn build(
        a: &ModelAsset,
        r: &RevisionRecord,
        rs: &[ObjectFaceRange],
        res: &[ResolvedFeature],
        limits: &FeatureMapLimits,
    ) -> ModelResult<FeatureMap> {
        build_feature_map(r, &binding(), a, rs, &export(), res, limits)
    }
    pub(crate) fn export_hash(indices: &[u64]) -> String {
        let mut h = Sha256::new();
        h.update(EXPORT_FACE_SET_DOMAIN);
        h.update((indices.len() as u64).to_le_bytes());
        for i in indices {
            h.update(i.to_le_bytes());
        }
        crate::evidence::hex_lower(&h.finalize())
    }

    #[test]
    fn resolved_features_map_to_exact_exporter_indices_and_unresolved_stays_unresolved() {
        let a = asset();
        let d = decls(&a, false);
        let r = record(&a, d.clone());
        let res = resolved(&a, &d);
        let map = build(&a, &r, &ranges(), &res, &FeatureMapLimits::default()).unwrap();
        assert_eq!(
            (map.schema.as_str(), &map.model, &map.export),
            (FEATURE_MAP_SCHEMA, &binding(), &export())
        );
        assert_eq!(
            map.ranges
                .iter()
                .map(|r| (r.object_id.as_str(), r.first_face, r.face_count))
                .collect::<Vec<_>>(),
            vec![("a", 0, 4), ("b", 4, 4), ("c", 8, 2)]
        );
        // f0001: (0,0,1)->1 (0,0,2)->2 (1,0,0)->4 (1,0,3)->7 (2,1,1)->9.
        let ExportMapping::Direct {
            faces,
            runs,
            export_face_set_sha256,
            model_face_set_sha256,
        } = &map.features[0].mapping
        else {
            panic!("{:?}", map.features[0].mapping)
        };
        assert_eq!(*faces, 5);
        assert_eq!(runs, &vec![[1, 3], [4, 5], [7, 8], [9, 10]]);
        assert_eq!(indices(runs).collect::<Vec<_>>(), vec![1, 2, 4, 7, 9]);
        assert_eq!(export_face_set_sha256, &export_hash(&[1, 2, 4, 7, 9]));
        let Resolution::Resolved { set: first, .. } = &res[0].status else {
            unreachable!()
        };
        assert_eq!(model_face_set_sha256, &first.membership_sha256());
        assert!(map.features[0].protect);
        assert!(matches!(
            map.features[0].lineage.source,
            Some(CarrySource::DeclaredSelections { .. })
        ));
        // f0002 is contiguous across the b/c object boundary: one run [5, 9).
        let ExportMapping::Direct { runs, .. } = &map.features[1].mapping else {
            panic!()
        };
        assert_eq!(runs, &vec![[5, 9]]);
        assert!(matches!(
            map.features[1].lineage.source,
            Some(CarrySource::PriorCarry { .. })
        ));
        assert!(matches!(
            map.features[1].lineage.state,
            Some(StateLineage::Carried {
                changed_members: 2,
                ..
            })
        ));
        // f0003: FM03 partial removal is preserved, with no indices.
        assert_eq!(
            map.features[2].mapping,
            ExportMapping::Unresolved {
                reason: "1 of 3 members removed by the edit".into(),
                parent_faces: Some(3),
                removed_members: Some(1),
            }
        );
        assert!(matches!(
            map.features[2].lineage.state,
            Some(StateLineage::Unresolved { .. })
        ));
        assert_eq!(
            (map.complete, map.unresolved_features, map.mapped_faces),
            (false, 1, 9)
        );
        assert!(map.protected_unresolved.is_empty());
        assert!(map.retained_bytes > 0);
        // Inverse correspondence over every exported triangle.
        for index in 0..10 {
            let face = face_of(&map.ranges, index).unwrap();
            assert_eq!(export_index(&map.ranges, face), Some(index));
        }
        assert_eq!(face_of(&map.ranges, 10), None);
        assert_eq!(
            face_of(&map.ranges, 5),
            Some(FaceRef {
                object: 1,
                mesh: 0,
                face: 1
            })
        );
    }

    #[test]
    fn protected_unresolved_feature_is_reported_not_dropped() {
        let a = asset();
        let d = decls(&a, true);
        let r = record(&a, d.clone());
        let map = build(
            &a,
            &r,
            &ranges(),
            &resolved(&a, &d),
            &FeatureMapLimits::default(),
        )
        .unwrap();
        assert_eq!(map.protected_unresolved, vec!["f0003".to_string()]);
        assert!(!map.complete);
        assert_eq!(map.features.len(), 3);
    }

    #[test]
    fn codec_ranges_must_be_the_exact_flattening() {
        let a = asset();
        let d = decls(&a, false);
        let r = record(&a, d.clone());
        let res = resolved(&a, &d);
        let limits = FeatureMapLimits::default();
        let mutations: Vec<(&str, Box<dyn Fn(&mut Vec<ObjectFaceRange>)>)> = vec![
            ("ranges", Box::new(|r| r[1].face_count = 3)),
            ("ranges", Box::new(|r| r[2].first_face = 9)),
            ("ranges", Box::new(|r| r[1].mesh = 1)),
            ("ranges", Box::new(|r| r[0].object = 1)),
            ("ranges", Box::new(|r| r[1].winding_reversed = true)),
            (
                "ranges",
                Box::new(|r| {
                    r.pop();
                }),
            ),
        ];
        for (field, mutate) in mutations {
            let mut rs = ranges();
            mutate(&mut rs);
            let e = build(&a, &r, &rs, &res, &limits).unwrap_err();
            assert_eq!(
                (e.code.as_str(), e.field.as_deref()),
                ("feature_map_binding_invalid", Some(field))
            );
        }
        let wrong_total = ExportIdentity {
            triangles: 11,
            ..export()
        };
        let e = build_feature_map(&r, &binding(), &a, &ranges(), &wrong_total, &res, &limits)
            .unwrap_err();
        assert_eq!(e.field.as_deref(), Some("export.triangles"));
        let bad_hash = ExportIdentity {
            sha256: "not-a-digest".into(),
            ..export()
        };
        let e =
            build_feature_map(&r, &binding(), &a, &ranges(), &bad_hash, &res, &limits).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("export.sha256"));
    }

    #[test]
    fn stale_binding_asset_or_membership_is_a_changed_artifact() {
        let a = asset();
        let d = decls(&a, false);
        let r = record(&a, d.clone());
        let res = resolved(&a, &d);
        let limits = FeatureMapLimits::default();
        let other = ModelBinding {
            revision: "r0003".into(),
            ..binding()
        };
        let e = build_feature_map(&r, &other, &a, &ranges(), &export(), &res, &limits).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("model_artifact_changed", 5)
        );
        let mut moved = a.clone();
        moved.objects[2].transform[1][3] = 1.0;
        let e = build(&moved, &r, &ranges(), &res, &limits).unwrap_err();
        assert_eq!(e.exit_code, 5);
        // A membership resolved on a larger asset names a face this export does not have.
        let mut bigger = a.clone();
        bigger.meshes[1].triangles.push([0, 2, 3]);
        bigger.meshes[1].face_materials.push(None);
        let mut stale = res.clone();
        stale[0].status = Resolution::Resolved {
            set: set(&bigger, &[(2, 1, 2)]),
            source: CarrySource::DeclaredSelections {
                selections: d[0].selections.clone(),
            },
        };
        let e = build(&a, &r, &ranges(), &stale, &limits).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("model_artifact_changed", 5)
        );
    }

    #[test]
    fn resolved_features_must_match_declarations_exactly() {
        let a = asset();
        let d = decls(&a, false);
        let r = record(&a, d.clone());
        let limits = FeatureMapLimits::default();
        let mut swapped = resolved(&a, &d);
        swapped.swap(0, 1);
        let mut unprotected = resolved(&a, &d);
        unprotected[0].protect = false;
        let mut short = resolved(&a, &d);
        short.pop();
        for res in [swapped, unprotected, short] {
            let e = build(&a, &r, &ranges(), &res, &limits).unwrap_err();
            assert_eq!(
                (e.code.as_str(), e.field.as_deref()),
                ("feature_map_binding_invalid", Some("resolved"))
            );
        }
    }

    #[test]
    fn membership_bytes_features_time_and_cancellation_are_bounded() {
        let a = asset();
        let d = decls(&a, false);
        let r = record(&a, d.clone());
        let res = resolved(&a, &d);
        let field = |limits: FeatureMapLimits| {
            let e = build(&a, &r, &ranges(), &res, &limits).unwrap_err();
            (e.code, e.field)
        };
        let over = |name: &str| {
            (
                "feature_map_budget_exceeded".to_string(),
                Some(name.to_string()),
            )
        };
        // 5 + 4 = 9 mapped faces in aggregate; each feature alone fits 8.
        assert_eq!(
            field(FeatureMapLimits {
                max_mapped_faces: 8,
                ..Default::default()
            }),
            over("max_mapped_faces")
        );
        build(
            &a,
            &r,
            &ranges(),
            &res,
            &FeatureMapLimits {
                max_mapped_faces: 9,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            field(FeatureMapLimits {
                max_bytes: 64,
                ..Default::default()
            }),
            over("max_bytes")
        );
        assert_eq!(
            field(FeatureMapLimits {
                max_features: 2,
                ..Default::default()
            }),
            over("max_features")
        );
        assert_eq!(
            field(FeatureMapLimits {
                max_bytes: 0,
                ..Default::default()
            }),
            (
                "feature_map_binding_invalid".to_string(),
                Some("max_bytes".to_string())
            )
        );
        let cancel = FeatureMapLimits {
            cancellation: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        };
        let e = build(&a, &r, &ranges(), &res, &cancel).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("feature_map_cancelled", 130)
        );
        // The retained estimate grows with what is kept, and fits exactly at its own size.
        let map = build(&a, &r, &ranges(), &res, &FeatureMapLimits::default()).unwrap();
        build(
            &a,
            &r,
            &ranges(),
            &res,
            &FeatureMapLimits {
                max_bytes: map.retained_bytes,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            field(FeatureMapLimits {
                max_bytes: map.retained_bytes - 1,
                ..Default::default()
            }),
            over("max_bytes")
        );
    }

    /// Build, serialize to bytes, parse back strictly, verify against the revision only.
    fn roundtrip(a: &ModelAsset, protect_third: bool) -> (RevisionRecord, FeatureMap) {
        let d = decls(a, protect_third);
        let r = record(a, d.clone());
        let map = build(
            a,
            &r,
            &ranges(),
            &resolved(a, &d),
            &FeatureMapLimits::default(),
        )
        .unwrap();
        let bytes = serde_json::to_vec(&map).unwrap();
        let parsed: FeatureMap = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed, map);
        (r, parsed)
    }
    fn verify(map: &FeatureMap, r: &RevisionRecord) -> ModelResult<MapAudit> {
        verify_feature_map(map, r, &binding(), &export(), &FeatureMapLimits::default())
    }

    #[test]
    fn parsed_map_verifies_digests_and_lineage_without_geometry() {
        let a = asset();
        let (r, map) = roundtrip(&a, false);
        assert_eq!(
            verify(&map, &r).unwrap(),
            MapAudit {
                direct: 2,
                unresolved: 1,
                faces_rehashed: 9,
                carried_bound: 1,
                selection_bound: 1,
                union_relation_unverified: 0,
            }
        );
        // A protected unresolved feature verifies as data and is reported by the summary.
        let (r, map) = roundtrip(&a, true);
        assert_eq!(verify(&map, &r).unwrap().unresolved, 1);
        assert_eq!(map.protected_unresolved, vec!["f0003".to_string()]);
    }

    #[test]
    fn changed_runs_digests_lineage_or_summary_are_refused() {
        let a = asset();
        let (r, map) = roundtrip(&a, false);
        let mutations: Vec<(&str, Box<dyn Fn(&mut FeatureMap)>)> = vec![
            (
                "run moved, count kept",
                Box::new(|m| {
                    if let ExportMapping::Direct { runs, .. } = &mut m.features[0].mapping {
                        runs[0] = [0, 2];
                    }
                }),
            ),
            (
                "touching runs",
                Box::new(|m| {
                    if let ExportMapping::Direct { runs, faces, .. } = &mut m.features[0].mapping {
                        *runs = vec![[1, 3], [3, 5], [7, 8]];
                        *faces = 5;
                    }
                }),
            ),
            (
                "model digest swapped",
                Box::new(|m| {
                    if let ExportMapping::Direct {
                        model_face_set_sha256,
                        ..
                    } = &mut m.features[0].mapping
                    {
                        *model_face_set_sha256 = "0".repeat(64);
                    }
                }),
            ),
            (
                "carried lineage altered",
                Box::new(|m| {
                    if let Some(StateLineage::Carried {
                        changed_members, ..
                    }) = &mut m.features[1].lineage.state
                    {
                        *changed_members = 0;
                    }
                }),
            ),
            (
                "carried source dropped",
                Box::new(|m| m.features[1].lineage.source = None),
            ),
            (
                "unresolved reason rewritten",
                Box::new(|m| {
                    if let ExportMapping::Unresolved { reason, .. } = &mut m.features[2].mapping {
                        *reason = "fine".into();
                    }
                }),
            ),
            (
                "unresolved given identity",
                Box::new(|m| {
                    m.features[2].mapping = ExportMapping::Direct {
                        faces: 1,
                        runs: vec![[0, 1]],
                        export_face_set_sha256: export_hash(&[0]),
                        model_face_set_sha256: set(&asset(), &[(0, 0, 0)]).membership_sha256(),
                    };
                }),
            ),
            (
                "protection flipped",
                Box::new(|m| m.features[0].protect = false),
            ),
            ("summary claims complete", Box::new(|m| m.complete = true)),
            ("export length", Box::new(|m| m.export.byte_length += 1)),
            (
                "range object id",
                Box::new(|m| m.ranges[1].object_id = "x".into()),
            ),
            (
                "scope text",
                Box::new(|m| {
                    m.does_not_establish.pop();
                }),
            ),
        ];
        for (why, mutate) in mutations {
            let mut changed = map.clone();
            mutate(&mut changed);
            let e = verify(&changed, &r).unwrap_err();
            assert_eq!(
                (e.code.as_str(), e.exit_code),
                ("feature_map_mismatch", 5),
                "{why}: {}",
                e.message
            );
        }
        // The only selection's digest must be the direct membership's digest.
        let mut stale = r.clone();
        stale.features[0].selections[0].membership_sha256 = "c".repeat(64);
        assert_eq!(
            verify(&map, &stale).unwrap_err().code,
            "feature_map_mismatch"
        );
        // Unknown serialized keys are refused by the strict parser.
        let mut value = serde_json::to_value(&map).unwrap();
        value["features"][0]["mapping"]["extra"] = serde_json::json!(1);
        assert!(serde_json::from_value::<FeatureMap>(value).is_err());
    }

    #[test]
    fn multi_selection_union_is_rehashed_but_its_relation_is_reported_unverified() {
        let a = asset();
        let mut d = decls(&a, false);
        let mut second = d[0].selections[0].clone();
        second.id = "s0002".into();
        d[0].selections.push(second);
        let r = record(&a, d.clone());
        let map = build(
            &a,
            &r,
            &ranges(),
            &resolved(&a, &d),
            &FeatureMapLimits::default(),
        )
        .unwrap();
        let audit = verify(&map, &r).unwrap();
        assert_eq!(
            (audit.selection_bound, audit.union_relation_unverified),
            (0, 1)
        );
        assert_eq!(audit.faces_rehashed, 9);
    }

    #[test]
    fn verification_is_budgeted() {
        let a = asset();
        let (r, map) = roundtrip(&a, false);
        let tight = FeatureMapLimits {
            max_mapped_faces: 8,
            ..Default::default()
        };
        let e = verify_feature_map(&map, &r, &binding(), &export(), &tight).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("max_mapped_faces"));
        let cancel = FeatureMapLimits {
            cancellation: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        };
        let e = verify_feature_map(&map, &r, &binding(), &export(), &cancel).unwrap_err();
        assert_eq!(e.exit_code, 130);
    }

    // ---------------------------------------------------------------- source proof fixtures

    pub(crate) type Store = std::collections::HashMap<String, Vec<u8>>;

    /// A complete hash-bound model document for reader tests: `store` maps document-relative
    /// paths to bytes (source revision r0001, exported revision r0002, selections, blobs);
    /// `model` binds r0002 by its actual record digest; `map` is built for `export`.
    pub(crate) struct DocumentFixture {
        pub(crate) store: Store,
        pub(crate) revision: RevisionRecord,
        pub(crate) model: ModelBinding,
        pub(crate) map: FeatureMap,
    }
    /// `third_constraint`: the (unresolved) f0003 carries a declared constraint, so a
    /// requirement names an unresolved feature.
    pub(crate) fn document_fixture(
        protect_third: bool,
        third_constraint: bool,
        f1_selections: &[&[(usize, usize, usize)]],
        export: &ExportIdentity,
    ) -> DocumentFixture {
        let a = asset();
        let mut store = Store::new();
        let mut source = record(&a, decls(&a, false));
        source.revision = "r0001".into();
        source.features.clear();
        source.feature_states.clear();
        let source_bytes = serde_json::to_vec(&source).unwrap();
        let source_binding = ModelBinding {
            document_id: "doc".into(),
            revision: "r0001".into(),
            revision_sha256: crate::evidence::digest_bytes(&source_bytes),
        };
        store.insert("revisions/r0001/record.json".into(), source_bytes);
        let mut d = decls(&a, protect_third);
        d[0].selections = f1_selections
            .iter()
            .enumerate()
            .map(|(i, faces)| {
                selection(
                    &a,
                    &format!("s000{}", i + 1),
                    &source_binding,
                    faces,
                    &mut store,
                )
            })
            .collect();
        if third_constraint {
            d[2].constraints = vec![opening("keep-third-opening")];
        }
        let mut revision = record(&a, d.clone());
        if let FeatureState::Carried(c) = &mut revision.feature_states[0] {
            c.membership = blob(&a, F2, &mut store);
        }
        let bytes = serde_json::to_vec(&revision).unwrap();
        let model = ModelBinding {
            document_id: "doc".into(),
            revision: "r0002".into(),
            revision_sha256: crate::evidence::digest_bytes(&bytes),
        };
        store.insert("revisions/r0002/record.json".into(), bytes);
        let map = build_feature_map(
            &revision,
            &model,
            &a,
            &ranges(),
            export,
            &resolved_for(&a, &d, &model),
            &FeatureMapLimits::default(),
        )
        .unwrap();
        DocumentFixture {
            store,
            revision,
            model,
            map,
        }
    }

    fn blob(a: &ModelAsset, faces: &[(usize, usize, usize)], store: &mut Store) -> BufferRef {
        let bytes: Vec<u8> = set(a, faces)
            .faces()
            .iter()
            .flat_map(|f| [f.object as u64, f.mesh as u64, f.face as u64])
            .flat_map(u64::to_le_bytes)
            .collect();
        let sha256 = crate::evidence::digest_bytes(&bytes);
        let path = format!("blobs/{sha256}");
        let reference = BufferRef {
            path: path.clone(),
            sha256,
            byte_length: bytes.len() as u64,
            count: bytes.len() as u64 / 24,
            component_type: ComponentType::U64,
            arity: 3,
            kind: BufferKind::SelectionFaces,
        };
        store.insert(path, bytes);
        reference
    }
    fn selection(
        a: &ModelAsset,
        id: &str,
        source: &ModelBinding,
        faces: &[(usize, usize, usize)],
        store: &mut Store,
    ) -> crate::modeller::select_store::SelectionRef {
        let membership = blob(a, faces, store);
        let record = SelectionRecord {
            schema: SELECTION_SCHEMA.into(),
            id: id.into(),
            model: source.clone(),
            query: crate::modeller::select_store::QueryProvenance {
                request: serde_json::json!({"kind": "all"}),
                query_sha256: "e".repeat(64),
                bound_selections: vec![],
            },
            membership,
            membership_sha256: set(a, faces).membership_sha256(),
            metrics: serde_json::json!({}),
            highlight: None,
        };
        let bytes = serde_json::to_vec(&record).unwrap();
        let reference = crate::modeller::select_store::SelectionRef {
            id: id.into(),
            record_sha256: crate::evidence::digest_bytes(&bytes),
            membership_sha256: record.membership_sha256.clone(),
            model: source.clone(),
        };
        store.insert(format!("selections/{id}.json"), bytes);
        reference
    }
    /// A real, hash-bound document: source revision r0001 (same inventory; `edit` alters it),
    /// f0001 declared from `f1_selections` on r0001, f0002 carried with its actual blob.
    fn proof_fixture(
        f1_selections: &[&[(usize, usize, usize)]],
        edit_source: impl Fn(&mut RevisionRecord),
    ) -> (RevisionRecord, FeatureMap, Store) {
        let a = asset();
        let mut store = Store::new();
        let mut source = record(&a, decls(&a, false));
        source.revision = "r0001".into();
        source.features.clear();
        source.feature_states.clear();
        edit_source(&mut source);
        let source_bytes = serde_json::to_vec(&source).unwrap();
        let source_binding = ModelBinding {
            document_id: "doc".into(),
            revision: "r0001".into(),
            revision_sha256: crate::evidence::digest_bytes(&source_bytes),
        };
        store.insert("revisions/r0001/record.json".into(), source_bytes);
        let mut d = decls(&a, false);
        d[0].selections = f1_selections
            .iter()
            .enumerate()
            .map(|(i, faces)| {
                selection(
                    &a,
                    &format!("s000{}", i + 1),
                    &source_binding,
                    faces,
                    &mut store,
                )
            })
            .collect();
        let mut r = record(&a, d.clone());
        if let FeatureState::Carried(c) = &mut r.feature_states[0] {
            c.membership = blob(&a, F2, &mut store);
        }
        let map = build(
            &a,
            &r,
            &ranges(),
            &resolved(&a, &d),
            &FeatureMapLimits::default(),
        )
        .unwrap();
        (r, map, store)
    }
    fn prove(
        map: &FeatureMap,
        r: &RevisionRecord,
        store: &Store,
        limits: &FeatureMapLimits,
    ) -> ModelResult<SourceProof> {
        let mut read = |path: &str, _sha: &str, max: u64| -> ModelResult<Vec<u8>> {
            let bytes = store
                .get(path)
                .ok_or_else(|| ModelError::new("missing", path.to_string(), 4))?;
            if bytes.len() as u64 > max {
                return Err(ModelError::new("reader_cap", "over the supplied cap", 2));
            }
            Ok(bytes.clone())
        };
        prove_feature_map_sources(map, r, &binding(), &export(), &mut read, limits)
    }

    #[test]
    fn direct_memberships_are_proven_against_stored_selection_and_carry_bytes() {
        let (r, map, store) = proof_fixture(&[F1], |_| {});
        let proof = prove(&map, &r, &store, &FeatureMapLimits::default()).unwrap();
        assert_eq!(
            (
                proof.carried_proven,
                proof.selections_proven,
                proof.selection_records_read,
                proof.source_revisions_proven,
                proof.faces_compared
            ),
            (1, 1, 1, 1, 9)
        );
        assert_eq!(proof.audit.selection_bound, 1);
        // An overlapping two-selection union is PROVEN here, though verify alone cannot.
        let (r, map, store) = proof_fixture(
            &[
                &[(0, 0, 1), (0, 0, 2), (1, 0, 0)],
                &[(1, 0, 0), (1, 0, 3), (2, 1, 1)],
            ],
            |_| {},
        );
        assert_eq!(verify(&map, &r).unwrap().union_relation_unverified, 1);
        let proof = prove(&map, &r, &store, &FeatureMapLimits::default()).unwrap();
        assert_eq!(
            (proof.selections_proven, proof.selection_records_read),
            (1, 2)
        );
        assert_eq!(proof.faces_compared, 9);
    }

    /// Sol2's case: internally consistent runs and digests naming the wrong faces.
    #[test]
    fn self_consistent_map_naming_other_faces_is_refused() {
        let (r, mut map, store) = proof_fixture(
            &[
                &[(0, 0, 1), (0, 0, 2), (1, 0, 0)],
                &[(1, 0, 0), (1, 0, 3), (2, 1, 1)],
            ],
            |_| {},
        );
        // Same count, (0,0,1) replaced by (0,0,0): runs and both digests recomputed.
        let wrong = [(0, 0, 0), (0, 0, 2), (1, 0, 0), (1, 0, 3), (2, 1, 1)];
        if let ExportMapping::Direct {
            runs,
            export_face_set_sha256,
            model_face_set_sha256,
            ..
        } = &mut map.features[0].mapping
        {
            *runs = vec![[0, 1], [2, 3], [4, 5], [7, 8], [9, 10]];
            *export_face_set_sha256 = export_hash(&[0, 2, 4, 7, 9]);
            *model_face_set_sha256 = set(&asset(), &wrong).membership_sha256();
        }
        verify(&map, &r).unwrap(); // internally consistent
        let e = prove(&map, &r, &store, &FeatureMapLimits::default()).unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("feature_map_mismatch", 5));
    }

    #[test]
    fn changed_source_inventory_bytes_or_oversized_records_are_refused() {
        // A source revision whose object transform differs cannot carry its selection.
        let (r, map, store) = proof_fixture(&[F1], |source| {
            source.objects[2].transform[2][3] = 1.0;
        });
        let e = prove(&map, &r, &store, &FeatureMapLimits::default()).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("model_artifact_changed", 5)
        );
        // Tampered blob bytes are not the hash-bound artifact.
        let (r, map, mut store) = proof_fixture(&[F1], |_| {});
        let path = store
            .keys()
            .find(|k| k.starts_with("blobs/"))
            .unwrap()
            .clone();
        store.get_mut(&path).unwrap()[0] ^= 1;
        assert_eq!(
            prove(&map, &r, &store, &FeatureMapLimits::default())
                .unwrap_err()
                .code,
            "feature_map_mismatch"
        );
        // Manifest reads are capped by the explicit limit handed to the reader.
        let (r, map, store) = proof_fixture(&[F1], |_| {});
        let small = FeatureMapLimits {
            max_manifest_bytes: 64,
            ..Default::default()
        };
        assert_eq!(
            prove(&map, &r, &store, &small).unwrap_err().code,
            "reader_cap"
        );
    }

    #[test]
    fn limits_are_strict_serde() {
        let limits: FeatureMapLimits = serde_json::from_str(r#"{"max_features":3}"#).unwrap();
        assert_eq!(limits.max_features, 3);
        assert!(serde_json::from_str::<FeatureMapLimits>(r#"{"max_featurez":3}"#).is_err());
        assert!(
            serde_json::from_str::<ExportIdentity>(
                r#"{"format":"x","sha256":"a","byte_length":1}"#
            )
            .is_err()
        );
    }
}
