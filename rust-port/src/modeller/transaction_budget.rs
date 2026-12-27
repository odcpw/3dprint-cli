//! FM03 whole-request admission helpers. Scratch, unlinked until root integrates it.
//!
//! The store validates paths, schemas and blob hashes. This module only refuses a
//! declared edit budget before the store allocates the parent arrays, and gives
//! the transaction caller explicit charges for later JSON/record allocations.
//! These are conservative resident estimates, not allocator RSS measurements.

use super::document::{
    BufferRef, MAX_MANIFEST_BYTES, MeshRecord, RevisionRecord, valid_digest, valid_revision,
};
use super::feature::FeatureState;
use super::intent::IntentLimits;
use super::intent_store::Guard as IntentGuard;
use super::mesh::{
    Diagnostic, ImportLimits, Material, Mesh, ModelAsset, ModelError, ModelObject, ModelResult,
    Texture,
};
use super::observation::ModelBinding;
use super::operations;
use super::select_store::SelectionRef;
use super::store;
use serde::Serialize;
use serde_json::Value;
use std::io::{Read, Write};
use std::mem::size_of;
use std::path::Path;

const SCAN_CHUNK: usize = 16 * 1024;
// A map field owns its key and a tree entry in addition to the key/value
// slots counted below. This allowance is deliberately larger than one node.
const MAP_FIELD_BYTES: u64 = 128;
const NEW_MANIFEST_ENTRY_BYTES: u64 = 2_048;
// store::put_f64_checked's largest 4096 * 4 * 8 chunk and put_blob's
// 64 KiB BufWriter can coexist while dense geometry and records are live.
const NUMERIC_STREAM_SCRATCH_BYTES: u64 = 4096 * 4 * 8 + 64 * 1024;

fn budget(field: &str, need: u64, limit: u64) -> ModelError {
    let mut e = ModelError::new(
        "edit_budget_exceeded",
        format!("{field} needs at least {need} resident bytes; limit is {limit}"),
        2,
    );
    e.field = Some(field.into());
    e.hint = "Raise the explicit edit byte budget or use a smaller bound model/request; no revision was published.".into();
    e
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("edit_invalid", message, 2);
    e.field = Some(field.into());
    e
}

fn changed(message: impl Into<String>) -> ModelError {
    ModelError::new("model_artifact_changed", message, 5)
}

fn add(parts: &[u64]) -> ModelResult<u64> {
    parts.iter().try_fold(0u64, |sum, part| {
        sum.checked_add(*part)
            .ok_or_else(|| budget("max_bytes", u64::MAX, u64::MAX))
    })
}

fn mul(a: u64, b: u64) -> ModelResult<u64> {
    a.checked_mul(b)
        .ok_or_else(|| budget("max_bytes", u64::MAX, u64::MAX))
}

fn count(n: usize) -> ModelResult<u64> {
    u64::try_from(n).map_err(|_| budget("max_bytes", u64::MAX, u64::MAX))
}

fn room(need: u64, max_bytes: u64, field: &str) -> ModelResult<u64> {
    if need > max_bytes {
        return Err(budget(field, need, max_bytes));
    }
    Ok(max_bytes - need)
}

/// Charge `extra` beside all currently retained data; caller records the returned
/// total in its one request-level ledger before making the corresponding allocation.
pub fn require_room(occupied: u64, extra: u64, max_bytes: u64) -> ModelResult<u64> {
    let need = add(&[occupied, extra])?;
    room(need, max_bytes, "max_bytes")?;
    Ok(need)
}

#[derive(Clone, Copy, Debug, Default)]
struct JsonShape {
    encoded_bytes: u64,
    values_and_keys: u64,
    array_starts: u64,
    object_fields: u64,
    object_starts: u64,
}

impl JsonShape {
    /// Raw bytes coexist with parsed metadata during serde deserialization. A
    /// scalar in a dense `[0,0,...]` costs far more than four source bytes:
    /// count every lexical value/key slot and each object entry separately.
    fn peak_bytes(self) -> ModelResult<u64> {
        let slot = (size_of::<Value>() + 2 * size_of::<usize>()) as u64;
        add(&[
            mul(self.encoded_bytes, 2)?,
            mul(self.values_and_keys, slot)?,
            mul(self.array_starts, size_of::<Vec<Value>>() as u64)?,
            mul(self.object_fields, MAP_FIELD_BYTES)?,
            mul(
                self.object_starts,
                size_of::<std::collections::BTreeMap<String, Value>>() as u64,
            )?,
        ])
    }
}

struct ShapeWriter {
    shape: JsonShape,
    max_bytes: u64,
    in_string: bool,
    escaped: bool,
    primitive: bool,
    refused: bool,
}

impl ShapeWriter {
    fn new(max_bytes: u64) -> Self {
        Self {
            shape: JsonShape::default(),
            max_bytes,
            in_string: false,
            escaped: false,
            primitive: false,
            refused: false,
        }
    }

    fn bump(value: &mut u64) -> std::io::Result<()> {
        *value = value
            .checked_add(1)
            .ok_or_else(|| std::io::Error::other("JSON shape counter overflow"))?;
        Ok(())
    }

    fn scan(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let length = u64::try_from(bytes.len())
            .map_err(|_| std::io::Error::other("JSON byte count exceeds u64"))?;
        self.shape.encoded_bytes = self
            .shape
            .encoded_bytes
            .checked_add(length)
            .ok_or_else(|| std::io::Error::other("JSON byte counter overflow"))?;
        if self.shape.encoded_bytes > self.max_bytes {
            self.refused = true;
            return Err(std::io::Error::other("bounded JSON byte limit"));
        }
        for &byte in bytes {
            if self.in_string {
                if self.escaped {
                    self.escaped = false;
                } else if byte == b'\\' {
                    self.escaped = true;
                } else if byte == b'"' {
                    self.in_string = false;
                }
                continue;
            }
            match byte {
                b'"' => {
                    Self::bump(&mut self.shape.values_and_keys)?;
                    self.in_string = true;
                    self.primitive = false;
                }
                b'[' => {
                    Self::bump(&mut self.shape.values_and_keys)?;
                    Self::bump(&mut self.shape.array_starts)?;
                    self.primitive = false;
                }
                b'{' => {
                    Self::bump(&mut self.shape.values_and_keys)?;
                    Self::bump(&mut self.shape.object_starts)?;
                    self.primitive = false;
                }
                b':' => {
                    Self::bump(&mut self.shape.object_fields)?;
                    self.primitive = false;
                }
                b'-' | b'0'..=b'9' | b't' | b'f' | b'n' if !self.primitive => {
                    Self::bump(&mut self.shape.values_and_keys)?;
                    self.primitive = true;
                }
                b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r' => self.primitive = false,
                _ => {}
            }
        }
        Ok(())
    }
}

impl Write for ShapeWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.scan(bytes)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn file_shape(
    document: &Path,
    relative: &str,
    max_bytes: u64,
    guard: &IntentGuard<'_>,
) -> ModelResult<JsonShape> {
    guard.check()?;
    let mut file = store::open_document_file(document, relative)?;
    let length = file
        .metadata()
        .map_err(|e| changed(format!("{relative}: cannot stat bound metadata: {e}")))?
        .len();
    if length == 0 || length > MAX_MANIFEST_BYTES {
        return Err(changed(format!(
            "{relative}: metadata length is outside the format cap"
        )));
    }
    room(length, max_bytes, "max_bytes")?; // before the first read or parse
    let mut writer = ShapeWriter::new(MAX_MANIFEST_BYTES);
    let mut chunk = [0u8; SCAN_CHUNK];
    loop {
        guard.check()?;
        let n = file
            .read(&mut chunk)
            .map_err(|e| changed(format!("{relative}: cannot read bound metadata: {e}")))?;
        if n == 0 {
            break;
        }
        writer
            .scan(&chunk[..n])
            .map_err(|e| changed(format!("{relative}: metadata scan failed: {e}")))?;
    }
    guard.check()?;
    if writer.shape.encoded_bytes != length {
        return Err(changed(format!(
            "{relative}: metadata length changed during preflight"
        )));
    }
    Ok(writer.shape)
}

/// Serialize into counters without allocating the encoded JSON. Call this before
/// `serde_json::to_value`, `json!`, or a persisted trace/record buffer is built.
#[derive(Clone, Copy, Debug)]
pub struct JsonReserve {
    pub encoded_bytes: u64,
    pub peak_bytes: u64,
}

pub fn json_reserve<T: Serialize + ?Sized>(
    value: &T,
    max_encoded_bytes: u64,
) -> ModelResult<JsonReserve> {
    let mut writer = ShapeWriter::new(max_encoded_bytes);
    let result = serde_json::to_writer(&mut writer, value);
    if writer.refused {
        return Err(budget(
            "max_bytes",
            writer.shape.encoded_bytes,
            max_encoded_bytes,
        ));
    }
    result.map_err(|e| invalid("request", format!("Cannot size bounded JSON: {e}")))?;
    Ok(JsonReserve {
        encoded_bytes: writer.shape.encoded_bytes,
        peak_bytes: writer.shape.peak_bytes()?,
    })
}

fn parent_asset_bytes(record: &RevisionRecord) -> ModelResult<u64> {
    let mut total = add(&[
        size_of::<ModelAsset>() as u64,
        mul(count(record.meshes.len())?, size_of::<Mesh>() as u64)?,
        mul(
            count(record.objects.capacity())?,
            size_of::<ModelObject>() as u64,
        )?,
        mul(
            count(record.materials.capacity())?,
            size_of::<Material>() as u64,
        )?,
        mul(count(record.textures.len())?, size_of::<Texture>() as u64)?,
        mul(
            count(record.diagnostics.capacity())?,
            size_of::<Diagnostic>() as u64,
        )?,
    ])?;
    for mesh in &record.meshes {
        total = add(&[
            total,
            count(mesh.id.capacity())?,
            mesh.positions.byte_length,
            mesh.triangles.byte_length,
            mul(mesh.face_materials.count, size_of::<Option<u32>>() as u64)?,
            mesh.corner_normals.as_ref().map_or(0, |r| r.byte_length),
            mesh.corner_uv0.as_ref().map_or(0, |r| r.byte_length),
            mesh.corner_colours.as_ref().map_or(0, |r| r.byte_length),
        ])?;
    }
    for object in &record.objects {
        total = add(&[
            total,
            count(object.id.capacity())?,
            count(object.name.capacity())?,
        ])?;
    }
    for material in &record.materials {
        // The inline Value slot is already inside its Material slot above.
        let owned = operations::json_resident_bytes(&material.definition)?
            .checked_sub(size_of::<Value>() as u64)
            .ok_or_else(|| budget("max_bytes", u64::MAX, u64::MAX))?;
        total = add(&[total, count(material.name.capacity())?, owned])?;
    }
    for texture in &record.textures {
        total = add(&[
            total,
            count(texture.name.capacity())?,
            count(texture.mime_type.capacity())?,
            texture.blob.byte_length,
        ])?;
    }
    for diagnostic in &record.diagnostics {
        total = add(&[
            total,
            count(diagnostic.code.capacity())?,
            count(diagnostic.message.capacity())?,
        ])?;
    }
    Ok(total)
}

#[derive(Clone, Copy, Debug)]
pub struct ParentPreflight {
    pub manifest_encoded_bytes: u64,
    pub revision_encoded_bytes: u64,
    /// Two parsed metadata documents and their raw byte buffers at peak.
    pub metadata_peak_bytes: u64,
    /// Predicted resident ModelAsset before any numeric/texture blob is decoded.
    pub parent_resident_bytes: u64,
    /// Metadata, parent and its one required candidate clone, before features.
    pub minimum_edit_peak_bytes: u64,
    pub parent_meshes: usize,
    /// One parent revision record at raw-plus-parsed peak; useful for a live
    /// record ledger entry before the geometry preparation overlap.
    pub revision_metadata_peak_bytes: u64,
}

/// Read bounded metadata only. This validates the exact expected HEAD and the
/// stored buffer inventory, then refuses impossible parent+candidate budgets
/// before `store::load_document_with_status` starts allocating numeric arrays.
pub fn preflight_parent(
    document: &Path,
    expected: &ModelBinding,
    import_limits: &ImportLimits,
    max_bytes: u64,
) -> ModelResult<ParentPreflight> {
    preflight_parent_with_intent_limits(
        document,
        expected,
        import_limits,
        max_bytes,
        &IntentLimits::default(),
    )
}

/// The edit preflight's metadata scans and immutable source-hash stream share
/// the caller's remaining deadline and cancellation token.
pub fn preflight_parent_with_intent_limits(
    document: &Path,
    expected: &ModelBinding,
    import_limits: &ImportLimits,
    max_bytes: u64,
    intent_limits: &IntentLimits,
) -> ModelResult<ParentPreflight> {
    let guard = IntentGuard::new(intent_limits)?;
    if !valid_revision(&expected.revision) || !valid_digest(&expected.revision_sha256) {
        return Err(invalid(
            "expected_parent",
            "Expected revision/hash is malformed",
        ));
    }
    if max_bytes == 0 {
        return Err(budget("max_bytes", 1, 0));
    }
    let manifest = file_shape(document, "model.json", max_bytes, &guard)?;
    let relative = format!("revisions/{}/record.json", expected.revision);
    let revision = file_shape(document, &relative, max_bytes, &guard)?;
    // read_records also verifies the immutable initial intent inventory and
    // streams source hashes with one fixed 64 KiB buffer. Admit that before it runs.
    let initial_metadata = if expected.revision != super::document::INITIAL_REVISION {
        file_shape(document, "revisions/r0001/record.json", max_bytes, &guard)?.peak_bytes()?
    } else {
        0
    };
    let metadata_peak_bytes = add(&[
        manifest.peak_bytes()?,
        revision.peak_bytes()?,
        initial_metadata,
        64 * 1024,
    ])?;
    // The metadata budget is checked before serde parses either file.
    room(metadata_peak_bytes, max_bytes, "max_bytes")?;
    // read_records validates reference counts without decoding blobs. Keep its
    // import cap, then report the edit's own parent+candidate budget below.
    let (head, record) = store::read_records_with_intent_limits(
        document,
        Some(&expected.revision),
        import_limits,
        &guard.parser_limits()?,
    )?;
    guard.check()?;
    if head.document_id != expected.document_id
        || head.current_revision != expected.revision
        || head
            .revisions
            .get(&expected.revision)
            .is_none_or(|r| r.sha256 != expected.revision_sha256)
    {
        let mut e = ModelError::new(
            "model_parent_conflict",
            "Document head differs from the exact expected parent",
            5,
        );
        e.field = Some("expected_parent".into());
        return Err(e);
    }
    let parent_resident_bytes = parent_asset_bytes(&record)?;
    let minimum_edit_peak_bytes = add(&[metadata_peak_bytes, mul(parent_resident_bytes, 2)?])?;
    room(minimum_edit_peak_bytes, max_bytes, "max_bytes")?;
    Ok(ParentPreflight {
        manifest_encoded_bytes: manifest.encoded_bytes,
        revision_encoded_bytes: revision.encoded_bytes,
        metadata_peak_bytes,
        parent_resident_bytes,
        minimum_edit_peak_bytes,
        parent_meshes: record.meshes.len(),
        revision_metadata_peak_bytes: revision.peak_bytes()?,
    })
}

#[derive(Clone, Copy, Debug)]
pub struct RevisionPreflight {
    /// Raw and parsed document/revision metadata at their combined peak.
    pub metadata_peak_bytes: u64,
    /// Estimated resident ModelAsset decoded from this exact revision.
    pub asset_resident_bytes: u64,
    /// Metadata plus one decoded asset; there is no candidate clone.
    pub minimum_load_peak_bytes: u64,
}

/// Admit the metadata and one asset for an exact immutable revision before a
/// read-only caller decodes its arrays. The requested revision may be older than
/// HEAD. This inspects bound metadata only; the subsequent load still verifies
/// every referenced blob's bytes and must keep its own deadline/cancellation.
pub fn preflight_revision(
    document: &Path,
    binding: &ModelBinding,
    import_limits: &ImportLimits,
    max_bytes: u64,
) -> ModelResult<RevisionPreflight> {
    preflight_revision_with_intent_limits(
        document,
        binding,
        import_limits,
        max_bytes,
        &IntentLimits::default(),
    )
}

/// An exact older revision may be measured/exported without changing HEAD;
/// caller time and cancellation also bound its preserved intent source hashes.
pub fn preflight_revision_with_intent_limits(
    document: &Path,
    binding: &ModelBinding,
    import_limits: &ImportLimits,
    max_bytes: u64,
    intent_limits: &IntentLimits,
) -> ModelResult<RevisionPreflight> {
    let guard = IntentGuard::new(intent_limits)?;
    if !uuid::Uuid::parse_str(&binding.document_id)
        .is_ok_and(|id| id.to_string() == binding.document_id)
        || !valid_revision(&binding.revision)
        || !valid_digest(&binding.revision_sha256)
    {
        return Err(invalid(
            "model",
            "Document/revision/hash binding is malformed",
        ));
    }
    if max_bytes == 0 {
        return Err(budget("max_bytes", 1, 0));
    }
    let manifest = file_shape(document, "model.json", max_bytes, &guard)?;
    let relative = format!("revisions/{}/record.json", binding.revision);
    let revision = file_shape(document, &relative, max_bytes, &guard)?;
    let initial_metadata = if binding.revision != super::document::INITIAL_REVISION {
        file_shape(document, "revisions/r0001/record.json", max_bytes, &guard)?.peak_bytes()?
    } else {
        0
    };
    let metadata_peak_bytes = add(&[
        manifest.peak_bytes()?,
        revision.peak_bytes()?,
        initial_metadata,
        64 * 1024,
    ])?;
    room(metadata_peak_bytes, max_bytes, "max_bytes")?; // before either serde parse

    let (head, record) = store::read_records_with_intent_limits(
        document,
        Some(&binding.revision),
        import_limits,
        &guard.parser_limits()?,
    )?;
    guard.check()?;
    if head.document_id != binding.document_id
        || record.revision != binding.revision
        || head
            .revisions
            .get(&binding.revision)
            .is_none_or(|reference| reference.sha256 != binding.revision_sha256)
    {
        let mut error = changed("Document/revision/hash differs from the exact model binding");
        error.field = Some("model".into());
        return Err(error);
    }
    let asset_resident_bytes = parent_asset_bytes(&record)?;
    let minimum_load_peak_bytes = add(&[metadata_peak_bytes, asset_resident_bytes])?;
    room(minimum_load_peak_bytes, max_bytes, "max_bytes")?;
    Ok(RevisionPreflight {
        metadata_peak_bytes,
        asset_resident_bytes,
        minimum_load_peak_bytes,
    })
}

fn new_mesh_record_bytes(parent: &ParentPreflight, candidate: &ModelAsset) -> ModelResult<u64> {
    let mut growth = 0u64;
    for mesh in candidate.meshes.iter().skip(parent.parent_meshes) {
        // Six buffer references at most; hashes and paths have fixed 64/70
        // character forms. Existing mesh slots are in the parent record clone.
        growth = add(&[
            growth,
            size_of::<MeshRecord>() as u64,
            count(mesh.id.capacity())?,
            mul(6, add(&[size_of::<BufferRef>() as u64, 64, 70])?)?,
        ])?;
    }
    Ok(growth)
}

/// Charge this extra beside the dense parent/candidate before `prepare_geometry`.
/// It clones the parent record and installs carried feature metadata while the
/// geometry remains live. It deliberately excludes final trace JSON, which the
/// root now creates only AFTER dropping parent/candidate/resolved features.
pub fn derived_record_reserve(
    parent: &ParentPreflight,
    candidate: &ModelAsset,
    states: &[FeatureState],
) -> ModelResult<u64> {
    let states = json_reserve(states, MAX_MANIFEST_BYTES)?;
    add(&[
        // prepare_geometry reopens the parent record, builds a mesh-record
        // vector, then clones the parent record while the caller's copy lives.
        mul(parent.revision_metadata_peak_bytes, 3)?,
        new_mesh_record_bytes(parent, candidate)?,
        states.peak_bytes,
        NUMERIC_STREAM_SCRATCH_BYTES,
    ])
}

/// Charge this AFTER dense geometry and resolved features are dropped, but
/// BEFORE converting typed checks/request to `Value` or publishing the record.
/// `prepared` is the derived record before its edit trace is attached. The
/// caller pre-sizes the compact final effects/check report with `json_reserve`.
pub fn trace_publication_reserve(
    parent: &ParentPreflight,
    prepared: &RevisionRecord,
    sources: &[SelectionRef],
    request: JsonReserve,
    effects: JsonReserve,
) -> ModelResult<u64> {
    let record = json_reserve(prepared, MAX_MANIFEST_BYTES)?;
    let sources = json_reserve(sources, MAX_MANIFEST_BYTES)?;
    let record_json_bytes = add(&[
        record.encoded_bytes,
        sources.encoded_bytes,
        request.encoded_bytes,
        effects.encoded_bytes,
        NEW_MANIFEST_ENTRY_BYTES,
    ])?;
    if record_json_bytes > MAX_MANIFEST_BYTES {
        return Err(budget("record.json", record_json_bytes, MAX_MANIFEST_BYTES));
    }
    let head_json_bytes = add(&[parent.manifest_encoded_bytes, NEW_MANIFEST_ENTRY_BYTES])?;
    if head_json_bytes > MAX_MANIFEST_BYTES {
        return Err(budget("model.json", head_json_bytes, MAX_MANIFEST_BYTES));
    }
    // prepared is already resident. Publication rereads the head/parent,
    // serializes the request for validation, and clones effects for its result.
    add(&[
        sources.peak_bytes,
        request.peak_bytes,
        effects.peak_bytes,
        parent.metadata_peak_bytes,
        request.encoded_bytes,
        effects.peak_bytes,
        record_json_bytes,
        head_json_bytes,
        // Publication decodes attached cut lineage after dense geometry is released.
        // Admit that actual decoder scratch/array estimate beside the trace and
        // retained records under the same whole-request memory ceiling.
        prepared
            .lineage
            .as_ref()
            .map(super::lineage_store::decoded_bytes)
            .transpose()?
            .unwrap_or(0),
    ])
}

#[cfg(test)]
mod tests {
    use super::super::document::{DocumentManifest, RecordRef};
    use super::super::intent::IntentKind;
    use super::super::intent_store::IntentInput;
    use super::super::mesh::{IDENTITY, Mesh};
    use super::*;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn fixture() -> ModelAsset {
        ModelAsset {
            meshes: vec![Mesh {
                id: "triangle".into(),
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![Some(0)],
            }],
            objects: vec![ModelObject {
                id: "object".into(),
                name: "object".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![Material {
                name: "dense-but-retained".into(),
                definition: json!({"scalars": (0..256).map(|_| 0).collect::<Vec<_>>() }),
            }],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-fmodeller-tests"));
            let path = base.join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn document(&self) -> PathBuf {
            self.0.join("document")
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "Retained failed transaction-budget test at {}",
                    self.0.display()
                );
            } else {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn dense_scalar_json_is_charged_by_values_not_a_fourfold_text_guess() {
        let value = json!(vec![0u32; 512]);
        let reserve = json_reserve(&value, 16 * 1024).unwrap();
        assert!(reserve.peak_bytes > reserve.encoded_bytes * 4);
        assert!(reserve.peak_bytes >= operations::json_resident_bytes(&value).unwrap());
        assert_eq!(
            json_reserve(&value, reserve.encoded_bytes - 1)
                .unwrap_err()
                .code,
            "edit_budget_exceeded"
        );
        assert_eq!(
            require_room(u64::MAX, 1, u64::MAX).unwrap_err().code,
            "edit_budget_exceeded"
        );
    }

    #[test]
    fn bound_record_preflight_refuses_parent_plus_clone_before_loading_arrays() {
        let dir = Directory::new();
        let document = dir.document();
        let original = fixture();
        let status = store::create_document(
            &document,
            Path::new("source.stl"),
            b"preserved source bytes",
            "stl",
            &original,
        )
        .unwrap();
        let binding = ModelBinding::from_status(&status).unwrap();
        let preflight = preflight_parent(
            &document,
            &binding,
            &ImportLimits::default(),
            64 * 1024 * 1024,
        )
        .unwrap();
        let reopened = store::load_document(&document, None, &ImportLimits::default()).unwrap();
        assert!(
            preflight.parent_resident_bytes >= operations::asset_resident_bytes(&reopened).unwrap()
        );
        assert_eq!(
            preflight.minimum_edit_peak_bytes,
            preflight.metadata_peak_bytes + 2 * preflight.parent_resident_bytes
        );
        // Damage the geometry blob after the successful reopen. The tight
        // budget must refuse from metadata inventory before touching it.
        let (_, record) = store::read_records(&document, None, &ImportLimits::default()).unwrap();
        fs::write(document.join(&record.meshes[0].positions.path), b"corrupt").unwrap();
        let rejected = preflight_parent(
            &document,
            &binding,
            &ImportLimits::default(),
            preflight.minimum_edit_peak_bytes - 1,
        )
        .unwrap_err();
        assert_eq!(rejected.code, "edit_budget_exceeded");
        assert_eq!(rejected.field.as_deref(), Some("max_bytes"));
        let mut bad = binding.clone();
        bad.revision = "../record".into();
        assert_eq!(
            preflight_parent(&document, &bad, &ImportLimits::default(), u64::MAX)
                .unwrap_err()
                .code,
            "edit_invalid"
        );
    }

    #[test]
    fn read_only_preflight_keeps_exact_old_revision_after_head_moves() {
        let dir = Directory::new();
        let document = dir.document();
        let original = fixture();
        let status = store::create_document(
            &document,
            Path::new("source.stl"),
            b"preserved source bytes",
            "stl",
            &original,
        )
        .unwrap();
        let old = ModelBinding::from_status(&status).unwrap();

        let (_, mut later) =
            store::read_records(&document, None, &ImportLimits::default()).unwrap();
        later.revision = "r0002".into();
        later.parent = Some(old.clone());
        later.objects[0].name = "later semantic identity".into();
        let bytes = store::manifest_bytes(&later).unwrap();
        fs::create_dir(document.join("revisions/r0002")).unwrap();
        fs::write(document.join("revisions/r0002/record.json"), &bytes).unwrap();
        let mut head: DocumentManifest =
            serde_json::from_slice(&fs::read(document.join("model.json")).unwrap()).unwrap();
        head.current_revision = "r0002".into();
        head.revisions.insert(
            "r0002".into(),
            RecordRef {
                path: "revisions/r0002/record.json".into(),
                sha256: crate::evidence::hex_lower(&Sha256::digest(&bytes)),
                byte_length: bytes.len() as u64,
            },
        );
        fs::write(
            document.join("model.json"),
            store::manifest_bytes(&head).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store::read_records(&document, None, &ImportLimits::default())
                .unwrap()
                .1
                .revision,
            "r0002"
        );

        let preflight =
            preflight_revision(&document, &old, &ImportLimits::default(), 64 * 1024 * 1024)
                .unwrap();
        assert!(
            preflight.asset_resident_bytes >= operations::asset_resident_bytes(&original).unwrap()
        );
        assert_eq!(
            preflight.minimum_load_peak_bytes,
            preflight.metadata_peak_bytes + preflight.asset_resident_bytes
        );
        let mut stale = old.clone();
        stale.revision_sha256 = "0".repeat(64);
        let error = preflight_revision(
            &document,
            &stale,
            &ImportLimits::default(),
            64 * 1024 * 1024,
        )
        .unwrap_err();
        assert_eq!(error.code, "model_artifact_changed");
        assert_eq!(error.exit_code, 5);
        assert_eq!(error.field.as_deref(), Some("model"));
        stale = old.clone();
        stale.document_id = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            preflight_revision(
                &document,
                &stale,
                &ImportLimits::default(),
                64 * 1024 * 1024
            )
            .unwrap_err()
            .code,
            "model_artifact_changed"
        );
    }

    #[test]
    fn read_only_preflight_refuses_small_budget_before_corrupt_geometry_blob() {
        let dir = Directory::new();
        let document = dir.document();
        let status = store::create_document(
            &document,
            Path::new("source.stl"),
            b"preserved source bytes",
            "stl",
            &fixture(),
        )
        .unwrap();
        let binding = ModelBinding::from_status(&status).unwrap();
        let limits = ImportLimits::default();
        let preflight = preflight_revision(&document, &binding, &limits, 64 * 1024 * 1024).unwrap();
        let (_, record) = store::read_records(&document, Some(&binding.revision), &limits).unwrap();
        fs::write(document.join(&record.meshes[0].positions.path), b"corrupt").unwrap();
        let error = preflight_revision(
            &document,
            &binding,
            &limits,
            preflight.minimum_load_peak_bytes - 1,
        )
        .unwrap_err();
        assert_eq!(error.code, "edit_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_bytes"));
        assert_eq!(error.exit_code, 2);
    }

    #[test]
    fn pre_cancelled_preflights_refuse_before_opening_missing_intent_source() {
        let dir = Directory::new();
        let document = dir.document();
        let brief = dir.0.join("brief.json");
        fs::write(
            &brief,
            br#"{"schema":"3dp/brief/1","interfaces":[],"requirements":[]}"#,
        )
        .unwrap();
        let status = store::create_document_with_intent(
            &document,
            Path::new("source.stl"),
            b"preserved source bytes",
            "stl",
            &fixture(),
            &[IntentInput {
                kind: IntentKind::Brief,
                path: &brief,
            }],
            &IntentLimits::default(),
        )
        .unwrap();
        let binding = ModelBinding::from_status(&status).unwrap();
        let (_, record) = store::read_records(&document, None, &ImportLimits::default()).unwrap();
        fs::remove_file(document.join(&record.intent_sources[0].artifact.path)).unwrap();
        let mut cancelled = IntentLimits::default();
        cancelled.cancellation = Some(Arc::new(AtomicBool::new(true)));
        for result in [
            preflight_parent_with_intent_limits(
                &document,
                &binding,
                &ImportLimits::default(),
                64 * 1024 * 1024,
                &cancelled,
            )
            .map(|_| ()),
            preflight_revision_with_intent_limits(
                &document,
                &binding,
                &ImportLimits::default(),
                64 * 1024 * 1024,
                &cancelled,
            )
            .map(|_| ()),
        ] {
            let error = result.unwrap_err();
            assert_eq!(error.code, "intent_cancelled");
            assert_eq!(error.exit_code, 130);
        }
    }

    #[test]
    fn phase_reserves_charge_derived_record_then_trace_after_geometry_release() {
        let dir = Directory::new();
        let document = dir.document();
        let original = fixture();
        let status = store::create_document(
            &document,
            Path::new("source.stl"),
            b"source",
            "stl",
            &original,
        )
        .unwrap();
        let binding = ModelBinding::from_status(&status).unwrap();
        let parent = preflight_parent(
            &document,
            &binding,
            &ImportLimits::default(),
            64 * 1024 * 1024,
        )
        .unwrap();
        let request = json!({"schema":"3dp/model-edit-request/1","request_id":"r","operations":[{"id":"one"}]});
        let effects =
            json!({"operations":[{"id":"one","source_faces":1,"effect":{"moved_vertices":3}}]});
        let request = json_reserve(&request, 1_048_576).unwrap();
        let effects = json_reserve(&effects, 1_048_576).unwrap();
        let derived = derived_record_reserve(&parent, &original, &[]).unwrap();
        let (_, record) = store::read_records(&document, None, &ImportLimits::default()).unwrap();
        let trace = trace_publication_reserve(&parent, &record, &[], request, effects).unwrap();
        // A real typed relation over this analytic parent adds decoder arrays and
        // its 64 KiB read scratch, even though its JSON metadata remains small.
        use super::super::lineage::{Ancestor, CsrLineage, FaceClass, LineageMethod, SourceMesh};
        use super::super::lineage_store::{self, LineageStoreLimits};
        let mesh = &record.meshes[0];
        let relation = CsrLineage {
            source_table: vec![SourceMesh {
                object: 0,
                mesh: 0,
                revision: binding.clone(),
                positions_sha256: mesh.positions.sha256.clone(),
                triangles_sha256: mesh.triangles.sha256.clone(),
                corner_normals_sha256: mesh.corner_normals.as_ref().map(|r| r.sha256.clone()),
                corner_uv0_sha256: mesh.corner_uv0.as_ref().map(|r| r.sha256.clone()),
                corner_colours_sha256: mesh.corner_colours.as_ref().map(|r| r.sha256.clone()),
                face_materials_sha256: mesh.face_materials.sha256.clone(),
            }],
            methods: vec![LineageMethod::ExactCut],
            child_object_offsets: vec![0, 1],
            offsets: vec![0, 1],
            entries: vec![Ancestor {
                source_mesh: 0,
                face: 0,
                method: 0,
            }],
            classes: vec![FaceClass::Unchanged],
            corner_traces: vec![],
            projection: vec![],
        };
        let stored = lineage_store::write_lineage(
            &document,
            &binding,
            &record,
            &relation,
            &LineageStoreLimits::default(),
        )
        .unwrap();
        let mut with_lineage = record.clone();
        with_lineage.lineage = Some(stored);
        let trace_with_lineage =
            trace_publication_reserve(&parent, &with_lineage, &[], request, effects).unwrap();
        assert!(trace_with_lineage >= trace + 64 * 1024);
        assert_eq!(
            require_room(derived, trace_with_lineage, derived + trace)
                .unwrap_err()
                .field
                .as_deref(),
            Some("max_bytes")
        );
        assert!(derived >= 3 * parent.revision_metadata_peak_bytes);
        assert!(trace > request.peak_bytes + effects.peak_bytes);
        let occupied = parent.minimum_edit_peak_bytes;
        assert_eq!(
            require_room(occupied, derived, occupied + derived - 1)
                .unwrap_err()
                .field
                .as_deref(),
            Some("max_bytes")
        );
        assert_eq!(
            require_room(occupied, derived, occupied + derived).unwrap(),
            occupied + derived
        );
    }
}
