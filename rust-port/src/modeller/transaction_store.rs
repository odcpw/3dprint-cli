//! Immutable geometry revision preparation and atomic request/head publication.
use super::document::{
    BufferKind, BufferRef, ComponentType, DocumentManifest, MAX_MANIFEST_BYTES, MeshRecord,
    NO_MATERIAL, RecordRef, RevisionRecord, valid_digest, valid_revision,
};
use super::import::validate_asset;
use super::mesh::{ImportLimits, ModelAsset, ModelError, ModelResult};
use super::observation::ModelBinding;
use super::select_store::SelectionRef;
use super::store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const MAX_REQUEST_ID_BYTES: usize = 128;
const MAX_OUTCOMES_HARD: usize = 10_000;
const MAX_REQUEST_BYTES_HARD: u64 = 1_048_576;
const MAX_EFFECT_BYTES_HARD: u64 = 1_048_576;
const MAX_UNDO_TRAVERSAL: usize = 1_024;
const MAX_REVISION_SCAN: u64 = 1_000_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PublicationLimits {
    pub max_request_bytes: u64,
    pub max_effect_bytes: u64,
    pub max_buffer_bytes: u64,
    pub max_outcomes: usize,
    pub max_elapsed_ms: u64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}
impl Default for PublicationLimits {
    fn default() -> Self {
        Self {
            max_request_bytes: MAX_REQUEST_BYTES_HARD,
            max_effect_bytes: MAX_EFFECT_BYTES_HARD,
            max_buffer_bytes: 1024 * 1024 * 1024,
            max_outcomes: MAX_OUTCOMES_HARD,
            max_elapsed_ms: 60_000,
            cancellation: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestKey {
    pub id: String,
    pub sha256: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestAction {
    Edit,
    Propose,
    Accept,
    Undo,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditMode {
    Accept,
    Propose,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestOutcomeRef {
    pub request_sha256: String,
    pub expected_parent: ModelBinding,
    pub action: RequestAction,
    pub resulting_revision: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditTrace {
    pub request_id: String,
    pub request_sha256: String,
    pub canonical_request: Value,
    pub bound_sources: Vec<SelectionRef>,
    pub effects: Value,
    #[serde(default)]
    pub restored_from: Option<ModelBinding>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PublicationDurability {
    Synced,
    VisibleOnReplay,
    Uncertain { error: String },
}
#[derive(Debug, Clone, Serialize)]
pub struct Publication {
    pub resulting: ModelBinding,
    pub current_head: ModelBinding,
    pub action: RequestAction,
    pub effects: Value,
    pub replayed: bool,
    pub durability: PublicationDurability,
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new("model_transaction_invalid", message, 2);
    error.field = Some(field.into());
    error
}
fn changed(message: impl Into<String>) -> ModelError {
    ModelError::new("model_artifact_changed", message, 5)
}
fn conflict(message: impl Into<String>) -> ModelError {
    ModelError::new("model_parent_conflict", message, 5)
}
fn budget(field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new("model_transaction_budget_exceeded", message, 2);
    error.field = Some(field.into());
    error
}
fn io_error(path: &Path, error: io::Error) -> ModelError {
    ModelError::new(
        "model_transaction_io",
        format!("{}: {error}", path.display()),
        4,
    )
}
fn digest(bytes: &[u8]) -> String {
    crate::evidence::hex_lower(&Sha256::digest(bytes))
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_REQUEST_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn check(start: Instant, limits: &PublicationLimits) -> ModelResult<()> {
    if limits
        .cancellation
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
    {
        return Err(ModelError::new(
            "model_transaction_cancelled",
            "Transaction cancelled.",
            130,
        ));
    }
    if start.elapsed() >= Duration::from_millis(limits.max_elapsed_ms) {
        return Err(budget(
            "max_elapsed_ms",
            "Transaction elapsed budget exhausted.",
        ));
    }
    Ok(())
}
fn read_records_bounded(
    document: &Path,
    revision: Option<&str>,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<(DocumentManifest, RevisionRecord)> {
    check(start, limits)?;
    let remaining = Duration::from_millis(limits.max_elapsed_ms)
        .checked_sub(start.elapsed())
        .ok_or_else(|| {
            budget(
                "max_elapsed_ms",
                "Transaction deadline exhausted before source verification.",
            )
        })?;
    let milliseconds = u64::try_from(remaining.as_millis())
        .map_err(|_| budget("max_elapsed_ms", "Remaining source deadline overflows."))?;
    if milliseconds == 0 {
        return Err(budget(
            "max_elapsed_ms",
            "Transaction deadline exhausted before source verification.",
        ));
    }
    let source_limits = super::intent::IntentLimits {
        max_elapsed_ms: milliseconds,
        cancellation: limits.cancellation.clone(),
        ..Default::default()
    };
    let records = store::read_records_with_intent_limits(
        document,
        revision,
        &store::unbounded_limits(),
        &source_limits,
    )?;
    check(start, limits)?;
    Ok(records)
}

/// Admit the temporary decoded CSR beside bounded publication metadata. The
/// caller's geometry/candidate admission remains the transaction layer's job.
fn read_attached_lineage(
    document: &Path,
    expected_parent: &ModelBinding,
    parent: &RevisionRecord,
    candidate: &RevisionRecord,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<()> {
    let Some(lineage) = &candidate.lineage else {
        return Ok(());
    };
    check(start, limits)?;
    let remaining = Duration::from_millis(limits.max_elapsed_ms)
        .checked_sub(start.elapsed())
        .ok_or_else(|| budget("max_elapsed_ms", "Lineage verification deadline exhausted."))?;
    let remaining_ms = u64::try_from(remaining.as_millis())
        .map_err(|_| budget("max_elapsed_ms", "Remaining lineage deadline overflows."))?;
    if remaining_ms == 0 {
        return Err(budget(
            "max_elapsed_ms",
            "Lineage verification deadline exhausted.",
        ));
    }
    // Parent, candidate, manifest and serialization scratch each have the
    // fixed 16 MiB metadata cap. Reserve them before admitting decoded arrays.
    let metadata_reserve = MAX_MANIFEST_BYTES
        .checked_mul(4)
        .ok_or_else(|| budget("max_buffer_bytes", "Metadata reserve overflows."))?;
    let remaining_bytes = limits
        .max_buffer_bytes
        .checked_sub(metadata_reserve)
        .ok_or_else(|| {
            budget(
                "max_buffer_bytes",
                "Lineage decode cannot fit beside publication metadata.",
            )
        })?;
    let default_limits = super::lineage_store::LineageStoreLimits::default();
    let read_limits = super::lineage_store::LineageStoreLimits {
        max_bytes: default_limits.max_bytes.min(remaining_bytes),
        max_elapsed_ms: remaining_ms,
        cancellation: limits.cancellation.clone(),
        ..default_limits
    };
    let decoded = super::lineage_store::read_lineage(
        document,
        lineage,
        expected_parent,
        parent,
        &read_limits,
    )?;
    drop(decoded);
    check(start, limits)
}

fn validate_limits(limits: &PublicationLimits) -> ModelResult<()> {
    if limits.max_request_bytes == 0
        || limits.max_request_bytes > MAX_REQUEST_BYTES_HARD
        || limits.max_effect_bytes == 0
        || limits.max_effect_bytes > MAX_EFFECT_BYTES_HARD
        || limits.max_buffer_bytes == 0
        || limits.max_outcomes == 0
        || limits.max_outcomes > MAX_OUTCOMES_HARD
        || limits.max_elapsed_ms == 0
    {
        return Err(invalid(
            "limits",
            "Transaction limits must be positive and within format caps.",
        ));
    }
    Ok(())
}
impl RequestKey {
    pub fn validate(&self) -> ModelResult<()> {
        if !valid_id(&self.id) || !valid_digest(&self.sha256) {
            return Err(invalid("request_id", "Request ID or digest is malformed."));
        }
        Ok(())
    }
}

struct CappedWriter {
    bytes: Vec<u8>,
    max: usize,
    exceeded: bool,
    allocation_failed: bool,
}
impl Write for CappedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.max.saturating_sub(self.bytes.len()) {
            self.exceeded = true;
            return Err(io::Error::other("bounded JSON byte limit"));
        }
        if self.bytes.try_reserve(bytes.len()).is_err() {
            self.allocation_failed = true;
            return Err(io::Error::other("bounded JSON allocation"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn bounded_json<T: Serialize>(value: &T, limit: u64, field: &str) -> ModelResult<Vec<u8>> {
    let max = usize::try_from(limit.min(MAX_MANIFEST_BYTES)).unwrap_or(usize::MAX);
    let mut writer = CappedWriter {
        bytes: Vec::new(),
        max,
        exceeded: false,
        allocation_failed: false,
    };
    let result = serde_json::to_writer(&mut writer, value);
    if writer.exceeded || writer.allocation_failed {
        return Err(budget(
            field,
            "Encoded transaction metadata exceeds its byte budget.",
        ));
    }
    result.map_err(|e| invalid(field, format!("Cannot encode transaction metadata: {e}")))?;
    Ok(writer.bytes)
}
pub fn digest_request<T: Serialize>(
    request: &T,
    limits: &PublicationLimits,
) -> ModelResult<String> {
    validate_limits(limits)?;
    let raw = bounded_json(request, limits.max_request_bytes, "max_request_bytes")?;
    let canonical: Value = serde_json::from_slice(&raw)
        .map_err(|e| invalid("request", format!("Invalid request JSON: {e}")))?;
    Ok(digest(&bounded_json(
        &canonical,
        limits.max_request_bytes,
        "max_request_bytes",
    )?))
}

pub(crate) fn validate_outcomes(manifest: &DocumentManifest) -> ModelResult<()> {
    if manifest.request_outcomes.len() > MAX_OUTCOMES_HARD {
        return Err(invalid(
            "request_outcomes",
            "Too many persisted request outcomes.",
        ));
    }
    for (id, outcome) in &manifest.request_outcomes {
        if !valid_id(id)
            || !valid_digest(&outcome.request_sha256)
            || outcome.expected_parent.document_id != manifest.document_id
            || !valid_revision(&outcome.expected_parent.revision)
            || !valid_digest(&outcome.expected_parent.revision_sha256)
            || manifest
                .revisions
                .get(&outcome.expected_parent.revision)
                .is_none_or(|r| r.sha256 != outcome.expected_parent.revision_sha256)
            || !manifest.revisions.contains_key(&outcome.resulting_revision)
        {
            return Err(changed(format!("Invalid persisted request outcome {id}.")));
        }
    }
    Ok(())
}
pub(crate) fn validate_trace(record: &RevisionRecord) -> ModelResult<()> {
    let Some(trace) = &record.edit else {
        return Ok(());
    };
    let key = RequestKey {
        id: trace.request_id.clone(),
        sha256: trace.request_sha256.clone(),
    };
    key.validate()?;
    if record.parent.is_none() || trace.bound_sources.len() > 4096 {
        return Err(invalid(
            "edit",
            "Edit trace lacks a parent or exceeds bound source count.",
        ));
    }
    let bytes = bounded_json(
        &trace.canonical_request,
        MAX_REQUEST_BYTES_HARD,
        "edit.request",
    )?;
    if digest(&bytes) != trace.request_sha256
        || trace
            .canonical_request
            .get("request_id")
            .and_then(Value::as_str)
            != Some(trace.request_id.as_str())
    {
        return Err(changed(
            "Edit trace request bytes or ID disagree with their digest.",
        ));
    }
    bounded_json(&trace.effects, MAX_EFFECT_BYTES_HARD, "edit.effects")?;
    if let Some(restored) = &trace.restored_from {
        if restored.document_id != record.document_id
            || !valid_revision(&restored.revision)
            || !valid_digest(&restored.revision_sha256)
        {
            return Err(invalid(
                "edit.restored_from",
                "Undo target binding is malformed.",
            ));
        }
    }
    for source in &trace.bound_sources {
        if source.model.document_id != record.document_id
            || !valid_digest(&source.model.revision_sha256)
            || !valid_digest(&source.record_sha256)
            || !valid_digest(&source.membership_sha256)
        {
            return Err(invalid(
                "edit.bound_sources",
                "Bound selection reference is malformed.",
            ));
        }
    }
    Ok(())
}
fn binding(manifest: &DocumentManifest, revision: &str) -> ModelResult<ModelBinding> {
    let reference = manifest
        .revisions
        .get(revision)
        .ok_or_else(|| changed(format!("Revision {revision} disappeared from model.json.")))?;
    Ok(ModelBinding {
        document_id: manifest.document_id.clone(),
        revision: revision.into(),
        revision_sha256: reference.sha256.clone(),
    })
}
fn verify_exact(manifest: &DocumentManifest, expected: &ModelBinding) -> ModelResult<()> {
    if &binding(manifest, &expected.revision)? != expected {
        return Err(conflict(
            "Expected parent binding no longer matches its revision.",
        ));
    }
    Ok(())
}
fn outcome_publication(
    document: &Path,
    manifest: &DocumentManifest,
    key: &RequestKey,
    outcome: &RequestOutcomeRef,
    start: Instant,
    limits: &PublicationLimits,
    replayed: bool,
    durability: PublicationDurability,
) -> ModelResult<Publication> {
    check(start, limits)?;
    let (_, record) =
        read_records_bounded(document, Some(&outcome.resulting_revision), start, limits)?;
    let trace = record.edit.as_ref().ok_or_else(|| {
        changed("Persisted request outcome names a revision without an edit trace.")
    })?;
    if record.parent.as_ref() != Some(&outcome.expected_parent)
        || (outcome.action == RequestAction::Undo) != trace.restored_from.is_some()
        || (outcome.action == RequestAction::Accept
            && !manifest.request_outcomes.values().any(|prior| {
                prior.action == RequestAction::Propose
                    && prior.resulting_revision == outcome.resulting_revision
                    && prior.expected_parent == outcome.expected_parent
            }))
        || (outcome.action != RequestAction::Accept
            && (trace.request_id != key.id || trace.request_sha256 != key.sha256))
    {
        return Err(changed(
            "Persisted request outcome disagrees with its immutable revision.",
        ));
    }
    verify_record_blobs(document, &record, start, limits)?;
    check(start, limits)?;
    let effects = record
        .edit
        .as_ref()
        .map_or(Value::Null, |trace| trace.effects.clone());
    Ok(Publication {
        resulting: binding(manifest, &outcome.resulting_revision)?,
        current_head: binding(manifest, &manifest.current_revision)?,
        action: outcome.action,
        effects,
        replayed,
        durability,
    })
}
fn lookup(
    document: &Path,
    manifest: &DocumentManifest,
    key: &RequestKey,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<Option<Publication>> {
    let Some(outcome) = manifest.request_outcomes.get(&key.id) else {
        return Ok(None);
    };
    if outcome.request_sha256 != key.sha256 {
        return Err(conflict(
            "Request ID was already published with different request bytes.",
        ));
    }
    outcome_publication(
        document,
        manifest,
        key,
        outcome,
        start,
        limits,
        true,
        PublicationDurability::VisibleOnReplay,
    )
    .map(Some)
}
/// Check this before expensive geometry work. The commit path checks again under .model.lock.
pub fn replay(
    document: &Path,
    key: &RequestKey,
    limits: &PublicationLimits,
) -> ModelResult<Option<Publication>> {
    validate_limits(limits)?;
    key.validate()?;
    let start = Instant::now();
    check(start, limits)?;
    let (manifest, _) = read_records_bounded(document, None, start, limits)?;
    let found = lookup(document, &manifest, key, start, limits)?;
    check(start, limits)?;
    Ok(found)
}

fn same_f64<const N: usize>(a: &[[f64; N]], b: &[[f64; N]]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(left, right)| {
            left.iter()
                .zip(right)
                .all(|(x, y)| x.to_bits() == y.to_bits())
        })
}
fn same_optional_f64<const N: usize>(a: Option<&[[f64; N]]>, b: Option<&[[f64; N]]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => same_f64(a, b),
        _ => false,
    }
}
fn charged_bytes(count: usize, arity: u64, width: u64) -> ModelResult<u64> {
    (count as u64)
        .checked_mul(arity)
        .and_then(|n| n.checked_mul(width))
        .ok_or_else(|| budget("max_buffer_bytes", "Changed buffer byte count overflow."))
}

fn verify_parent_hash(reference: &BufferRef, count: usize, digest: Sha256) -> ModelResult<()> {
    if reference.count != count as u64
        || crate::evidence::hex_lower(&digest.finalize()) != reference.sha256
    {
        return Err(changed(format!(
            "Supplied parent asset differs from bound buffer {}.",
            reference.path
        )));
    }
    Ok(())
}

fn verify_parent_f64<const N: usize>(
    values: &[[f64; N]],
    reference: &BufferRef,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<()> {
    let mut hash = Sha256::new();
    for (index, row) in values.iter().enumerate() {
        if index % 4096 == 0 {
            check(start, limits)?;
        }
        for value in row {
            hash.update(value.to_le_bytes());
        }
    }
    verify_parent_hash(reference, values.len(), hash)
}

fn verify_parent_u32<const N: usize>(
    values: &[[u32; N]],
    reference: &BufferRef,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<()> {
    let mut hash = Sha256::new();
    for (index, row) in values.iter().enumerate() {
        if index % 4096 == 0 {
            check(start, limits)?;
        }
        for value in row {
            hash.update(value.to_le_bytes());
        }
    }
    verify_parent_hash(reference, values.len(), hash)
}

fn verify_parent_materials(
    values: &[Option<u32>],
    reference: &BufferRef,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<()> {
    let mut hash = Sha256::new();
    for (index, value) in values.iter().enumerate() {
        if index % 4096 == 0 {
            check(start, limits)?;
        }
        hash.update(value.unwrap_or(NO_MATERIAL).to_le_bytes());
    }
    verify_parent_hash(reference, values.len(), hash)
}

fn verify_parent_optional_f64<const N: usize>(
    values: Option<&[[f64; N]]>,
    reference: Option<&BufferRef>,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<()> {
    match (values, reference) {
        (None, None) => Ok(()),
        (Some(values), Some(reference)) => verify_parent_f64(values, reference, start, limits),
        _ => Err(changed(
            "Supplied parent authored attributes differ from bound record.",
        )),
    }
}

fn verify_parent_asset(
    parent_asset: &ModelAsset,
    parent: &RevisionRecord,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<()> {
    if parent_asset.meshes.len() != parent.meshes.len()
        || parent_asset.objects != parent.objects
        || parent_asset.materials != parent.materials
        || parent_asset.textures.len() != parent.textures.len()
        || parent_asset.diagnostics != parent.diagnostics
        || !same_f64(&parent_asset.source_to_mm_z_up, &parent.source_to_mm_z_up)
        || !same_f64(&parent_asset.normalization, &parent.normalization)
    {
        return Err(changed(
            "Supplied parent asset differs from bound record inventory.",
        ));
    }
    for (mesh, record) in parent_asset.meshes.iter().zip(&parent.meshes) {
        if mesh.id != record.id {
            return Err(changed(
                "Supplied parent mesh identity differs from bound record.",
            ));
        }
        verify_parent_f64(&mesh.positions, &record.positions, start, limits)?;
        verify_parent_u32(&mesh.triangles, &record.triangles, start, limits)?;
        verify_parent_materials(&mesh.face_materials, &record.face_materials, start, limits)?;
        verify_parent_optional_f64(
            mesh.corner_normals.as_deref(),
            record.corner_normals.as_ref(),
            start,
            limits,
        )?;
        verify_parent_optional_f64(
            mesh.corner_uv0.as_deref(),
            record.corner_uv0.as_ref(),
            start,
            limits,
        )?;
        verify_parent_optional_f64(
            mesh.corner_colours.as_deref(),
            record.corner_colours.as_ref(),
            start,
            limits,
        )?;
    }
    for (texture, record) in parent_asset.textures.iter().zip(&parent.textures) {
        if texture.name != record.name
            || texture.mime_type != record.mime_type
            || texture.bytes.len() as u64 != record.blob.byte_length
        {
            return Err(changed(
                "Supplied parent texture differs from bound record.",
            ));
        }
        let mut hash = Sha256::new();
        for chunk in texture.bytes.chunks(64 * 1024) {
            check(start, limits)?;
            hash.update(chunk);
        }
        verify_parent_hash(&record.blob, texture.bytes.len(), hash)?;
    }
    Ok(())
}
fn charge(total: &mut u64, bytes: u64, limits: &PublicationLimits) -> ModelResult<()> {
    *total = total
        .checked_add(bytes)
        .ok_or_else(|| budget("max_buffer_bytes", "Changed buffer byte count overflow."))?;
    if *total > limits.max_buffer_bytes {
        return Err(budget(
            "max_buffer_bytes",
            "Changed buffers exceed publication byte budget.",
        ));
    }
    Ok(())
}

fn put_face_materials(
    document: &Path,
    values: &[Option<u32>],
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<BufferRef> {
    check(start, limits)?;
    let mut stopped = None;
    let result = store::put_blob(
        document,
        BufferKind::FaceMaterials,
        ComponentType::U32,
        1,
        values.len() as u64,
        |writer| {
            let mut chunk = Vec::with_capacity(16 * 1024);
            for values in values.chunks(4096) {
                if let Err(error) = check(start, limits) {
                    stopped = Some(error);
                    return Err(io::Error::other("face-material write stopped"));
                }
                chunk.clear();
                for value in values {
                    chunk.extend_from_slice(&value.unwrap_or(NO_MATERIAL).to_le_bytes());
                }
                writer.write_all(&chunk)?;
            }
            Ok(())
        },
    );
    if let Some(error) = stopped {
        Err(error)
    } else {
        result
    }
}
/// Write only changed numeric buffers. The parent asset must be the asset returned
/// with `expected_parent` by load_document_with_status; root keeps it immutable.
pub fn prepare_geometry(
    document: &Path,
    expected_parent: &ModelBinding,
    parent_asset: &ModelAsset,
    candidate: &ModelAsset,
    limits: &PublicationLimits,
) -> ModelResult<RevisionRecord> {
    validate_limits(limits)?;
    let start = Instant::now();
    check(start, limits)?;
    let (manifest, parent) =
        read_records_bounded(document, Some(&expected_parent.revision), start, limits)?;
    verify_exact(&manifest, expected_parent)?;
    verify_parent_asset(parent_asset, &parent, start, limits)?;
    if candidate.objects.len() != parent_asset.objects.len()
        || candidate
            .objects
            .iter()
            .zip(&parent_asset.objects)
            .any(|(new, old)| new.id != old.id || new.name != old.name)
        || candidate.materials != parent_asset.materials
        || candidate.textures != parent_asset.textures
        || candidate.diagnostics != parent_asset.diagnostics
        || !same_f64(
            &candidate.source_to_mm_z_up,
            &parent_asset.source_to_mm_z_up,
        )
        || !same_f64(&candidate.normalization, &parent_asset.normalization)
    {
        return Err(invalid(
            "candidate",
            "Edit may not change source, object identities, materials, textures or import provenance.",
        ));
    }
    // Shared importer validation preflights instance-expanded vertex work before
    // its own world loops; never admit an unlimited caller-supplied candidate.
    validate_asset(candidate, &ImportLimits::default())?;
    let mut output_bytes = 0u64;
    for (index, mesh) in candidate.meshes.iter().enumerate() {
        check(start, limits)?;
        let old = parent_asset.meshes.get(index);
        if old.is_none_or(|m| !same_f64(&m.positions, &mesh.positions)) {
            charge(
                &mut output_bytes,
                charged_bytes(mesh.positions.len(), 3, 8)?,
                limits,
            )?;
        }
        if old.is_none_or(|m| m.triangles != mesh.triangles) {
            charge(
                &mut output_bytes,
                charged_bytes(mesh.triangles.len(), 3, 4)?,
                limits,
            )?;
        }
        if old.is_none_or(|m| m.face_materials != mesh.face_materials) {
            charge(
                &mut output_bytes,
                charged_bytes(mesh.face_materials.len(), 1, 4)?,
                limits,
            )?;
        }
        for (new_count, same, arity) in [
            (
                mesh.corner_normals.as_ref().map(Vec::len),
                old.is_some_and(|m| {
                    same_optional_f64(m.corner_normals.as_deref(), mesh.corner_normals.as_deref())
                }),
                3,
            ),
            (
                mesh.corner_uv0.as_ref().map(Vec::len),
                old.is_some_and(|m| {
                    same_optional_f64(m.corner_uv0.as_deref(), mesh.corner_uv0.as_deref())
                }),
                2,
            ),
            (
                mesh.corner_colours.as_ref().map(Vec::len),
                old.is_some_and(|m| {
                    same_optional_f64(m.corner_colours.as_deref(), mesh.corner_colours.as_deref())
                }),
                4,
            ),
        ] {
            if !same {
                if let Some(count) = new_count {
                    charge(&mut output_bytes, charged_bytes(count, arity, 8)?, limits)?;
                }
            }
        }
    }
    check(start, limits)?;
    let mut meshes = Vec::new();
    meshes
        .try_reserve_exact(candidate.meshes.len())
        .map_err(|_| budget("max_buffer_bytes", "Cannot reserve derived mesh records."))?;
    for (index, mesh) in candidate.meshes.iter().enumerate() {
        check(start, limits)?;
        let prior = parent_asset.meshes.get(index).zip(parent.meshes.get(index));
        let positions = if let Some((_, record)) =
            prior.filter(|(old, _)| same_f64(&old.positions, &mesh.positions))
        {
            record.positions.clone()
        } else {
            store::put_f64_checked(document, BufferKind::Positions, &mesh.positions, || {
                check(start, limits)
            })?
        };
        let triangles =
            if let Some((_, record)) = prior.filter(|(old, _)| old.triangles == mesh.triangles) {
                record.triangles.clone()
            } else {
                store::put_u32_checked(document, BufferKind::Triangles, &mesh.triangles, || {
                    check(start, limits)
                })?
            };
        let face_materials = if let Some((_, record)) =
            prior.filter(|(old, _)| old.face_materials == mesh.face_materials)
        {
            record.face_materials.clone()
        } else {
            put_face_materials(document, &mesh.face_materials, start, limits)?
        };
        let corner_normals = match &mesh.corner_normals {
            None => None,
            Some(values) => match prior.filter(|(old, _)| {
                same_optional_f64(old.corner_normals.as_deref(), Some(values.as_slice()))
            }) {
                Some((_, record)) => record.corner_normals.clone(),
                None => Some(store::put_f64_checked(
                    document,
                    BufferKind::CornerNormals,
                    values,
                    || check(start, limits),
                )?),
            },
        };
        let corner_uv0 = match &mesh.corner_uv0 {
            None => None,
            Some(values) => match prior.filter(|(old, _)| {
                same_optional_f64(old.corner_uv0.as_deref(), Some(values.as_slice()))
            }) {
                Some((_, record)) => record.corner_uv0.clone(),
                None => Some(store::put_f64_checked(
                    document,
                    BufferKind::CornerUv0,
                    values,
                    || check(start, limits),
                )?),
            },
        };
        let corner_colours = match &mesh.corner_colours {
            None => None,
            Some(values) => match prior.filter(|(old, _)| {
                same_optional_f64(old.corner_colours.as_deref(), Some(values.as_slice()))
            }) {
                Some((_, record)) => record.corner_colours.clone(),
                None => Some(store::put_f64_checked(
                    document,
                    BufferKind::CornerColours,
                    values,
                    || check(start, limits),
                )?),
            },
        };
        meshes.push(MeshRecord {
            id: mesh.id.clone(),
            positions,
            triangles,
            corner_normals,
            corner_uv0,
            corner_colours,
            face_materials,
        });
    }
    check(start, limits)?;
    let mut record = parent.clone();
    record.parent = Some(expected_parent.clone());
    record.meshes = meshes;
    record.objects = candidate.objects.clone();
    record.counts = store::counts(&record)?;
    record.feature_states = Vec::new(); // root attaches Opus2's verified child state
    record.lineage = None; // new geometry needs its own checked relation to this parent
    record.edit = None; // root attaches the exact trace before publish_edit
    Ok(record)
}

fn verify_record_blobs(
    document: &Path,
    record: &RevisionRecord,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<()> {
    let mut seen = BTreeSet::new();
    for reference in store::buffer_refs(record) {
        check(start, limits)?;
        if seen.insert(reference.sha256.as_str()) {
            store::verify_blob_checked(document, reference, || check(start, limits))?;
        }
    }
    Ok(())
}
fn reserve_revision(
    document: &Path,
    manifest: &DocumentManifest,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<(String, PathBuf)> {
    let revisions = document.join("revisions");
    let meta = fs::symlink_metadata(&revisions).map_err(|e| io_error(&revisions, e))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(changed("Revision directory is not a real directory."));
    }
    for number in 1..=MAX_REVISION_SCAN {
        if number % 4096 == 0 {
            check(start, limits)?;
        }
        let id = format!("r{number:04}");
        if manifest.revisions.contains_key(&id) {
            continue;
        }
        let path = revisions.join(&id);
        match fs::symlink_metadata(&path) {
            Ok(_) => continue, // retain every orphan; never reuse a path
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((id, path)),
            Err(e) => return Err(io_error(&path, e)),
        }
    }
    Err(budget(
        "max_revision_scan",
        "No unused revision handle in bounded scan.",
    ))
}
fn commit_manifest(
    document: &Path,
    manifest: &DocumentManifest,
    start: Instant,
    limits: &PublicationLimits,
    before_head: impl FnOnce() -> ModelResult<()>,
) -> ModelResult<PublicationDurability> {
    check(start, limits)?;
    let bytes = store::manifest_bytes(manifest)?;
    let pending = document.join(format!(".model-{}.pending", uuid::Uuid::new_v4()));
    store::write_new_file(&pending, &bytes)?;
    before_head()?;
    check(start, limits)?; // last refusal before the accepted-reference rename
    let head = document.join("model.json");
    fs::rename(&pending, &head).map_err(|e| io_error(&head, e))?;
    // The new head is already visible: preserve committed identity even when
    // directory sync fails. The caller must report uncertain durability.
    Ok(match store::sync_directory(document) {
        Ok(()) => PublicationDurability::Synced,
        Err(error) => PublicationDurability::Uncertain {
            error: error.to_string(),
        },
    })
}
fn ensure_parent_record(
    manifest: &DocumentManifest,
    record: &RevisionRecord,
    expected_parent: &ModelBinding,
) -> ModelResult<()> {
    verify_exact(manifest, expected_parent)?;
    if record.revision != expected_parent.revision
        || record.document_id != expected_parent.document_id
    {
        return Err(changed(
            "Expected parent record does not match its binding.",
        ));
    }
    Ok(())
}
fn validate_prepared(
    parent: &RevisionRecord,
    candidate: &RevisionRecord,
    expected_parent: &ModelBinding,
    limits: &PublicationLimits,
) -> ModelResult<()> {
    if candidate
        .lineage
        .as_ref()
        .is_some_and(|lineage| &lineage.parent != expected_parent)
    {
        return Err(invalid(
            "lineage.parent",
            "New geometry lineage must name this edit's exact parent revision.",
        ));
    }
    if candidate.parent.as_ref() != Some(expected_parent)
        || candidate.document_id != parent.document_id
        || candidate.source.format != parent.source.format
        || candidate.source.original_path != parent.source.original_path
        || candidate.source.blob != parent.source.blob
        || candidate.textures.len() != parent.textures.len()
        || candidate.materials != parent.materials
        || !same_f64(&candidate.source_to_mm_z_up, &parent.source_to_mm_z_up)
        || !same_f64(&candidate.normalization, &parent.normalization)
    {
        return Err(invalid(
            "candidate",
            "Derived record changed source or immutable appearance/provenance.",
        ));
    }
    let same_features = bounded_json(&candidate.features, MAX_MANIFEST_BYTES, "features")?
        == bounded_json(&parent.features, MAX_MANIFEST_BYTES, "features")?;
    let same_textures = bounded_json(&candidate.textures, MAX_MANIFEST_BYTES, "textures")?
        == bounded_json(&parent.textures, MAX_MANIFEST_BYTES, "textures")?;
    if !same_features || !same_textures {
        return Err(invalid(
            "candidate",
            "Derived record changed feature declarations or textures.",
        ));
    }
    let trace = candidate.edit.as_ref().ok_or_else(|| {
        invalid(
            "edit",
            "Published geometry revision requires its exact edit trace.",
        )
    })?;
    bounded_json(
        &trace.canonical_request,
        limits.max_request_bytes,
        "max_request_bytes",
    )?;
    bounded_json(&trace.effects, limits.max_effect_bytes, "max_effect_bytes")?;
    if trace.restored_from.is_some() {
        return Err(invalid(
            "edit.restored_from",
            "Only undo may set restored_from.",
        ));
    }
    Ok(())
}
fn publish_edit_inner(
    document: &Path,
    expected_parent: &ModelBinding,
    mut prepared: RevisionRecord,
    mode: EditMode,
    limits: &PublicationLimits,
    before_head: impl FnOnce() -> ModelResult<()>,
) -> ModelResult<Publication> {
    validate_limits(limits)?;
    let start = Instant::now();
    check(start, limits)?;
    let trace = prepared
        .edit
        .as_ref()
        .ok_or_else(|| invalid("edit", "Prepared revision lacks an edit trace."))?;
    let key = RequestKey {
        id: trace.request_id.clone(),
        sha256: trace.request_sha256.clone(),
    };
    key.validate()?;
    // Even a replay must present the same request bytes. A caller cannot set
    // an old key on a different prepared trace to bypass publication checks.
    validate_trace(&prepared)?;
    bounded_json(
        &trace.canonical_request,
        limits.max_request_bytes,
        "max_request_bytes",
    )?;
    let _lock = store::acquire_model_lock(document)?;
    let (mut manifest, parent) = read_records_bounded(document, None, start, limits)?;
    if let Some(previous) = lookup(document, &manifest, &key, start, limits)? {
        return Ok(previous);
    }
    ensure_parent_record(&manifest, &parent, expected_parent)?;
    if binding(&manifest, &manifest.current_revision)? != *expected_parent {
        return Err(conflict("Document head differs from expected_parent."));
    }
    if manifest.request_outcomes.len() >= limits.max_outcomes {
        return Err(budget(
            "max_outcomes",
            "Request outcome map is full; history cannot be discarded.",
        ));
    }
    super::intent_store::ensure_intent_carried(&parent, &prepared)?;
    validate_prepared(&parent, &prepared, expected_parent, limits)?;
    let (revision, revision_dir) = reserve_revision(document, &manifest, start, limits)?;
    prepared.revision = revision.clone();
    store::validate_record(&prepared, &store::unbounded_limits())?;
    verify_record_blobs(document, &parent, start, limits)?;
    read_attached_lineage(document, expected_parent, &parent, &prepared, start, limits)?;
    super::feature::validate_edit_feature_states(document, expected_parent, &parent, &prepared)?;
    verify_record_blobs(document, &prepared, start, limits)?;
    check(start, limits)?;
    let record_bytes = store::manifest_bytes(&prepared)?;
    let reference = RecordRef {
        path: format!("revisions/{revision}/record.json"),
        sha256: digest(&record_bytes),
        byte_length: record_bytes.len() as u64,
    };
    manifest.revisions.insert(revision.clone(), reference);
    let action = match mode {
        EditMode::Accept => RequestAction::Edit,
        EditMode::Propose => RequestAction::Propose,
    };
    manifest.request_outcomes.insert(
        key.id,
        RequestOutcomeRef {
            request_sha256: key.sha256,
            expected_parent: expected_parent.clone(),
            action,
            resulting_revision: revision.clone(),
        },
    );
    if mode == EditMode::Accept {
        manifest.current_revision = revision.clone();
    }
    validate_outcomes(&manifest)?;
    store::manifest_bytes(&manifest)?; // capacity refusal before creating any revision directory
    let resulting = binding(&manifest, &revision)?;
    let current_head = binding(&manifest, &manifest.current_revision)?;
    let effects = prepared
        .edit
        .as_ref()
        .ok_or_else(|| {
            invalid(
                "edit",
                "Prepared edit trace disappeared before publication.",
            )
        })?
        .effects
        .clone();
    fs::create_dir(&revision_dir).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            conflict("Revision handle was claimed concurrently.")
        } else {
            io_error(&revision_dir, e)
        }
    })?;
    store::write_new_file(&revision_dir.join("record.json"), &record_bytes)?;
    store::sync_directory(&document.join("blobs"))?;
    store::sync_directory(&revision_dir)?;
    store::sync_directory(&document.join("revisions"))?;
    let durability = commit_manifest(document, &manifest, start, limits, before_head)?;
    Ok(Publication {
        resulting,
        current_head,
        action,
        effects,
        replayed: false,
        durability,
    })
}
/// Publish a verified derived record; root has attached feature states and trace.
pub fn publish_edit(
    document: &Path,
    expected_parent: &ModelBinding,
    prepared: RevisionRecord,
    mode: EditMode,
    limits: &PublicationLimits,
) -> ModelResult<Publication> {
    publish_edit_inner(document, expected_parent, prepared, mode, limits, || Ok(()))
}

pub fn accept_proposal(
    document: &Path,
    expected_parent: &ModelBinding,
    proposal: &ModelBinding,
    key: &RequestKey,
    limits: &PublicationLimits,
) -> ModelResult<Publication> {
    validate_limits(limits)?;
    let start = Instant::now();
    check(start, limits)?;
    key.validate()?;
    let _lock = store::acquire_model_lock(document)?;
    let (mut manifest, _) = read_records_bounded(document, None, start, limits)?;
    if let Some(previous) = lookup(document, &manifest, key, start, limits)? {
        return Ok(previous);
    }
    if binding(&manifest, &manifest.current_revision)? != *expected_parent {
        return Err(conflict("Document head differs from expected_parent."));
    }
    verify_exact(&manifest, proposal)?;
    if manifest.request_outcomes.len() >= limits.max_outcomes {
        return Err(budget(
            "max_outcomes",
            "Request outcome map is full; history cannot be discarded.",
        ));
    }
    let (_, candidate) = read_records_bounded(document, Some(&proposal.revision), start, limits)?;
    if candidate.parent.as_ref() != Some(expected_parent)
        || candidate
            .edit
            .as_ref()
            .is_none_or(|trace| trace.restored_from.is_some())
        || !manifest.request_outcomes.values().any(|outcome| {
            outcome.action == RequestAction::Propose
                && outcome.resulting_revision == proposal.revision
                && outcome.expected_parent == *expected_parent
        })
    {
        return Err(invalid(
            "candidate",
            "Candidate is not a proposal from this exact accepted parent.",
        ));
    }
    verify_record_blobs(document, &candidate, start, limits)?;
    check(start, limits)?;
    let effects = candidate
        .edit
        .as_ref()
        .ok_or_else(|| invalid("candidate", "Proposal lacks an edit trace."))?
        .effects
        .clone();
    manifest.request_outcomes.insert(
        key.id.clone(),
        RequestOutcomeRef {
            request_sha256: key.sha256.clone(),
            expected_parent: expected_parent.clone(),
            action: RequestAction::Accept,
            resulting_revision: proposal.revision.clone(),
        },
    );
    manifest.current_revision = proposal.revision.clone();
    validate_outcomes(&manifest)?;
    store::manifest_bytes(&manifest)?;
    let current_head = binding(&manifest, &manifest.current_revision)?;
    let durability = commit_manifest(document, &manifest, start, limits, || Ok(()))?;
    Ok(Publication {
        resulting: proposal.clone(),
        current_head,
        action: RequestAction::Accept,
        effects,
        replayed: false,
        durability,
    })
}

fn predecessor(
    document: &Path,
    manifest: &DocumentManifest,
    from: &ModelBinding,
    start: Instant,
    limits: &PublicationLimits,
) -> ModelResult<Option<ModelBinding>> {
    let mut cursor = from.clone();
    let mut seen = BTreeSet::new();
    for _ in 0..MAX_UNDO_TRAVERSAL {
        check(start, limits)?;
        verify_exact(manifest, &cursor)?;
        if !seen.insert(cursor.revision.clone()) {
            return Err(changed("Undo ancestry contains a cycle."));
        }
        let (_, record) = read_records_bounded(document, Some(&cursor.revision), start, limits)?;
        if let Some(restored) = record
            .edit
            .as_ref()
            .and_then(|trace| trace.restored_from.as_ref())
        {
            cursor = restored.clone();
        } else {
            return Ok(record.parent);
        }
    }
    Err(budget(
        "max_undo_traversal",
        "Undo ancestry exceeds bounded traversal.",
    ))
}
#[derive(Serialize)]
struct RestoredInventory<'a> {
    source: &'a super::document::SourceRecord,
    intent_sources: &'a [super::intent::IntentSource],
    counts: &'a super::document::AssetCounts,
    meshes: &'a [MeshRecord],
    objects: &'a [super::mesh::ModelObject],
    materials: &'a [super::mesh::Material],
    textures: &'a [super::document::TextureRecord],
    source_to_mm_z_up: &'a super::mesh::Matrix4,
    normalization: &'a super::mesh::Matrix4,
    diagnostics: &'a [super::mesh::Diagnostic],
    features: &'a [super::feature::FeatureDeclaration],
    feature_states: &'a [super::feature::FeatureState],
    lineage: &'a Option<super::lineage_store::LineageRecord>,
}
fn restored_inventory(record: &RevisionRecord) -> RestoredInventory<'_> {
    RestoredInventory {
        source: &record.source,
        intent_sources: &record.intent_sources,
        counts: &record.counts,
        meshes: &record.meshes,
        objects: &record.objects,
        materials: &record.materials,
        textures: &record.textures,
        source_to_mm_z_up: &record.source_to_mm_z_up,
        normalization: &record.normalization,
        diagnostics: &record.diagnostics,
        features: &record.features,
        feature_states: &record.feature_states,
        lineage: &record.lineage,
    }
}
pub fn undo_one(
    document: &Path,
    expected_parent: &ModelBinding,
    key: &RequestKey,
    canonical_request: Value,
    limits: &PublicationLimits,
) -> ModelResult<Publication> {
    validate_limits(limits)?;
    let start = Instant::now();
    check(start, limits)?;
    key.validate()?;
    if canonical_request.get("request_id").and_then(Value::as_str) != Some(key.id.as_str())
        || digest_request(&canonical_request, limits)? != key.sha256
    {
        return Err(conflict(
            "Undo request ID or canonical digest differs from its request key.",
        ));
    }
    check(start, limits)?;
    let _lock = store::acquire_model_lock(document)?;
    let (mut manifest, current) = read_records_bounded(document, None, start, limits)?;
    if let Some(previous) = lookup(document, &manifest, key, start, limits)? {
        return Ok(previous);
    }
    if binding(&manifest, &manifest.current_revision)? != *expected_parent {
        return Err(conflict("Document head differs from expected_parent."));
    }
    if manifest.request_outcomes.len() >= limits.max_outcomes {
        return Err(budget(
            "max_outcomes",
            "Request outcome map is full; history cannot be discarded.",
        ));
    }
    let target = if let Some(restored) = current
        .edit
        .as_ref()
        .and_then(|trace| trace.restored_from.as_ref())
    {
        predecessor(document, &manifest, restored, start, limits)?
    } else {
        current.parent.clone()
    }
    .ok_or_else(|| {
        invalid(
            "undo",
            "Current accepted revision has no earlier accepted state.",
        )
    })?;
    verify_exact(&manifest, &target)?;
    let (_, prior) = read_records_bounded(document, Some(&target.revision), start, limits)?;
    verify_record_blobs(document, &current, start, limits)?;
    verify_record_blobs(document, &prior, start, limits)?;
    check(start, limits)?;
    let (revision, revision_dir) = reserve_revision(document, &manifest, start, limits)?;
    let mut restored = prior.clone();
    restored.revision = revision.clone();
    restored.parent = Some(expected_parent.clone());
    restored.edit = Some(EditTrace {
        request_id: key.id.clone(),
        request_sha256: key.sha256.clone(),
        canonical_request,
        bound_sources: Vec::new(),
        effects: json!({"kind":"undo","restored_from":target,"source_revision":expected_parent}),
        restored_from: Some(target.clone()),
    });
    if store::manifest_bytes(&restored_inventory(&prior))?
        != store::manifest_bytes(&restored_inventory(&restored))?
    {
        return Err(changed(
            "Undo did not restore the prior immutable inventory exactly.",
        ));
    }
    super::intent_store::ensure_intent_carried(&current, &restored)?;
    store::validate_record(&restored, &store::unbounded_limits())?;
    let effects = restored
        .edit
        .as_ref()
        .ok_or_else(|| invalid("undo", "Undo trace disappeared before publication."))?
        .effects
        .clone();
    bounded_json(&effects, limits.max_effect_bytes, "max_effect_bytes")?;
    let bytes = store::manifest_bytes(&restored)?;
    let reference = RecordRef {
        path: format!("revisions/{revision}/record.json"),
        sha256: digest(&bytes),
        byte_length: bytes.len() as u64,
    };
    manifest.revisions.insert(revision.clone(), reference);
    manifest.current_revision = revision.clone();
    manifest.request_outcomes.insert(
        key.id.clone(),
        RequestOutcomeRef {
            request_sha256: key.sha256.clone(),
            expected_parent: expected_parent.clone(),
            action: RequestAction::Undo,
            resulting_revision: revision.clone(),
        },
    );
    validate_outcomes(&manifest)?;
    store::manifest_bytes(&manifest)?;
    let resulting = binding(&manifest, &revision)?;
    fs::create_dir(&revision_dir).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            conflict("Revision handle was claimed concurrently.")
        } else {
            io_error(&revision_dir, e)
        }
    })?;
    store::write_new_file(&revision_dir.join("record.json"), &bytes)?;
    store::sync_directory(&revision_dir)?;
    store::sync_directory(&document.join("revisions"))?;
    let durability = commit_manifest(document, &manifest, start, limits, || Ok(()))?;
    Ok(Publication {
        resulting: resulting.clone(),
        current_head: resulting,
        action: RequestAction::Undo,
        effects,
        replayed: false,
        durability,
    })
}

#[cfg(test)]
mod tests {
    use super::super::lineage::{CsrLineage, FaceClass, LineageMethod, SourceMesh};
    use super::super::lineage_store::{self, LineageStoreLimits};
    use super::super::mesh::{IDENTITY, Mesh, ModelObject};
    use super::*;
    use std::process::Command;
    use std::sync::{Arc, Barrier};

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-transaction-store-tests"));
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
                eprintln!("Retained transaction test at {}", self.0.display());
            } else {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }
    fn asset() -> ModelAsset {
        ModelAsset {
            meshes: vec![Mesh {
                id: "m".into(),
                positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]],
                triangles: vec![[0, 1, 2], [0, 2, 3]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None; 2],
            }],
            objects: vec![ModelObject {
                id: "o".into(),
                name: "o".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    fn create(document: &Path) -> (ModelAsset, ModelBinding) {
        let asset = asset();
        let status = store::create_document(
            document,
            Path::new("source.stl"),
            b"preserved source",
            "stl",
            &asset,
        )
        .unwrap();
        (asset, ModelBinding::from_status(&status).unwrap())
    }
    fn edit_request(
        id: &str,
        parent: &ModelBinding,
        increment: f64,
        limits: &PublicationLimits,
    ) -> (RequestKey, Value) {
        let request = json!({"schema":"3dp/model-edit/1","request_id":id,
            "expected_parent":parent,"operations":[{"kind":"translate","delta_mm":[increment,0.,0.]}]});
        let key = RequestKey {
            id: id.into(),
            sha256: digest_request(&request, limits).unwrap(),
        };
        (key, request)
    }
    fn prepared(
        document: &Path,
        parent: &ModelBinding,
        parent_asset: &ModelAsset,
        increment: f64,
        id: &str,
        limits: &PublicationLimits,
    ) -> (RevisionRecord, RequestKey) {
        let (key, request) = edit_request(id, parent, increment, limits);
        let mut candidate = parent_asset.clone();
        candidate.meshes[0].positions[0][0] += increment;
        let mut record =
            prepare_geometry(document, parent, parent_asset, &candidate, limits).unwrap();
        record.edit = Some(EditTrace {
            request_id: key.id.clone(),
            request_sha256: key.sha256.clone(),
            canonical_request: request,
            bound_sources: vec![],
            effects: json!({"moved_vertices":1}),
            restored_from: None,
        });
        (record, key)
    }
    fn undo_request(
        id: &str,
        expected: &ModelBinding,
        limits: &PublicationLimits,
    ) -> (RequestKey, Value) {
        let request =
            json!({"schema":"3dp/model-undo/1","request_id":id,"expected_parent":expected});
        let key = RequestKey {
            id: id.into(),
            sha256: digest_request(&request, limits).unwrap(),
        };
        (key, request)
    }

    fn damage_result_positions(document: &Path, revision: &str) {
        let (_, record) =
            store::read_records(document, Some(revision), &store::unbounded_limits()).unwrap();
        let path = document.join(&record.meshes[0].positions.path);
        let mut bytes = fs::read(&path).unwrap();
        assert!(!bytes.is_empty());
        bytes[0] ^= 1;
        fs::write(path, bytes).unwrap();
    }

    fn attach_unresolved_lineage(
        document: &Path,
        parent: &ModelBinding,
        prepared: &mut RevisionRecord,
    ) -> CsrLineage {
        let (_, parent_record) =
            store::read_records(document, Some(&parent.revision), &store::unbounded_limits())
                .unwrap();
        let mesh = &parent_record.meshes[0];
        let source = SourceMesh {
            object: 0,
            mesh: 0,
            revision: parent.clone(),
            positions_sha256: mesh.positions.sha256.clone(),
            triangles_sha256: mesh.triangles.sha256.clone(),
            corner_normals_sha256: mesh.corner_normals.as_ref().map(|r| r.sha256.clone()),
            corner_uv0_sha256: mesh.corner_uv0.as_ref().map(|r| r.sha256.clone()),
            corner_colours_sha256: mesh.corner_colours.as_ref().map(|r| r.sha256.clone()),
            face_materials_sha256: mesh.face_materials.sha256.clone(),
        };
        // The prepared edit moves a vertex. These faces deliberately remain
        // unresolved; a storage regression cannot claim geometric clearance.
        let relation = CsrLineage {
            source_table: vec![source],
            methods: vec![LineageMethod::ExactCut],
            child_object_offsets: vec![0, 2],
            offsets: vec![0, 0, 0],
            entries: vec![],
            classes: vec![FaceClass::Unresolved; 2],
            corner_traces: vec![],
            projection: vec![],
        };
        prepared.lineage = Some(
            lineage_store::write_lineage(
                document,
                parent,
                &parent_record,
                &relation,
                &LineageStoreLimits::default(),
            )
            .unwrap(),
        );
        relation
    }

    #[test]
    fn lineage_shape_and_blobs_refuse_corruption_or_missing_bytes() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let (asset, parent) = create(&document);
        let limits = PublicationLimits::default();
        let (mut prepared, key) = prepared(
            &document,
            &parent,
            &asset,
            0.25,
            "lineage-corruption",
            &limits,
        );
        let written_csr = attach_unresolved_lineage(&document, &parent, &mut prepared);
        let mut malformed = prepared.clone();
        malformed.lineage.as_mut().unwrap().child_faces += 1;
        assert_eq!(
            store::validate_record(&malformed, &store::unbounded_limits())
                .unwrap_err()
                .code,
            "lineage_invalid"
        );
        let mut malformed = prepared.clone();
        malformed.lineage.as_mut().unwrap().classes.kind = BufferKind::Positions;
        assert_eq!(
            store::validate_record(&malformed, &store::unbounded_limits())
                .unwrap_err()
                .code,
            "model_document_invalid"
        );
        let mut malformed = prepared.clone();
        malformed.lineage.as_mut().unwrap().object_offsets.count = u64::MAX;
        assert_eq!(
            store::validate_record(&malformed, &store::unbounded_limits())
                .unwrap_err()
                .code,
            "model_document_invalid"
        );
        let mut malformed = prepared.clone();
        malformed.lineage.as_mut().unwrap().source_table[0].positions_sha256 = "bad".into();
        assert_eq!(
            store::validate_record(&malformed, &store::unbounded_limits())
                .unwrap_err()
                .code,
            "model_document_invalid"
        );
        let mut malformed = prepared.clone();
        malformed.lineage.as_mut().unwrap().parent.document_id = "other-document".into();
        malformed.lineage.as_mut().unwrap().source_table[0]
            .revision
            .document_id = "other-document".into();
        assert_eq!(
            store::validate_record(&malformed, &store::unbounded_limits())
                .unwrap_err()
                .code,
            "model_document_invalid"
        );
        let mut malformed = prepared.clone();
        malformed.lineage.as_mut().unwrap().source_table[0].object = u32::MAX;
        assert_eq!(
            store::validate_record(&malformed, &store::unbounded_limits())
                .unwrap_err()
                .code,
            "model_document_invalid"
        );
        let mut wrong_digest = prepared.clone();
        let digest = &mut wrong_digest.lineage.as_mut().unwrap().source_table[0].positions_sha256;
        let replacement = if digest.starts_with('0') { "1" } else { "0" };
        digest.replace_range(0..1, replacement);
        let error =
            publish_edit(&document, &parent, wrong_digest, EditMode::Accept, &limits).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("model_artifact_changed", 5)
        );
        let mut wrong_mesh = prepared.clone();
        wrong_mesh.lineage.as_mut().unwrap().source_table[0].mesh = 7;
        let error =
            publish_edit(&document, &parent, wrong_mesh, EditMode::Accept, &limits).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("model_artifact_changed", 5)
        );
        let unknown_classes = store::put_blob(
            &document,
            BufferKind::LineageClasses,
            ComponentType::U32,
            2,
            2,
            |writer| {
                for word in [9_u32, 0, 5, 0] {
                    writer.write_all(&word.to_le_bytes())?;
                }
                Ok(())
            },
        )
        .unwrap();
        let mut unknown_code = prepared.clone();
        unknown_code.lineage.as_mut().unwrap().classes = unknown_classes;
        let error =
            publish_edit(&document, &parent, unknown_code, EditMode::Accept, &limits).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("lineage_invalid", 2)
        );
        let tight = PublicationLimits {
            max_buffer_bytes: 4 * MAX_MANIFEST_BYTES - 1,
            ..limits.clone()
        };
        let error = publish_edit(
            &document,
            &parent,
            prepared.clone(),
            EditMode::Accept,
            &tight,
        )
        .unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("model_transaction_budget_exceeded", 2)
        );
        assert_eq!(
            store::status(&document).unwrap()["revision"].as_str(),
            Some(parent.revision.as_str())
        );
        let published =
            publish_edit(&document, &parent, prepared, EditMode::Accept, &limits).unwrap();
        let (_, stored) = store::read_records(
            &document,
            Some(&published.resulting.revision),
            &store::unbounded_limits(),
        )
        .unwrap();
        let (_, parent_record) = store::read_records(
            &document,
            Some(&parent.revision),
            &store::unbounded_limits(),
        )
        .unwrap();
        let reopened_lineage = lineage_store::read_lineage(
            &document,
            stored.lineage.as_ref().unwrap(),
            &parent,
            &parent_record,
            &LineageStoreLimits::default(),
        )
        .unwrap();
        assert_eq!(reopened_lineage, written_csr);
        let path = document.join(&stored.lineage.as_ref().unwrap().classes.path);
        let original = fs::read(&path).unwrap();
        assert!(!original.is_empty());
        let mut damaged = original.clone();
        damaged[0] ^= 1;
        fs::write(&path, damaged).unwrap();
        assert_eq!(store::status(&document).unwrap_err().exit_code, 5);
        assert_eq!(replay(&document, &key, &limits).unwrap_err().exit_code, 5);
        fs::write(&path, original).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(store::status(&document).unwrap_err().exit_code, 5);
        assert_eq!(replay(&document, &key, &limits).unwrap_err().exit_code, 5);
    }

    #[test]
    fn edit_clears_old_lineage_and_consecutive_undo_restores_target_inventory() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let (asset, original) = create(&document);
        let limits = PublicationLimits::default();
        let (mut first, _) = prepared(&document, &original, &asset, 0.25, "lineage-first", &limits);
        attach_unresolved_lineage(&document, &original, &mut first);
        let first_pub =
            publish_edit(&document, &original, first, EditMode::Accept, &limits).unwrap();
        let first_binding = first_pub.resulting;
        let (_, first_record) = store::read_records(
            &document,
            Some(&first_binding.revision),
            &store::unbounded_limits(),
        )
        .unwrap();
        let first_lineage = serde_json::to_value(&first_record.lineage).unwrap();
        let metadata_error = store::publish_metadata_revision(
            &document,
            &first_binding,
            |_, parent| {
                let mut next = parent.clone();
                next.features
                    .push(super::super::feature::FeatureDeclaration {
                        revisions: Vec::new(),
                        constraints: vec![],
                        source_bindings: vec![],
                        id: "f0001".into(),
                        name: "metadata-probe".into(),
                        selections: vec![],
                        carry: vec![],
                        protect: false,
                        description: None,
                        kind: None,
                    });
                next.lineage = None;
                Ok(next)
            },
            || Ok(()),
        )
        .unwrap_err();
        assert!(
            metadata_error
                .message
                .contains("Metadata publication cannot change")
        );
        assert_eq!(
            store::status(&document).unwrap()["revision"].as_str(),
            Some(first_binding.revision.as_str())
        );
        let reopened = store::load_document(
            &document,
            Some(&first_binding.revision),
            &store::unbounded_limits(),
        )
        .unwrap();
        let (second, _) = prepared(
            &document,
            &first_binding,
            &reopened,
            0.125,
            "lineage-second",
            &limits,
        );
        assert!(second.lineage.is_none());
        let second_pub =
            publish_edit(&document, &first_binding, second, EditMode::Accept, &limits).unwrap();
        let second_binding = second_pub.resulting;
        let (undo_key, undo_payload) = undo_request("lineage-undo-one", &second_binding, &limits);
        let first_undo =
            undo_one(&document, &second_binding, &undo_key, undo_payload, &limits).unwrap();
        let (_, restored) = store::read_records(
            &document,
            Some(&first_undo.resulting.revision),
            &store::unbounded_limits(),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&restored.lineage).unwrap(),
            first_lineage
        );
        assert_eq!(restored.lineage.as_ref().unwrap().parent, original);
        let (undo_key, undo_request) =
            undo_request("lineage-undo-two", &first_undo.resulting, &limits);
        let second_undo = undo_one(
            &document,
            &first_undo.resulting,
            &undo_key,
            undo_request,
            &limits,
        )
        .unwrap();
        let (_, restored_initial) = store::read_records(
            &document,
            Some(&second_undo.resulting.revision),
            &store::unbounded_limits(),
        )
        .unwrap();
        assert!(restored_initial.lineage.is_none());
    }

    #[test]
    fn replay_returns_original_revision_after_head_moves_and_stale_writer_cannot_publish() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let (asset, parent) = create(&document);
        let limits = PublicationLimits::default();
        let (first, key) = prepared(&document, &parent, &asset, 0.25, "move-a", &limits);
        let (stale, _) = prepared(&document, &parent, &asset, 0.5, "move-b", &limits);
        let published = publish_edit(&document, &parent, first, EditMode::Accept, &limits).unwrap();
        assert_eq!(published.current_head, published.resulting);
        let replayed = replay(&document, &key, &limits).unwrap().unwrap();
        assert!(replayed.replayed);
        assert_eq!(replayed.resulting, published.resulting);
        assert_eq!(replayed.current_head, published.current_head);
        let (mut forged_replay, _) = prepared(&document, &parent, &asset, 0.25, "move-a", &limits);
        forged_replay.edit.as_mut().unwrap().canonical_request["operations"][0]["delta_mm"][0] =
            json!(0.75);
        assert_eq!(
            publish_edit(&document, &parent, forged_replay, EditMode::Accept, &limits)
                .unwrap_err()
                .exit_code,
            5
        );
        let error = publish_edit(&document, &parent, stale, EditMode::Accept, &limits).unwrap_err();
        assert_eq!(error.exit_code, 5);
        let different = RequestKey {
            id: key.id.clone(),
            sha256: "a".repeat(64),
        };
        assert_eq!(
            replay(&document, &different, &limits)
                .unwrap_err()
                .exit_code,
            5
        );
        let status = store::status(&document).unwrap();
        assert_eq!(
            status["revision"].as_str(),
            Some(published.resulting.revision.as_str())
        );
        let reopened = store::load_document(&document, None, &store::unbounded_limits()).unwrap();
        assert_eq!(reopened.meshes[0].positions[0], [0.25, 0., 0.]);
    }

    #[test]
    fn mismatched_parent_asset_cannot_reuse_stored_geometry_or_attributes() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let (asset, parent) = create(&document);
        let limits = PublicationLimits::default();
        let mut false_parent = asset.clone();
        false_parent.meshes[0].positions[0][0] = 0.5;
        assert_eq!(
            prepare_geometry(&document, &parent, &false_parent, &false_parent, &limits)
                .unwrap_err()
                .exit_code,
            5
        );
        let mut false_parent = asset.clone();
        false_parent.meshes[0].face_materials[0] = Some(0);
        assert_eq!(
            prepare_geometry(&document, &parent, &false_parent, &false_parent, &limits)
                .unwrap_err()
                .exit_code,
            5
        );
        assert_eq!(
            store::status(&document).unwrap()["revision"].as_str(),
            Some(parent.revision.as_str())
        );
    }

    #[test]
    fn damaged_result_refuses_public_and_locked_edit_replay() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let (asset, parent) = create(&document);
        let limits = PublicationLimits::default();
        let (prepared, key) = prepared(&document, &parent, &asset, 0.25, "damaged-edit", &limits);
        let retry = prepared.clone();
        let published =
            publish_edit(&document, &parent, prepared, EditMode::Accept, &limits).unwrap();
        damage_result_positions(&document, &published.resulting.revision);
        for error in [
            replay(&document, &key, &limits).unwrap_err(),
            publish_edit(&document, &parent, retry, EditMode::Accept, &limits).unwrap_err(),
        ] {
            assert_eq!(
                (error.code.as_str(), error.exit_code),
                ("model_artifact_changed", 5)
            );
        }
        let (manifest, _) =
            store::read_records(&document, None, &store::unbounded_limits()).unwrap();
        assert_eq!(manifest.current_revision, published.resulting.revision);
    }

    #[test]
    fn damaged_result_refuses_identical_accept_and_undo_retries() {
        let proposal_dir = TestDirectory::new();
        let proposal_doc = proposal_dir.document();
        let (asset, parent) = create(&proposal_doc);
        let limits = PublicationLimits::default();
        let (record, _) = prepared(&proposal_doc, &parent, &asset, 0.25, "propose", &limits);
        let proposal = publish_edit(&proposal_doc, &parent, record, EditMode::Propose, &limits)
            .unwrap()
            .resulting;
        let accept_request = json!({"schema":"3dp/model-accept-request/1",
            "request_id":"accept-damaged","expected_parent":parent,"proposal":proposal});
        let accept_key = RequestKey {
            id: "accept-damaged".into(),
            sha256: digest_request(&accept_request, &limits).unwrap(),
        };
        accept_proposal(&proposal_doc, &parent, &proposal, &accept_key, &limits).unwrap();
        damage_result_positions(&proposal_doc, &proposal.revision);
        let error =
            accept_proposal(&proposal_doc, &parent, &proposal, &accept_key, &limits).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("model_artifact_changed", 5)
        );

        let undo_dir = TestDirectory::new();
        let undo_doc = undo_dir.document();
        let (asset, original) = create(&undo_doc);
        let (record, _) = prepared(&undo_doc, &original, &asset, 0.25, "before-undo", &limits);
        let edited = publish_edit(&undo_doc, &original, record, EditMode::Accept, &limits)
            .unwrap()
            .resulting;
        let (undo_key, undo_request) = undo_request("undo-damaged", &edited, &limits);
        let undone = undo_one(&undo_doc, &edited, &undo_key, undo_request.clone(), &limits)
            .unwrap()
            .resulting;
        damage_result_positions(&undo_doc, &undone.revision);
        let error = undo_one(&undo_doc, &edited, &undo_key, undo_request, &limits).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("model_artifact_changed", 5)
        );
    }

    #[test]
    fn pre_set_cancellation_refuses_entry_and_buffer_writes() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let (asset, parent) = create(&document);
        let normal = PublicationLimits::default();
        let (record, edit_key) = prepared(&document, &parent, &asset, 0.25, "cancel-edit", &normal);
        let (undo_key, undo_request) = undo_request("cancel-undo", &parent, &normal);
        let mut limits = normal.clone();
        let token = Arc::new(AtomicBool::new(true));
        limits.cancellation = Some(token.clone());
        assert_eq!(
            replay(&document, &edit_key, &limits).unwrap_err().exit_code,
            130
        );
        assert_eq!(
            prepare_geometry(&document, &parent, &asset, &asset, &limits)
                .unwrap_err()
                .exit_code,
            130
        );
        assert_eq!(
            publish_edit(&document, &parent, record, EditMode::Accept, &limits)
                .unwrap_err()
                .exit_code,
            130
        );
        assert_eq!(
            accept_proposal(&document, &parent, &parent, &edit_key, &limits)
                .unwrap_err()
                .exit_code,
            130
        );
        assert_eq!(
            undo_one(&document, &parent, &undo_key, undo_request, &limits)
                .unwrap_err()
                .exit_code,
            130
        );
        assert_eq!(
            store::status(&document).unwrap()["revision"].as_str(),
            Some(parent.revision.as_str())
        );

        token.store(false, Ordering::Relaxed);
        let rows = vec![[42.0_f64, 43.0, 44.0]; 8193];
        let mut chunks = 0;
        let error = store::put_f64_checked(&document, BufferKind::Positions, &rows, || {
            chunks += 1;
            if chunks == 3 {
                token.store(true, Ordering::Relaxed);
            }
            check(Instant::now(), &limits)
        })
        .unwrap_err();
        assert_eq!(chunks, 3);
        assert_eq!(error.exit_code, 130);
        token.store(false, Ordering::Relaxed);
        let rows = vec![[1_u32, 2, 3]; 8193];
        let mut chunks = 0;
        let error = store::put_u32_checked(&document, BufferKind::Triangles, &rows, || {
            chunks += 1;
            if chunks == 3 {
                token.store(true, Ordering::Relaxed);
            }
            check(Instant::now(), &limits)
        })
        .unwrap_err();
        assert_eq!(chunks, 3);
        assert_eq!(error.exit_code, 130);
        token.store(false, Ordering::Relaxed);
        let rows = vec![[42.0_f64, 43.0, 44.0]; 8193];
        let reference = store::put_f64(&document, BufferKind::Positions, &rows).unwrap();
        let mut checks = 0;
        let error = store::verify_blob_checked(&document, &reference, || {
            checks += 1;
            if checks == 3 {
                token.store(true, Ordering::Relaxed);
            }
            check(Instant::now(), &limits)
        })
        .unwrap_err();
        assert_eq!(checks, 3);
        assert_eq!(error.exit_code, 130);
        assert_eq!(
            store::status(&document).unwrap()["revision"].as_str(),
            Some(parent.revision.as_str())
        );
    }

    #[test]
    fn proposed_candidate_accepts_once_and_consecutive_undo_walks_backward() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let (original, a) = create(&document);
        let limits = PublicationLimits::default();
        let (first, first_key) = prepared(&document, &a, &original, 0.25, "move-one", &limits);
        let b = publish_edit(&document, &a, first, EditMode::Accept, &limits)
            .unwrap()
            .resulting;
        let b_asset = store::load_document(&document, None, &store::unbounded_limits()).unwrap();
        let (second, _) = prepared(&document, &b, &b_asset, 0.25, "move-two", &limits);
        let c = publish_edit(&document, &b, second, EditMode::Accept, &limits)
            .unwrap()
            .resulting;
        let (key1, request1) = undo_request("undo-one", &c, &limits);
        let u1 = undo_one(&document, &c, &key1, request1, &limits)
            .unwrap()
            .resulting;
        assert_eq!(
            store::load_document(&document, None, &store::unbounded_limits()).unwrap(),
            b_asset
        );
        let (key2, request2) = undo_request("undo-two", &u1, &limits);
        let u2 = undo_one(&document, &u1, &key2, request2, &limits)
            .unwrap()
            .resulting;
        assert_eq!(
            store::load_document(&document, None, &store::unbounded_limits()).unwrap(),
            original
        );
        let (key3, request3) = undo_request("undo-three", &u2, &limits);
        assert_eq!(
            undo_one(&document, &u2, &key3, request3, &limits)
                .unwrap_err()
                .exit_code,
            2
        );
        let old_replay = replay(&document, &first_key, &limits).unwrap().unwrap();
        assert_eq!(old_replay.resulting, b);
        assert_eq!(old_replay.current_head, u2);
        let (proposal, _) = prepared(&document, &u2, &original, 0.5, "proposal", &limits);
        let proposed = publish_edit(&document, &u2, proposal, EditMode::Propose, &limits).unwrap();
        assert_eq!(proposed.current_head, u2);
        let accept_request = json!({"schema":"3dp/model-accept/1","request_id":"accept-proposal",
            "expected_parent":u2,"candidate":proposed.resulting});
        let accept_key = RequestKey {
            id: "accept-proposal".into(),
            sha256: digest_request(&accept_request, &limits).unwrap(),
        };
        let accepted =
            accept_proposal(&document, &u2, &proposed.resulting, &accept_key, &limits).unwrap();
        assert_eq!(accepted.current_head, proposed.resulting);
        assert_eq!(
            replay(&document, &accept_key, &limits)
                .unwrap()
                .unwrap()
                .resulting,
            proposed.resulting
        );
    }

    #[test]
    fn racing_writers_publish_only_one_accepted_head() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let (asset, parent) = create(&document);
        let limits = PublicationLimits::default();
        let (first, _) = prepared(&document, &parent, &asset, 0.1, "racer-one", &limits);
        let (second, _) = prepared(&document, &parent, &asset, 0.2, "racer-two", &limits);
        let barrier = Arc::new(Barrier::new(3));
        let mut workers = Vec::new();
        for record in [first, second] {
            let document = document.clone();
            let parent = parent.clone();
            let limits = limits.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                publish_edit(&document, &parent, record, EditMode::Accept, &limits)
            }));
        }
        barrier.wait();
        let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "{results:?}"
        );
        assert_eq!(
            results
                .iter()
                .filter_map(|r| r.as_ref().err())
                .next()
                .unwrap()
                .exit_code,
            5
        );
        let winner = results.iter().find_map(|r| r.as_ref().ok()).unwrap();
        assert_eq!(
            store::status(&document).unwrap()["revision"],
            winner.resulting.revision
        );
    }

    #[test]
    fn worker_exits_before_head() {
        let Some(path) = std::env::var_os("FM03_CHILD_DOCUMENT") else {
            return;
        };
        let document = PathBuf::from(path);
        let (asset, status) =
            store::load_document_with_status(&document, None, &store::unbounded_limits()).unwrap();
        let parent = ModelBinding::from_status(&status).unwrap();
        let limits = PublicationLimits::default();
        let (record, _) = prepared(&document, &parent, &asset, 0.4, "killed-worker", &limits);
        let _ = publish_edit_inner(
            &document,
            &parent,
            record,
            EditMode::Accept,
            &limits,
            || std::process::exit(77),
        );
        panic!("child failpoint did not exit");
    }
    #[test]
    fn killed_worker_retains_orphan_without_advancing_head() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let (_, parent) = create(&document);
        let output = Command::new(std::env::current_exe().unwrap())
            .arg("worker_exits_before_head")
            .arg("--nocapture")
            .env("FM03_CHILD_DOCUMENT", &document)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(77),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let status = store::status(&document).unwrap();
        assert_eq!(status["revision"].as_str(), Some(parent.revision.as_str()));
        let (manifest, _) =
            store::read_records(&document, None, &store::unbounded_limits()).unwrap();
        assert!(manifest.request_outcomes.is_empty());
        assert!(fs::read_dir(document.join("revisions")).unwrap().count() > 1);
    }
}
