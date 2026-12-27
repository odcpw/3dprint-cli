//! Immutable, revision-bound selection membership and verified bounded transport.
use super::camera::Camera;
use super::document::{
    BufferKind, BufferRef, ComponentType, MAX_MANIFEST_BYTES, RevisionRecord, invalid_document,
    valid_digest,
};
use super::mesh::{ModelAsset, ModelError, ModelResult};
use super::observation::ModelBinding;
use super::select::{FaceSet, SelectionReport};
use super::spatial::FaceRef;
use super::store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub const SELECTION_SCHEMA: &str = "3dp/model-selection/1";
const FACE_SET_DOMAIN: &[u8] = b"3dp/face-set/1\0";
const TUPLE_BYTES: u64 = 24;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SelectionStoreLimits {
    pub max_faces: u64,
    pub max_bytes: u64,
    pub max_manifest_bytes: u64,
    pub max_highlight_bytes: u64,
    pub max_highlight_pixels: u64,
    pub max_publication_bytes: u64,
    pub max_page_faces: usize,
    pub max_handles_scan: u64,
    pub max_elapsed_ms: u64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}
impl Default for SelectionStoreLimits {
    fn default() -> Self {
        Self {
            max_faces: 5_000_000,
            max_bytes: 120_000_000,
            max_manifest_bytes: 1_048_576,
            max_highlight_bytes: 64 * 1024 * 1024,
            max_highlight_pixels: 4_194_304,
            max_publication_bytes: 192 * 1024 * 1024,
            max_page_faces: 4096,
            max_handles_scan: 1_000_000,
            max_elapsed_ms: 30_000,
            cancellation: None,
        }
    }
}

/// The original query/request is bounded metadata, not a list of selected faces.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryProvenance {
    pub request: Value,
    pub query_sha256: String,
    #[serde(default)]
    pub bound_selections: Vec<SelectionRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionRecord {
    pub schema: String,
    pub id: String,
    pub model: ModelBinding,
    pub query: QueryProvenance,
    pub membership: BufferRef,
    pub membership_sha256: String,
    /// Compact selector report; the full membership lives only in the blob.
    pub metrics: Value,
    #[serde(default)]
    pub highlight: Option<StoredHighlight>,
}

/// The CPU highlight producer supplies these bytes and already bound metadata.
/// Storage verifies the binding and encoded digest before publication.
#[derive(Debug, Clone)]
pub struct PendingHighlight {
    pub png: Vec<u8>,
    pub metadata: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredHighlight {
    pub image: BufferRef,
    pub metadata: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionRef {
    pub id: String,
    pub record_sha256: String,
    pub membership_sha256: String,
    pub model: ModelBinding,
}

#[derive(Debug, Clone, Serialize)]
pub struct SelectionPage {
    pub selection: SelectionRef,
    pub total: u64,
    pub offset: u64,
    pub next_offset: Option<u64>,
    pub faces: Vec<FaceRef>,
}

fn bad(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("selection_store_invalid", message, 2);
    e.field = Some(field.into());
    e
}
fn corrupt(message: impl Into<String>) -> ModelError {
    invalid_document(message)
}
fn budget(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("selection_store_budget_exceeded", message, 2);
    e.field = Some(field.into());
    e
}
fn changed(message: impl Into<String>) -> ModelError {
    ModelError::new("model_artifact_changed", message, 5)
}
fn io_error(path: &Path, e: io::Error) -> ModelError {
    ModelError::new("selection_store_io", format!("{}: {e}", path.display()), 4)
}
fn publication_durability(id: &str, path: &Path, source: &ModelError) -> ModelError {
    let mut error = ModelError::new(
        "selection_publication_durability",
        format!(
            "Selection {id} at {} is visible, but its directory sync failed; durability is uncertain: {source}",
            path.display()
        ),
        4,
    );
    error.field = Some("selection".into());
    error.hint = format!(
        "Inspect {id} at {} before retrying; do not assume publication failed.",
        path.display()
    );
    error
}
fn check_time(start: Instant, limits: &SelectionStoreLimits) -> ModelResult<()> {
    if limits
        .cancellation
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
    {
        return Err(ModelError::new(
            "selection_cancelled",
            "Selection storage cancelled.",
            130,
        ));
    }
    if start.elapsed() > Duration::from_millis(limits.max_elapsed_ms) {
        return Err(budget(
            "max_elapsed_ms",
            "Selection storage time budget exhausted.",
        ));
    }
    Ok(())
}
fn publish_selection_manifest(
    temporary: &Path,
    final_path: &Path,
    start: Instant,
    limits: &SelectionStoreLimits,
) -> ModelResult<()> {
    // Final gate after serialization, temporary-file write and sync, immediately
    // before the no-replace publication makes this selection discoverable.
    check_time(start, limits)?;
    crate::evidence::publish_no_replace(temporary, final_path).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            changed("Selection handle was claimed concurrently.")
        } else {
            io_error(final_path, e)
        }
    })
}
pub(crate) fn valid_handle(id: &str) -> bool {
    let Some(digits) = id.strip_prefix('s') else {
        return false;
    };
    (4..=20).contains(&digits.len())
        && digits.bytes().all(|c| c.is_ascii_digit())
        && (digits.len() == 4 || !digits.starts_with('0'))
        && digits.parse::<u64>().is_ok_and(|n| n != 0)
}
fn handle(number: u64) -> String {
    format!("s{number:04}")
}
fn selection_path(id: &str) -> ModelResult<String> {
    if !valid_handle(id) {
        return Err(bad("selection", "Invalid selection handle."));
    }
    Ok(format!("selections/{id}.json"))
}
fn exact_binding(document: &Path, model: &ModelBinding) -> ModelResult<RevisionRecord> {
    let (manifest, record) =
        store::read_records(document, Some(&model.revision), &store::unbounded_limits())?;
    if manifest.document_id != model.document_id
        || manifest.revisions[&model.revision].sha256 != model.revision_sha256
    {
        return Err(changed(
            "Selection's exact source revision binding changed.",
        ));
    }
    Ok(record)
}
fn validate_face(record: &RevisionRecord, face: FaceRef) -> ModelResult<()> {
    let object = record
        .objects
        .get(face.object)
        .ok_or_else(|| corrupt("Selection object index exceeds bound revision."))?;
    if object.mesh != face.mesh
        || record
            .meshes
            .get(face.mesh)
            .is_none_or(|mesh| u64::try_from(face.face).map_or(true, |n| n >= mesh.triangles.count))
    {
        return Err(corrupt(
            "Selection mesh/face disagrees with bound revision.",
        ));
    }
    Ok(())
}
fn tuple_bytes(face: FaceRef) -> ModelResult<[u8; 24]> {
    let mut out = [0u8; 24];
    for (i, index) in [face.object, face.mesh, face.face].into_iter().enumerate() {
        let n = u64::try_from(index).map_err(|_| bad("faces", "Face index does not fit u64."))?;
        out[i * 8..i * 8 + 8].copy_from_slice(&n.to_le_bytes());
    }
    Ok(out)
}
fn decode_tuple(bytes: &[u8; 24]) -> ModelResult<FaceRef> {
    let read = |offset| u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("8 bytes"));
    Ok(FaceRef {
        object: usize::try_from(read(0))
            .map_err(|_| corrupt("Selection object exceeds platform index range."))?,
        mesh: usize::try_from(read(8))
            .map_err(|_| corrupt("Selection mesh exceeds platform index range."))?,
        face: usize::try_from(read(16))
            .map_err(|_| corrupt("Selection face exceeds platform index range."))?,
    })
}
fn validate_record(
    record: &SelectionRecord,
    id: &str,
    limits: &SelectionStoreLimits,
) -> ModelResult<()> {
    if record.schema != SELECTION_SCHEMA
        || record.id != id
        || !valid_handle(id)
        || !valid_digest(&record.model.revision_sha256)
        || !valid_digest(&record.membership_sha256)
        || !valid_digest(&record.query.query_sha256)
    {
        return Err(corrupt("Selection schema, identity or digest is invalid."));
    }
    record
        .membership
        .validate(BufferKind::SelectionFaces, ComponentType::U64, 3)?;
    let bytes = record
        .membership
        .count
        .checked_mul(TUPLE_BYTES)
        .ok_or_else(|| corrupt("Selection byte count overflow."))?;
    if bytes != record.membership.byte_length {
        return Err(corrupt("Selection tuple length mismatch."));
    }
    if record.membership.count > limits.max_faces {
        return Err(budget("max_faces", "Stored selection exceeds max_faces."));
    }
    if bytes > limits.max_bytes {
        return Err(budget("max_bytes", "Stored selection exceeds max_bytes."));
    }
    if record
        .metrics
        .get("membership_sha256")
        .and_then(Value::as_str)
        != Some(record.membership_sha256.as_str())
        || record.metrics.get("faces").and_then(Value::as_u64) != Some(record.membership.count)
        || record.metrics.get("query_sha256").and_then(Value::as_str)
            != Some(record.query.query_sha256.as_str())
    {
        return Err(corrupt(
            "Selection metrics disagree with exact query/membership.",
        ));
    }
    if let Some(highlight) = &record.highlight {
        validate_highlight(
            &record.model,
            &record.membership_sha256,
            record.membership.count,
            highlight,
            limits,
        )?;
    }
    Ok(())
}

fn validate_highlight(
    model: &ModelBinding,
    membership_sha256: &str,
    count: u64,
    highlight: &StoredHighlight,
    limits: &SelectionStoreLimits,
) -> ModelResult<()> {
    highlight
        .image
        .validate(BufferKind::SelectionHighlight, ComponentType::U8, 1)?;
    if highlight.image.byte_length < 8 || highlight.image.byte_length > limits.max_highlight_bytes {
        return Err(budget(
            "max_highlight_bytes",
            "Stored highlight exceeds image budget.",
        ));
    }
    let metadata = &highlight.metadata;
    let bound_model: ModelBinding =
        serde_json::from_value(metadata.get("model").cloned().unwrap_or(Value::Null))
            .map_err(|_| corrupt("Highlight lacks an exact model binding."))?;
    if &bound_model != model
        || metadata.get("membership_sha256").and_then(Value::as_str) != Some(membership_sha256)
        || metadata.get("selection_faces").and_then(Value::as_u64) != Some(count)
        || metadata.get("png_sha256").and_then(Value::as_str)
            != Some(highlight.image.sha256.as_str())
        || metadata.get("pickable").and_then(Value::as_bool) != Some(false)
        || metadata.get("kind").and_then(Value::as_str) != Some("selection_highlight_review_image")
    {
        return Err(corrupt(
            "Highlight model, membership, image or review scope is inconsistent.",
        ));
    }
    for field in ["original_image_sha256", "view_implementation_sha256"] {
        if !metadata
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(valid_digest)
        {
            return Err(corrupt(format!(
                "Highlight {field} must be a SHA-256 digest."
            )));
        }
    }
    let camera: Camera =
        serde_json::from_value(metadata.get("camera").cloned().unwrap_or(Value::Null))
            .map_err(|_| corrupt("Highlight camera is not a complete saved camera."))?;
    camera
        .frame()
        .map_err(|e| corrupt(format!("Highlight camera is invalid: {e}")))?;
    let pixels = u64::from(camera.width)
        .checked_mul(u64::from(camera.height))
        .ok_or_else(|| {
            budget(
                "max_highlight_pixels",
                "Highlight camera pixel count overflows.",
            )
        })?;
    if pixels > limits.max_highlight_pixels {
        return Err(budget(
            "max_highlight_pixels",
            "Highlight camera exceeds pixel budget.",
        ));
    }
    if !matches!(
        metadata.get("mode").and_then(Value::as_str),
        Some("neutral" | "source_colour")
    ) {
        return Err(corrupt(
            "Highlight visibility mode must be neutral or source_colour.",
        ));
    }
    if !metadata
        .get("observation_manifest_sha256")
        .and_then(Value::as_str)
        .is_some_and(valid_digest)
    {
        return Err(corrupt(
            "Highlight lacks a valid source observation manifest digest.",
        ));
    }
    let source_view = metadata
        .get("source_view")
        .and_then(Value::as_str)
        .ok_or_else(|| corrupt("Highlight lacks its source view ID."))?;
    if source_view.is_empty()
        || source_view.len() > 64
        || !source_view
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(corrupt("Highlight source view ID is invalid."));
    }
    let source_observation = metadata
        .get("source_observation")
        .and_then(Value::as_str)
        .ok_or_else(|| corrupt("Highlight lacks its source observation path."))?;
    if source_observation.is_empty()
        || source_observation.len() > 4096
        || source_observation.chars().any(char::is_control)
    {
        return Err(corrupt("Highlight source observation path is invalid."));
    }
    Ok(())
}
struct CappedJson {
    bytes: Vec<u8>,
    max: usize,
    exceeded: bool,
    allocation_failed: bool,
}
impl Write for CappedJson {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        if self
            .bytes
            .len()
            .checked_add(chunk.len())
            .is_none_or(|n| n > self.max)
        {
            self.exceeded = true;
            return Err(io::Error::other("selection manifest byte budget exceeded"));
        }
        let needed = self.bytes.len() + chunk.len();
        if needed > self.bytes.capacity() {
            let target = needed
                .max(self.bytes.capacity().saturating_mul(2).max(4096))
                .min(self.max);
            if self
                .bytes
                .try_reserve_exact(target - self.bytes.len())
                .is_err()
            {
                self.allocation_failed = true;
                return Err(io::Error::other("selection manifest allocation failed"));
            }
        }
        self.bytes.extend_from_slice(chunk);
        Ok(chunk.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn capped_json_bytes(value: &impl Serialize, max_bytes: u64) -> ModelResult<Vec<u8>> {
    let max = usize::try_from(max_bytes.min(MAX_MANIFEST_BYTES)).unwrap_or(usize::MAX);
    let mut writer = CappedJson {
        bytes: Vec::new(),
        max,
        exceeded: false,
        allocation_failed: false,
    };
    let encoded = serde_json::to_writer(&mut writer, value);
    if writer.exceeded {
        return Err(budget(
            "max_manifest_bytes",
            "Selection metadata exceeds its byte budget.",
        ));
    }
    if writer.allocation_failed {
        return Err(budget(
            "max_manifest_bytes",
            "Cannot allocate selection metadata within budget.",
        ));
    }
    encoded.map_err(|e| bad("selection", format!("Cannot encode selection: {e}")))?;
    Ok(writer.bytes)
}
fn record_bytes(record: &SelectionRecord, limits: &SelectionStoreLimits) -> ModelResult<Vec<u8>> {
    capped_json_bytes(record, limits.max_manifest_bytes)
}
fn check_publication_size(
    record: &SelectionRecord,
    manifest_bytes: u64,
    limits: &SelectionStoreLimits,
) -> ModelResult<()> {
    let image_bytes = record.highlight.as_ref().map_or(0, |h| h.image.byte_length);
    let total = record
        .membership
        .byte_length
        .checked_add(image_bytes)
        .and_then(|n| n.checked_add(manifest_bytes))
        .ok_or_else(|| {
            budget(
                "max_publication_bytes",
                "Selection publication byte count overflows.",
            )
        })?;
    if total > limits.max_publication_bytes {
        return Err(budget(
            "max_publication_bytes",
            "Selection membership, highlight and metadata exceed total publication budget.",
        ));
    }
    Ok(())
}
fn read_exact_metadata(
    reader: &mut impl Read,
    full_path: &Path,
    length: usize,
) -> ModelResult<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| budget("max_manifest_bytes", "Cannot reserve selection metadata."))?;
    bytes.resize(length, 0);
    reader.read_exact(&mut bytes).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            changed(format!("{} shrank during read.", full_path.display()))
        } else {
            io_error(full_path, e)
        }
    })?;
    let mut extra = [0u8];
    if reader
        .read(&mut extra)
        .map_err(|e| io_error(full_path, e))?
        != 0
    {
        return Err(changed(format!(
            "{} grew during read.",
            full_path.display()
        )));
    }
    Ok(bytes)
}
fn read_selection_manifest_bytes(
    document: &Path,
    path: &str,
    limits: &SelectionStoreLimits,
) -> ModelResult<Vec<u8>> {
    let mut file = store::open_document_file(document, path)?;
    let full_path = document.join(path);
    let size = file.metadata().map_err(|e| io_error(&full_path, e))?.len();
    let cap = limits.max_manifest_bytes.min(MAX_MANIFEST_BYTES);
    if size == 0 || size > cap {
        return Err(budget(
            "max_manifest_bytes",
            "Selection metadata size is invalid or over budget.",
        ));
    }
    let length = usize::try_from(size).map_err(|_| {
        budget(
            "max_manifest_bytes",
            "Selection metadata exceeds platform index range.",
        )
    })?;
    read_exact_metadata(&mut file, &full_path, length)
}
fn read_record(
    document: &Path,
    reference: &SelectionRef,
    limits: &SelectionStoreLimits,
) -> ModelResult<SelectionRecord> {
    if !valid_digest(&reference.record_sha256) || !valid_digest(&reference.membership_sha256) {
        return Err(bad("selection", "Invalid selection digest."));
    }
    let path = selection_path(&reference.id)?;
    let bytes = read_selection_manifest_bytes(document, &path, limits)?;
    if crate::evidence::hex_lower(&Sha256::digest(&bytes)) != reference.record_sha256 {
        return Err(changed(format!("{path} changed during or before read.")));
    }
    let record: SelectionRecord = serde_json::from_slice(&bytes)
        .map_err(|e| corrupt(format!("Malformed selection metadata: {e}")))?;
    validate_record(&record, &reference.id, limits)?;
    check_publication_size(&record, bytes.len() as u64, limits)?;
    if record.model != reference.model || record.membership_sha256 != reference.membership_sha256 {
        return Err(changed("Selection reference and stored binding disagree."));
    }
    if let Some(highlight) = &record.highlight {
        store::verify_blob(document, &highlight.image)?;
    }
    Ok(record)
}

/// Read a published handle before it has been embedded into a feature revision.
pub fn resolve_handle(
    document: &Path,
    id: &str,
    limits: &SelectionStoreLimits,
) -> ModelResult<(SelectionRef, SelectionRecord)> {
    let path = selection_path(id)?;
    let bytes = read_selection_manifest_bytes(document, &path, limits)?;
    let record: SelectionRecord = serde_json::from_slice(&bytes)
        .map_err(|e| corrupt(format!("Malformed selection metadata: {e}")))?;
    validate_record(&record, id, limits)?;
    check_publication_size(&record, bytes.len() as u64, limits)?;
    if let Some(highlight) = &record.highlight {
        store::verify_blob(document, &highlight.image)?;
    }
    let reference = SelectionRef {
        id: id.into(),
        record_sha256: crate::evidence::hex_lower(&Sha256::digest(&bytes)),
        membership_sha256: record.membership_sha256.clone(),
        model: record.model.clone(),
    };
    Ok((reference, record))
}

fn read_membership_tuple(reader: &mut impl Read, path: &Path) -> ModelResult<[u8; 24]> {
    let mut bytes = [0u8; 24];
    reader.read_exact(&mut bytes).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            changed(format!("{} shrank during read.", path.display()))
        } else {
            io_error(path, e)
        }
    })?;
    Ok(bytes)
}

/// One pass: collect only the desired window while checking every tuple and both hashes.
fn stream_membership(
    document: &Path,
    record: &SelectionRecord,
    source: &RevisionRecord,
    limits: &SelectionStoreLimits,
    window: (u64, u64),
    start: Instant,
) -> ModelResult<Vec<FaceRef>> {
    let file = store::open_document_file(document, &record.membership.path)?;
    let path = document.join(&record.membership.path);
    if file.metadata().map_err(|e| io_error(&path, e))?.len() != record.membership.byte_length {
        return Err(changed("Selection blob length changed."));
    }
    let mut file = BufReader::with_capacity(64 * 1024, file);
    let capacity = usize::try_from(window.1.min(record.membership.count))
        .map_err(|_| budget("max_faces", "Page too large."))?;
    let mut selected = Vec::new();
    selected
        .try_reserve_exact(capacity)
        .map_err(|_| budget("max_bytes", "Cannot reserve selection page."))?;
    let mut raw = Sha256::new();
    let mut domain = Sha256::new();
    domain.update(FACE_SET_DOMAIN);
    domain.update(record.membership.count.to_le_bytes());
    let mut previous = None;
    let mut first_validation_error: Option<ModelError> = None;
    for index in 0..record.membership.count {
        if index % 4096 == 0 {
            check_time(start, limits)?;
        }
        let bytes = read_membership_tuple(&mut file, &path)?;
        raw.update(bytes);
        domain.update(bytes);
        // A changed blob can decode to an invalid face. Finish hashing the same
        // stream before deciding whether this is tampering or malformed data
        // whose hashes were actually published in the manifest.
        if first_validation_error.is_none() {
            let checked = decode_tuple(&bytes).and_then(|face| {
                validate_face(source, face)?;
                if previous.is_some_and(|last| last >= face) {
                    return Err(corrupt("Selection tuples are not strictly increasing."));
                }
                Ok(face)
            });
            match checked {
                Ok(face) => {
                    previous = Some(face);
                    if index >= window.0 && index < window.0.saturating_add(window.1) {
                        selected.push(face);
                    }
                }
                Err(error) => first_validation_error = Some(error),
            }
        }
    }
    let mut extra = [0u8];
    if file.read(&mut extra).map_err(|e| io_error(&path, e))? != 0 {
        return Err(changed("Selection blob grew during read."));
    }
    if crate::evidence::hex_lower(&raw.finalize()) != record.membership.sha256
        || crate::evidence::hex_lower(&domain.finalize()) != record.membership_sha256
    {
        return Err(changed(
            "Selection membership bytes or domain digest changed.",
        ));
    }
    if let Some(error) = first_validation_error {
        return Err(error);
    }
    check_time(start, limits)?;
    Ok(selected)
}

pub fn page_selection(
    document: &Path,
    reference: &SelectionRef,
    offset: u64,
    limit: usize,
    limits: &SelectionStoreLimits,
) -> ModelResult<SelectionPage> {
    if limit == 0 || limit > limits.max_page_faces {
        return Err(bad("limit", "Page limit must be within max_page_faces."));
    }
    let start = Instant::now();
    let record = read_record(document, reference, limits)?;
    let source = exact_binding(document, &record.model)?;
    let faces = stream_membership(
        document,
        &record,
        &source,
        limits,
        (offset, limit as u64),
        start,
    )?;
    let next = offset.saturating_add(faces.len() as u64);
    Ok(SelectionPage {
        selection: reference.clone(),
        total: record.membership.count,
        offset,
        next_offset: (next < record.membership.count).then_some(next),
        faces,
    })
}

/// The caller supplies the exact binding of its already loaded asset. This is
/// rechecked against the saved source revision before FaceSet construction.
pub fn read_selection(
    document: &Path,
    reference: &SelectionRef,
    asset: &ModelAsset,
    asset_binding: &ModelBinding,
    limits: &SelectionStoreLimits,
) -> ModelResult<(SelectionRecord, FaceSet)> {
    if asset_binding != &reference.model {
        return Err(changed(
            "Loaded asset is not bound to selection's exact revision.",
        ));
    }
    let start = Instant::now();
    let record = read_record(document, reference, limits)?;
    let source = exact_binding(document, &record.model)?;
    let faces = stream_membership(
        document,
        &record,
        &source,
        limits,
        (0, record.membership.count),
        start,
    )?;
    let set = FaceSet::from_sorted_unique(asset, faces)?;
    if set.membership_sha256() != record.membership_sha256 {
        return Err(changed("Decoded FaceSet digest differs from stored bytes."));
    }
    Ok((record, set))
}

/// Publish blob first, then its immutable manifest under the shared document lock.
/// A failed/crashed attempt never replaces a previous handle or document head.
pub fn save_selection(
    document: &Path,
    model: &ModelBinding,
    set: &FaceSet,
    query: QueryProvenance,
    report: &SelectionReport,
    highlight: Option<PendingHighlight>,
    limits: &SelectionStoreLimits,
) -> ModelResult<SelectionRef> {
    let start = Instant::now();
    let count =
        u64::try_from(set.len()).map_err(|_| budget("max_faces", "Face count cannot fit u64."))?;
    let bytes = count
        .checked_mul(TUPLE_BYTES)
        .ok_or_else(|| budget("max_bytes", "Selection byte count overflows."))?;
    if count > limits.max_faces || bytes > limits.max_bytes {
        return Err(budget(
            "max_faces",
            "Selection membership exceeds storage budget.",
        ));
    }
    let membership_sha256 = set.membership_sha256();
    if !valid_digest(&query.query_sha256)
        || query.query_sha256 != report.query_sha256
        || report.faces != count
        || report.membership_sha256 != membership_sha256
    {
        return Err(bad(
            "report",
            "Selector report, query and membership disagree.",
        ));
    }
    let report_bytes = capped_json_bytes(report, limits.max_manifest_bytes)?;
    let metrics: Value = serde_json::from_slice(&report_bytes)
        .map_err(|e| bad("report", format!("Cannot decode bounded report: {e}")))?;
    let prepared_highlight = if let Some(pending) = highlight {
        let image_bytes = u64::try_from(pending.png.len())
            .map_err(|_| budget("max_highlight_bytes", "Highlight size does not fit u64."))?;
        if image_bytes == 0 || image_bytes > limits.max_highlight_bytes {
            return Err(budget(
                "max_highlight_bytes",
                "Highlight PNG exceeds image budget.",
            ));
        }
        if !pending.png.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(bad("highlight", "Highlight bytes are not a PNG."));
        }
        let sha256 = crate::evidence::hex_lower(&Sha256::digest(&pending.png));
        let stored = StoredHighlight {
            image: BufferRef {
                path: format!("blobs/{sha256}"),
                sha256,
                byte_length: image_bytes,
                count: image_bytes,
                component_type: ComponentType::U8,
                arity: 1,
                kind: BufferKind::SelectionHighlight,
            },
            metadata: pending.metadata,
        };
        validate_highlight(model, &membership_sha256, count, &stored, limits)?;
        Some((pending.png, stored))
    } else {
        None
    };
    let _lock = store::acquire_model_lock(document)?;
    let source = exact_binding(document, model)?;
    for (index, &face) in set.faces().iter().enumerate() {
        if index % 4096 == 0 {
            check_time(start, limits)?;
        }
        validate_face(&source, face)?;
        if index > 0 && set.faces()[index - 1] >= face {
            return Err(bad("faces", "FaceSet must be strictly sorted and unique."));
        }
    }
    let selection_dir = document.join("selections");
    match fs::symlink_metadata(&selection_dir) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(_) => return Err(corrupt("Selection directory is not a real directory.")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(&selection_dir).map_err(|e| io_error(&selection_dir, e))?;
            store::sync_directory(document)?;
        }
        Err(e) => return Err(io_error(&selection_dir, e)),
    }
    let blobs = document.join("blobs");
    let blob_meta = fs::symlink_metadata(&blobs).map_err(|e| io_error(&blobs, e))?;
    if !blob_meta.is_dir() || blob_meta.file_type().is_symlink() {
        return Err(corrupt("Blob directory is not a real directory."));
    }
    let mut id = None;
    for number in 1..=limits.max_handles_scan {
        if number % 4096 == 0 {
            check_time(start, limits)?;
        }
        let candidate = handle(number);
        let path = selection_dir.join(format!("{candidate}.json"));
        match fs::symlink_metadata(path) {
            Ok(_) => continue, // including orphaned or invalid existing entries
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                id = Some(candidate);
                break;
            }
            Err(e) => return Err(io_error(&selection_dir, e)),
        }
    }
    let id = id.ok_or_else(|| {
        budget(
            "max_handles_scan",
            "No unused selection handle in bounded scan.",
        )
    })?;
    let mut stopped = None;
    let published = store::put_blob(
        document,
        BufferKind::SelectionFaces,
        ComponentType::U64,
        3,
        count,
        |writer| {
            for (index, &face) in set.faces().iter().enumerate() {
                if index % 4096 == 0 {
                    if let Err(e) = check_time(start, limits) {
                        stopped = Some(e);
                        return Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "selection storage stopped",
                        ));
                    }
                }
                let tuple = tuple_bytes(face).map_err(io::Error::other)?;
                writer.write_all(&tuple)?;
            }
            Ok(())
        },
    );
    if let Some(e) = stopped {
        return Err(e);
    }
    let membership = published?;
    let stored_highlight = if let Some((png, stored)) = prepared_highlight {
        check_time(start, limits)?;
        let actual = store::put_blob(
            document,
            BufferKind::SelectionHighlight,
            ComponentType::U8,
            1,
            stored.image.count,
            |writer| writer.write_all(&png),
        )?;
        if actual != stored.image {
            return Err(changed(
                "Published highlight digest differs from prepared PNG.",
            ));
        }
        Some(stored)
    } else {
        None
    };
    store::sync_directory(&blobs)?;
    check_time(start, limits)?;
    let record = SelectionRecord {
        schema: SELECTION_SCHEMA.into(),
        id: id.clone(),
        model: model.clone(),
        query,
        membership,
        membership_sha256,
        metrics,
        highlight: stored_highlight,
    };
    validate_record(&record, &id, limits)?;
    let bytes = record_bytes(&record, limits)?;
    check_publication_size(&record, bytes.len() as u64, limits)?;
    let temporary = selection_dir.join(format!(".{}.pending", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| io_error(&temporary, e))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| io_error(&temporary, e))?;
    let final_path = selection_dir.join(format!("{id}.json"));
    publish_selection_manifest(&temporary, &final_path, start, limits)?;
    store::sync_directory(&selection_dir)
        .map_err(|e| publication_durability(&id, &final_path, &e))?;
    let reference = SelectionRef {
        id,
        record_sha256: crate::evidence::hex_lower(&Sha256::digest(&bytes)),
        membership_sha256: record.membership_sha256,
        model: model.clone(),
    };
    Ok(reference)
}

#[cfg(test)]
mod tests {
    use super::super::camera::Projection;
    use super::super::mesh::{IDENTITY, Mesh, ModelObject};
    use super::super::select::{self, Query, SelectOptions};
    use super::*;
    use image::ImageEncoder;
    use std::io::Cursor;
    use std::path::PathBuf;

    fn valid_camera() -> Camera {
        Camera {
            eye_mm: [0.0, 0.0, 30.0],
            target_mm: [0.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            projection: Projection::Orthographic { width_mm: 4.0 },
            near_mm: 1.0,
            far_mm: 100.0,
            width: 1,
            height: 1,
            clip_planes: vec![],
        }
    }

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-select-store-tests"));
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
                eprintln!("Retained selection test at {}", self.0.display());
            } else {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn two_face_asset() -> ModelAsset {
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

    #[test]
    fn published_selection_pages_and_full_read_bind_exact_revision_and_detect_tampering() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let asset = two_face_asset();
        let status = store::create_document(
            &document,
            Path::new("source.stl"),
            b"preserved source",
            "stl",
            &asset,
        )
        .unwrap();
        let binding = ModelBinding::from_status(&status).unwrap();
        let result = select::select(&asset, &Query::All, &SelectOptions::default()).unwrap();
        assert_eq!(result.set.len(), 2);
        let query = QueryProvenance {
            request: serde_json::json!({"kind":"all"}),
            query_sha256: result.report.query_sha256.clone(),
            bound_selections: vec![],
        };
        let limits = SelectionStoreLimits::default();
        let saved = save_selection(
            &document,
            &binding,
            &result.set,
            query,
            &result.report,
            None,
            &limits,
        )
        .unwrap();
        assert_eq!(
            page_selection(&document, &saved, 0, 1, &limits)
                .unwrap()
                .faces,
            vec![FaceRef {
                object: 0,
                mesh: 0,
                face: 0
            }]
        );
        let second = page_selection(&document, &saved, 1, 1, &limits).unwrap();
        assert_eq!(
            second.faces,
            vec![FaceRef {
                object: 0,
                mesh: 0,
                face: 1
            }]
        );
        assert_eq!(second.next_offset, None);
        let (_, reopened) = read_selection(&document, &saved, &asset, &binding, &limits).unwrap();
        assert_eq!(reopened, result.set);
        let (_, mut oversized_record) = resolve_handle(&document, &saved.id, &limits).unwrap();
        oversized_record.query.request = serde_json::json!({"large":"x".repeat(8192)});
        let mut small_manifest = limits.clone();
        small_manifest.max_manifest_bytes = 256;
        assert_eq!(
            record_bytes(&oversized_record, &small_manifest)
                .unwrap_err()
                .code,
            "selection_store_budget_exceeded"
        );
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&[255, 0, 255, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let png_sha256 = crate::evidence::hex_lower(&Sha256::digest(&png));
        let highlighted = save_selection(
            &document,
            &binding,
            &result.set,
            QueryProvenance {
                request: serde_json::json!({"kind":"all"}),
                query_sha256: result.report.query_sha256.clone(),
                bound_selections: vec![],
            },
            &result.report,
            Some(PendingHighlight {
                png,
                metadata: serde_json::json!({
                "kind":"selection_highlight_review_image", "pickable":false,
                "model":binding.clone(),"membership_sha256":result.set.membership_sha256(),
                "selection_faces":2,"png_sha256":png_sha256,
                "original_image_sha256":"d".repeat(64),
                "view_implementation_sha256":"e".repeat(64),
                "camera":valid_camera(),"mode":"neutral",
                "observation_manifest_sha256":"f".repeat(64),
                "source_view":"v0001","source_observation":"/recorded/observation" }),
            }),
            &limits,
        )
        .unwrap();
        assert_eq!(
            page_selection(&document, &highlighted, 0, 1, &limits)
                .unwrap()
                .faces
                .len(),
            1
        );
        let (_, highlighted_record) = resolve_handle(&document, &highlighted.id, &limits).unwrap();
        let image = document.join(highlighted_record.highlight.unwrap().image.path);
        let mut image_bytes = fs::read(&image).unwrap();
        let last = image_bytes.len() - 1;
        image_bytes[last] ^= 1;
        fs::write(&image, image_bytes).unwrap();
        assert_eq!(
            page_selection(&document, &highlighted, 0, 1, &limits)
                .unwrap_err()
                .exit_code,
            5
        );
        let mut tight = limits.clone();
        tight.max_publication_bytes = 1;
        assert_eq!(
            page_selection(&document, &saved, 0, 1, &tight)
                .unwrap_err()
                .code,
            "selection_store_budget_exceeded"
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                document.join(format!("selections/{}.json", saved.id)),
                document.join("selections/s9999.json"),
            )
            .unwrap();
            assert!(resolve_handle(&document, "s9999", &limits).is_err());
        }
        let mut wrong = binding.clone();
        wrong.revision_sha256 = "b".repeat(64);
        assert_eq!(
            read_selection(&document, &saved, &asset, &wrong, &limits)
                .unwrap_err()
                .exit_code,
            5
        );
        let (reference, record) = resolve_handle(&document, &saved.id, &limits).unwrap();
        assert_eq!(reference, saved);
        let blob = document.join(record.membership.path);
        let mut bytes = fs::read(&blob).unwrap();
        bytes[0] = 1;
        fs::write(&blob, bytes).unwrap();
        assert_eq!(
            page_selection(&document, &saved, 0, 1, &limits)
                .unwrap_err()
                .exit_code,
            5
        );
        assert_eq!(
            read_selection(&document, &saved, &asset, &binding, &limits)
                .unwrap_err()
                .exit_code,
            5
        );
    }

    #[test]
    fn membership_hash_precedes_tuple_errors_but_valid_hash_keeps_validation() {
        let dir = TestDirectory::new();
        let document = dir.document();
        let asset = two_face_asset();
        let status = store::create_document(
            &document,
            Path::new("source.stl"),
            b"preserved source",
            "stl",
            &asset,
        )
        .unwrap();
        let binding = ModelBinding::from_status(&status).unwrap();
        let result = select::select(&asset, &Query::All, &SelectOptions::default()).unwrap();
        let limits = SelectionStoreLimits::default();
        let saved = save_selection(
            &document,
            &binding,
            &result.set,
            QueryProvenance {
                request: serde_json::json!({"kind":"all"}),
                query_sha256: result.report.query_sha256.clone(),
                bound_selections: vec![],
            },
            &result.report,
            None,
            &limits,
        )
        .unwrap();
        let (_, record) = resolve_handle(&document, &saved.id, &limits).unwrap();
        let source = exact_binding(&document, &binding).unwrap();
        let blob = document.join(&record.membership.path);
        let original = fs::read(&blob).unwrap();
        assert_eq!(original.len(), 48);

        let mut invalid_face = original.clone();
        invalid_face[0] = 1; // Object 1 is outside this revision.
        fs::write(&blob, &invalid_face).unwrap();
        assert_eq!(
            stream_membership(&document, &record, &source, &limits, (0, 1), Instant::now())
                .unwrap_err()
                .exit_code,
            5
        );

        // A separately hashed malformed blob still receives the original
        // precise tuple error after its entire stream has been checked.
        let accept_bytes = |bytes: &[u8]| {
            let mut accepted = record.clone();
            let raw = crate::evidence::hex_lower(&Sha256::digest(bytes));
            accepted.membership.sha256 = raw.clone();
            accepted.membership.path = format!("blobs/{raw}");
            let mut domain = Sha256::new();
            domain.update(FACE_SET_DOMAIN);
            domain.update(accepted.membership.count.to_le_bytes());
            domain.update(bytes);
            accepted.membership_sha256 = crate::evidence::hex_lower(&domain.finalize());
            accepted.metrics["membership_sha256"] =
                serde_json::json!(accepted.membership_sha256.clone());
            validate_record(&accepted, &saved.id, &limits).unwrap();
            fs::write(document.join(&accepted.membership.path), bytes).unwrap();
            accepted
        };
        let accepted_face = accept_bytes(&invalid_face);
        let error = stream_membership(
            &document,
            &accepted_face,
            &source,
            &limits,
            (0, 1),
            Instant::now(),
        )
        .unwrap_err();
        assert_eq!(error.exit_code, 1);
        assert!(error.message.contains("object index"), "{error}");

        let mut unsorted = original.clone();
        unsorted[24..48].copy_from_slice(&original[..24]);
        let accepted_order = accept_bytes(&unsorted);
        let error = stream_membership(
            &document,
            &accepted_order,
            &source,
            &limits,
            (0, 1),
            Instant::now(),
        )
        .unwrap_err();
        assert_eq!(error.exit_code, 1);
        assert!(error.message.contains("strictly increasing"), "{error}");

        fs::write(&blob, &original[..original.len() - 1]).unwrap();
        assert_eq!(
            stream_membership(&document, &record, &source, &limits, (0, 1), Instant::now())
                .unwrap_err()
                .exit_code,
            5
        );
        let mut grown = original.clone();
        grown.push(0);
        fs::write(&blob, grown).unwrap();
        assert_eq!(
            stream_membership(&document, &record, &source, &limits, (0, 1), Instant::now())
                .unwrap_err()
                .exit_code,
            5
        );
        assert_eq!(
            read_membership_tuple(&mut Cursor::new(&original[..23]), &blob)
                .unwrap_err()
                .exit_code,
            5
        );
    }

    fn bound_record() -> RevisionRecord {
        // Exercises instance/mesh binding without needing a full file fixture.
        let blob = |kind, component_type: ComponentType, arity, count| BufferRef {
            path: format!("blobs/{}", "a".repeat(64)),
            sha256: "a".repeat(64),
            byte_length: count * arity as u64 * component_type.byte_width(),
            count,
            component_type,
            arity,
            kind,
        };
        RevisionRecord {
            intent_sources: Vec::new(),
            lineage: None,
            schema: "3dp/model-revision/1".into(),
            document_id: "x".into(),
            revision: "r0001".into(),
            parent: None,
            features: vec![],
            edit: None,
            feature_states: vec![],
            source: super::super::document::SourceRecord {
                original_path: "x".into(),
                format: "stl".into(),
                blob: blob(BufferKind::Source, ComponentType::U8, 1, 0),
            },
            counts: super::super::document::AssetCounts {
                meshes: 1,
                vertices: 3,
                triangles: 2,
                objects: 1,
                materials: 0,
                textures: 0,
                texture_bytes: 0,
            },
            meshes: vec![super::super::document::MeshRecord {
                id: "m".into(),
                positions: blob(BufferKind::Positions, ComponentType::F64, 3, 3),
                triangles: blob(BufferKind::Triangles, ComponentType::U32, 3, 2),
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: blob(BufferKind::FaceMaterials, ComponentType::U32, 1, 2),
            }],
            objects: vec![ModelObject {
                id: "o".into(),
                name: "instance".into(),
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
    #[test]
    fn tuple_is_exact_u64le_and_rejects_changed_instance_or_face() {
        let source = bound_record();
        let f = FaceRef {
            object: 0,
            mesh: 0,
            face: 1,
        };
        let bytes = tuple_bytes(f).unwrap();
        assert_eq!(&bytes[16..24], &1u64.to_le_bytes());
        assert_eq!(decode_tuple(&bytes).unwrap(), f);
        validate_face(&source, f).unwrap();
        assert!(validate_face(&source, FaceRef { object: 1, ..f }).is_err());
        assert!(validate_face(&source, FaceRef { face: 2, ..f }).is_err());
        assert!(validate_face(&source, FaceRef { mesh: 1, ..f }).is_err());
    }
    #[test]
    fn sorted_membership_hash_matches_core_and_window_is_not_a_membership() {
        let asset = ModelAsset {
            meshes: vec![Mesh {
                id: "m".into(),
                positions: vec![[0.; 3]; 3],
                triangles: vec![[0, 1, 2]; 2],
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
        };
        let faces = [
            FaceRef {
                object: 0,
                mesh: 0,
                face: 0,
            },
            FaceRef {
                object: 0,
                mesh: 0,
                face: 1,
            },
        ];
        let set = FaceSet::from_sorted_unique(&asset, faces.to_vec()).unwrap();
        let mut h = Sha256::new();
        h.update(FACE_SET_DOMAIN);
        h.update(2u64.to_le_bytes());
        for face in faces {
            h.update(tuple_bytes(face).unwrap());
        }
        assert_eq!(
            set.membership_sha256(),
            crate::evidence::hex_lower(&h.finalize())
        );
        assert_ne!(
            set.membership_sha256(),
            crate::evidence::hex_lower(&Sha256::digest(tuple_bytes(faces[0]).unwrap()))
        );
        assert!(!valid_handle("s0000"));
        assert!(!valid_handle("s00001"));
        assert!(!valid_handle("../s0001"));
    }

    #[test]
    fn highlight_reference_requires_exact_model_membership_and_nonpickable_scope() {
        let model = ModelBinding {
            document_id: "doc".into(),
            revision: "r0001".into(),
            revision_sha256: "a".repeat(64),
        };
        let membership_sha256 = "b".repeat(64);
        let sha256 = "c".repeat(64);
        let mut highlight = StoredHighlight {
            image: BufferRef {
                path: format!("blobs/{sha256}"),
                sha256: sha256.clone(),
                byte_length: 12,
                count: 12,
                component_type: ComponentType::U8,
                arity: 1,
                kind: BufferKind::SelectionHighlight,
            },
            metadata: serde_json::json!({
                "kind":"selection_highlight_review_image","pickable":false,
                "model":model.clone(),"membership_sha256":membership_sha256.clone(),"selection_faces":2,
                "png_sha256":sha256.clone(),"original_image_sha256":"d".repeat(64),
                "view_implementation_sha256":"e".repeat(64),
                "camera":valid_camera(),"mode":"neutral",
                "observation_manifest_sha256":"f".repeat(64),
                "source_view":"v0001","source_observation":"/recorded/observation" }),
        };
        let limits = SelectionStoreLimits::default();
        validate_highlight(&model, &membership_sha256, 2, &highlight, &limits).unwrap();
        highlight.metadata["pickable"] = serde_json::json!(true);
        assert!(validate_highlight(&model, &membership_sha256, 2, &highlight, &limits).is_err());
        highlight.metadata["pickable"] = serde_json::json!(false);
        highlight.metadata["membership_sha256"] = serde_json::json!("f".repeat(64));
        assert!(validate_highlight(&model, &membership_sha256, 2, &highlight, &limits).is_err());
        highlight.metadata["membership_sha256"] = serde_json::json!(membership_sha256);
        highlight.metadata["camera"] = serde_json::json!({});
        assert!(validate_highlight(&model, &membership_sha256, 2, &highlight, &limits).is_err());
        highlight.metadata["camera"] = serde_json::json!(valid_camera());
        highlight.metadata["mode"] = serde_json::json!("solid");
        assert!(validate_highlight(&model, &membership_sha256, 2, &highlight, &limits).is_err());
        highlight.metadata["mode"] = serde_json::json!("neutral");
        highlight.metadata["source_view"] = serde_json::json!("../bad");
        assert!(validate_highlight(&model, &membership_sha256, 2, &highlight, &limits).is_err());
        highlight.metadata["source_view"] = serde_json::json!("v0001");
        highlight.metadata["observation_manifest_sha256"] = serde_json::json!("bad");
        assert!(validate_highlight(&model, &membership_sha256, 2, &highlight, &limits).is_err());
        highlight.metadata["observation_manifest_sha256"] = serde_json::json!("f".repeat(64));
        let mut wrong_model = model.clone();
        wrong_model.revision = "r0002".into();
        assert!(
            validate_highlight(&wrong_model, &membership_sha256, 2, &highlight, &limits).is_err()
        );
        let mut tight = limits.clone();
        tight.max_highlight_bytes = 11;
        assert!(validate_highlight(&model, &membership_sha256, 2, &highlight, &tight).is_err());
    }

    #[test]
    fn exact_metadata_reader_refuses_truncation_and_growth() {
        let path = Path::new("selection.json");
        assert_eq!(
            read_exact_metadata(&mut Cursor::new(b"abc"), path, 3)
                .unwrap()
                .as_slice(),
            b"abc"
        );
        assert_eq!(
            read_exact_metadata(&mut Cursor::new(b"abc"), path, 2)
                .unwrap_err()
                .exit_code,
            5
        );
        assert_eq!(
            read_exact_metadata(&mut Cursor::new(b"abc"), path, 4)
                .unwrap_err()
                .exit_code,
            5
        );
    }

    #[test]
    fn final_cancel_keeps_manifest_invisible_and_durability_error_names_visible_handle() {
        let dir = TestDirectory::new();
        let pending = dir.0.join("pending.json");
        let final_path = dir.0.join("s0001.json");
        fs::write(&pending, b"complete pending bytes").unwrap();
        let mut limits = SelectionStoreLimits::default();
        limits.cancellation = Some(Arc::new(AtomicBool::new(true)));
        let err =
            publish_selection_manifest(&pending, &final_path, Instant::now(), &limits).unwrap_err();
        assert_eq!(err.exit_code, 130);
        assert!(!final_path.exists());
        assert_eq!(fs::read(&pending).unwrap(), b"complete pending bytes");
        let source = ModelError::new("selection_store_io", "sync failed", 4);
        let uncertain = publication_durability("s0001", &final_path, &source);
        assert_eq!(uncertain.code, "selection_publication_durability");
        assert_eq!(uncertain.exit_code, 4);
        assert!(uncertain.message.contains("s0001"));
        assert!(
            uncertain
                .message
                .contains(&final_path.display().to_string())
        );
        assert!(uncertain.hint.contains("before retrying"));
    }
}

// ------------------------------------------------------------------ boundary warnings

fn query_kinds(query: &Value, out: &mut Vec<String>) {
    match query {
        Value::Object(map) => {
            if let Some(kind) = map.get("kind").and_then(Value::as_str) {
                out.push(kind.to_string());
                if kind == "grow" && map.get("within").is_some_and(|w| !w.is_null()) {
                    out.push("grow_within".into());
                }
            }
            for v in map.values() {
                query_kinds(v, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| query_kinds(v, out)),
        _ => {}
    }
}

/// A warning when a stored selection's boundary is (partly) a geometric cut (a box, plane,
/// slab, grow `within` set or grow distance limit) rather than a natural boundary. Records
/// made before boundary accounting are judged from their query and flagged as unverified.
pub fn boundary_warning(feature: Option<&str>, id: &str, metrics: &Value, request: &Value) -> Option<Value> {
    let subject = match feature {
        Some(name) => format!("Feature {name} (selection {id})"),
        None => format!("Selection {id}"),
    };
    let code = if feature.is_some() { "feature_boundary_cut" } else { "selection_boundary_cut" };
    if let Some(boundary) = metrics.get("boundary").filter(|b| b.is_object()) {
        let cut_edges = boundary["cut_edges"].as_u64().unwrap_or(0);
        if cut_edges == 0 {
            return None;
        }
        let total = boundary["boundary_edges"].as_u64().unwrap_or(cut_edges).max(1);
        let cuts: Vec<Value> = boundary["cuts"].as_array().cloned().unwrap_or_default();
        let kinds: Vec<String> = cuts
            .iter()
            .filter_map(|c| {
                let kind = c["kind"].as_str()?;
                let at = c["centroid_mm"]
                    .as_array()
                    .map(|p| {
                        let v: Vec<String> = p.iter().map(|x| format!("{:.1}", x.as_f64().unwrap_or(f64::NAN))).collect();
                        format!(" near [{}]", v.join(", "))
                    })
                    .unwrap_or_default();
                Some(format!(
                    "{kind} cut {:.1} mm over {} faces{at}",
                    c["cut_length_mm"].as_f64().unwrap_or(0.0),
                    c["faces_on_cut"].as_u64().unwrap_or(0)
                ))
            })
            .collect();
        return Some(serde_json::json!({
            "code": code,
            "feature": feature,
            "selection": id,
            "message": format!(
                "{subject}: {cut_edges} of {total} boundary edges ({:.0}%) are a geometric cut, not a natural boundary: {}. The surface beyond the cut is not in the {}; re-select with a part query or confirm this boundary with the user.",
                100.0 * cut_edges as f64 / total as f64,
                kinds.join("; "),
                if feature.is_some() { "feature" } else { "selection" }
            ),
            "cut_edges": cut_edges,
            "boundary_edges": total,
            "cuts": cuts,
        }));
    }
    let mut kinds = Vec::new();
    query_kinds(request, &mut kinds);
    let geometric: Vec<&str> = ["bounds", "half_space", "slab", "grow_within", "grow"]
        .into_iter()
        .filter(|k| kinds.iter().any(|x| x == k))
        .collect();
    if geometric.is_empty() {
        return None;
    }
    Some(serde_json::json!({
        "code": if feature.is_some() { "feature_boundary_unverified" } else { "selection_boundary_unverified" },
        "feature": feature,
        "selection": id,
        "message": format!(
            "{subject} predates boundary accounting and its query uses {}: its boundary may be a box, plane or distance cut. Re-select it to have the cut located.",
            geometric.join(", ")
        ),
        "query_kinds": geometric,
    }))
}

/// Boundary warnings for each stored selection of a named feature.
pub fn feature_boundary_warnings(
    document: &Path,
    feature: &str,
    selections: &[SelectionRef],
    limits: &SelectionStoreLimits,
) -> ModelResult<Vec<Value>> {
    let mut out = Vec::new();
    for reference in selections {
        let (_, record) = resolve_handle(document, &reference.id, limits)?;
        if let Some(w) = boundary_warning(Some(feature), &reference.id, &record.metrics, &record.query.request) {
            out.push(w);
        }
    }
    Ok(out)
}
