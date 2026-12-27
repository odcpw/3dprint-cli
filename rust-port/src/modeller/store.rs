//! Immutable initial publication and bounded reopening of native model documents.
//! A sibling staging directory is fsynced and renamed with NOREPLACE. Semantic
//! revisions publish a complete immutable record before atomically moving the head.
use super::document::*;
use super::import::validate_asset;
use super::intent::IntentLimits;
use super::intent_store::{self, IntentInput};
use super::mesh::{ImportLimits, Mesh, ModelAsset, ModelError, ModelResult, Texture};
use super::observation::ModelBinding;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};

/// Preserve the supplied bytes (never a re-encoding) and publish one complete
/// initial revision. `source` is provenance only; the caller owns source parsing.
pub fn create_document(
    document: &Path,
    source: &Path,
    bytes: &[u8],
    format: &str,
    asset: &ModelAsset,
) -> ModelResult<Value> {
    create_document_with_intent(
        document,
        source,
        bytes,
        format,
        asset,
        &[],
        &IntentLimits::default(),
    )
}

/// Publish immutable original brief/recipe bytes in the same no-replace stage
/// as the initial geometry revision. Intent input paths are read once and the
/// saved inventory is reopened from disk before the document becomes visible.
pub fn create_document_with_intent(
    document: &Path,
    source: &Path,
    bytes: &[u8],
    format: &str,
    asset: &ModelAsset,
    intents: &[IntentInput<'_>],
    limits: &IntentLimits,
) -> ModelResult<Value> {
    let intent_guard = intent_store::Guard::new(limits)?;
    let name = document
        .file_name()
        .ok_or_else(|| input_error("Document must name a new directory."))?;
    let parent = document
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent).map_err(|e| io_error(parent, e))?;
    let destination = parent.join(name);
    match fs::symlink_metadata(&destination) {
        Ok(_) => return Err(collision(&destination)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_error(&destination, e)),
    }
    validate_asset(asset, &unbounded_limits())?;
    if !matches!(format, "stl" | "glb") {
        return Err(input_error(
            "Initial document source format must be stl or glb.",
        ));
    }
    if asset
        .meshes
        .iter()
        .any(|mesh| mesh.face_materials.contains(&Some(NO_MATERIAL)))
    {
        return Err(input_error(
            "Material index u32::MAX is reserved for unassigned faces.",
        ));
    }
    let stage = StagingDirectory::new(&parent)?;
    let intent_sources =
        intent_store::preserve_initial_with_guard(&stage.path, intents, &intent_guard)?;
    let (manifest, record) =
        write_initial_document(&stage.path, source, bytes, format, asset, intent_sources)?;
    // Reopen persisted records, rather than accepting the in-memory serialization.
    // This does not reapply import transforms or perform topology repair.
    let reopened = load_document_with_status_with_intent_limits(
        &stage.path,
        None,
        &unbounded_limits(),
        &intent_guard.parser_limits()?,
    )?
    .0;
    if &reopened != asset {
        return Err(invalid_document(
            "The stored asset did not reopen equal to the imported asset.",
        ));
    }
    drop(reopened);
    sync_directory(&stage.path.join("blobs"))?;
    sync_directory(&stage.path.join("revisions").join(INITIAL_REVISION))?;
    sync_directory(&stage.path.join("revisions"))?;
    sync_directory(&stage.path)?;
    publish_initial_stage(&stage.path, &destination, &intent_guard)?;
    // The accepted directory is already visible if this final flush fails. Do
    // not undo or overwrite it; report the uncertain durability explicitly.
    sync_directory(&parent).map_err(|e| {
        let mut error = ModelError::new("model_publication_durability", format!(
            "{} was published, but its parent directory could not be synced: {e}", destination.display()), 4);
        error.hint = "Inspect the published document with model status before retrying; it will not be overwritten.".into();
        error
    })?;
    Ok(status_value(document, &manifest, &record))
}

fn publish_initial_stage(
    stage: &Path,
    destination: &Path,
    intent_guard: &intent_store::Guard<'_>,
) -> ModelResult<()> {
    intent_guard.check()?;
    crate::evidence::publish_no_replace(stage, destination).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            collision(destination)
        } else {
            io_error(destination, e)
        }
    })
}

pub fn load_document(
    document: &Path,
    revision: Option<&str>,
    limits: &ImportLimits,
) -> ModelResult<ModelAsset> {
    load_document_with_status(document, revision, limits).map(|(asset, _)| asset)
}

/// Decode once and return the identity from that same verified manifest. An
/// observation need not perform separate status passes to bind its asset.
pub fn load_document_with_status(
    document: &Path,
    revision: Option<&str>,
    limits: &ImportLimits,
) -> ModelResult<(ModelAsset, Value)> {
    load_document_with_status_with_intent_limits(
        document,
        revision,
        limits,
        &IntentLimits::default(),
    )
}

pub(crate) fn load_document_with_status_with_intent_limits(
    document: &Path,
    revision: Option<&str>,
    limits: &ImportLimits,
    intent_limits: &IntentLimits,
) -> ModelResult<(ModelAsset, Value)> {
    let (manifest, record) =
        read_records_with_intent_limits(document, revision, limits, intent_limits)?;
    verify_blob(document, &record.source.blob)?;
    let mut meshes = Vec::with_capacity(record.meshes.len());
    for mesh in &record.meshes {
        let positions = read_f64::<3>(document, &mesh.positions)?;
        let triangles = read_u32::<3>(document, &mesh.triangles)?;
        let corner_normals = mesh
            .corner_normals
            .as_ref()
            .map(|r| read_f64::<3>(document, r))
            .transpose()?;
        let corner_uv0 = mesh
            .corner_uv0
            .as_ref()
            .map(|r| read_f64::<2>(document, r))
            .transpose()?;
        let corner_colours = mesh
            .corner_colours
            .as_ref()
            .map(|r| read_f64::<4>(document, r))
            .transpose()?;
        let mut face_materials = reserved_vec(mesh.face_materials.count)?;
        visit_blob(document, &mesh.face_materials, 4, |chunk| {
            for bytes in chunk.chunks_exact(4) {
                let index = u32::from_le_bytes(bytes.try_into().expect("four-byte chunk"));
                face_materials.push((index != NO_MATERIAL).then_some(index));
            }
        })?;
        meshes.push(Mesh {
            id: mesh.id.clone(),
            positions,
            triangles,
            corner_normals,
            corner_uv0,
            corner_colours,
            face_materials,
        });
    }
    let mut textures = Vec::with_capacity(record.textures.len());
    for texture in &record.textures {
        let mut bytes = reserved_vec(texture.blob.byte_length)?;
        visit_blob(document, &texture.blob, 1, |chunk| {
            bytes.extend_from_slice(chunk)
        })?;
        textures.push(Texture {
            name: texture.name.clone(),
            mime_type: texture.mime_type.clone(),
            bytes,
        });
    }
    let summary = status_value(document, &manifest, &record);
    let asset = ModelAsset {
        meshes,
        objects: record.objects,
        materials: record.materials,
        textures,
        source_to_mm_z_up: record.source_to_mm_z_up,
        normalization: record.normalization,
        diagnostics: record.diagnostics,
    };
    validate_asset(&asset, limits).map_err(|mut error| {
        // Counts, encoded bytes, numeric buffers and expanded instance work have
        // already passed the manifest preflight. The shared validator also
        // charges owned strings/material metadata to the decoded-byte budget.
        if error.code == "import_budget_exceeded" {
            error.field = Some("max_decoded_bytes".into());
            error.message = format!(
                "Stored asset validation: {}. Repeat model observe with --max-decoded-bytes raised above the requested {}.",
                error.message, limits.max_decoded_bytes
            );
            error.hint = "Repeat model observe for the same document/revision with --max-decoded-bytes at least the reported requirement, retaining any other explicit budget flags.".into();
        }
        error
    })?;
    Ok((asset, summary))
}

/// Hashes every referenced file without allocating geometry. The result has a
/// fixed-size shape: inventories and diagnostics are counts, not unbounded arrays.
pub fn status(document: &Path) -> ModelResult<Value> {
    status_revision(document, None)
}

/// Resolve and verify a particular immutable revision before an observation is
/// bound to its returned handle and manifest digest.
pub fn status_revision(document: &Path, revision: Option<&str>) -> ModelResult<Value> {
    let (manifest, record) = read_records(document, revision, &unbounded_limits())?;
    let mut checked = BTreeSet::new();
    for reference in buffer_refs(&record) {
        if checked.insert(reference.sha256.as_str()) {
            verify_blob(document, reference)?;
        }
    }
    Ok(status_value(document, &manifest, &record))
}

/// Selection and semantic revision writers share this one nonblocking lock.
/// Refuse pre-existing symlinks before JobLock opens its lock file.
pub(crate) fn acquire_model_lock(document: &Path) -> ModelResult<crate::evidence::JobLock> {
    let root = fs::symlink_metadata(document).map_err(|e| io_error(document, e))?;
    if !root.is_dir() || root.file_type().is_symlink() {
        return Err(invalid_document("Document root must be a real directory."));
    }
    let lock_path = document.join(".model.lock");
    match fs::symlink_metadata(&lock_path) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(invalid_document(
                "Document lock must be a regular file, not a symlink.",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_error(&lock_path, e)),
    }
    let lock = crate::evidence::JobLock::acquire_named(document, ".model.lock").map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            ModelError::new(
                "model_document_locked",
                "Another model document writer holds the lock.",
                5,
            )
        } else {
            io_error(&lock_path, e)
        }
    })?;
    let meta = fs::symlink_metadata(&lock_path).map_err(|e| io_error(&lock_path, e))?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(invalid_document(
            "Document lock changed into a symlink or nonfile.",
        ));
    }
    Ok(lock)
}

/// Publish exactly one new metadata-only revision. Its source/geometry/attribute
/// inventory and all prior feature declarations must remain byte-for-byte equal.
/// The immutable record is durable before model.json is replaced as the final step.
pub(crate) fn publish_metadata_revision(
    document: &Path,
    expected_parent: &ModelBinding,
    update: impl FnOnce(&DocumentManifest, &RevisionRecord) -> ModelResult<RevisionRecord>,
    before_head: impl FnOnce() -> ModelResult<()>,
) -> ModelResult<ModelBinding> {
    publish_metadata_change(document, expected_parent, None, update, before_head)
}

/// Publish exactly one metadata-only revision that revises ONE existing feature declaration
/// (same ID, same position) and at most that feature's stored state. Every other declaration,
/// every other state and the whole source/geometry/attribute inventory stay byte-for-byte.
pub(crate) fn publish_feature_revision(
    document: &Path,
    expected_parent: &ModelBinding,
    feature_id: &str,
    update: impl FnOnce(&DocumentManifest, &RevisionRecord) -> ModelResult<RevisionRecord>,
    before_head: impl FnOnce() -> ModelResult<()>,
) -> ModelResult<ModelBinding> {
    publish_metadata_change(document, expected_parent, Some(feature_id), update, before_head)
}

fn publish_metadata_change(
    document: &Path,
    expected_parent: &ModelBinding,
    revised: Option<&str>,
    update: impl FnOnce(&DocumentManifest, &RevisionRecord) -> ModelResult<RevisionRecord>,
    before_head: impl FnOnce() -> ModelResult<()>,
) -> ModelResult<ModelBinding> {
    let _lock = acquire_model_lock(document)?;
    let (mut manifest, parent) = read_records(document, None, &unbounded_limits())?;
    let actual = ModelBinding {
        document_id: manifest.document_id.clone(),
        revision: parent.revision.clone(),
        revision_sha256: manifest.revisions[&parent.revision].sha256.clone(),
    };
    if &actual != expected_parent {
        return Err(ModelError::new(
            "model_parent_conflict",
            "Document head differs from expected_parent.",
            5,
        ));
    }
    // Metadata equality alone is insufficient if a referenced shared buffer was
    // tampered with before this declaration.
    let mut checked = BTreeSet::new();
    for reference in buffer_refs(&parent) {
        if checked.insert(reference.sha256.as_str()) {
            verify_blob(document, reference)?;
        }
    }
    let mut next = update(&manifest, &parent)?;
    intent_store::ensure_intent_carried(&parent, &next)?;
    // A feature declaration is a semantic step, not another execution of the
    // parent's geometry request.
    next.edit = None;
    let encode = |f: &[crate::modeller::feature::FeatureDeclaration]| {
        serde_json::to_vec(f)
            .map_err(|e| invalid_document(format!("Cannot encode existing features: {e}")))
    };
    match revised {
        None => {
            if next.features.len() != parent.features.len() + 1 {
                return Err(input_error(
                    "Metadata revision must append exactly one feature.",
                ));
            }
            if encode(&next.features[..parent.features.len()])? != encode(&parent.features)? {
                return Err(input_error(
                    "Existing feature declarations cannot be changed by metadata publication.",
                ));
            }
        }
        Some(id) => {
            let index = parent.features.iter().position(|f| f.id == id);
            let Some(index) = index else {
                return Err(input_error("Revised feature does not exist in the parent."));
            };
            if next.features.len() != parent.features.len()
                || next.features[index].id != id
                || encode(&next.features[..index])? != encode(&parent.features[..index])?
                || encode(&next.features[index + 1..])? != encode(&parent.features[index + 1..])?
            {
                return Err(input_error(
                    "A feature revision may change only the one named declaration.",
                ));
            }
            let others = |states: &[crate::modeller::feature::FeatureState]| {
                serde_json::to_vec(
                    &states.iter().filter(|s| s.feature_id() != id).collect::<Vec<_>>(),
                )
                .map_err(|e| invalid_document(format!("Cannot encode feature states: {e}")))
            };
            if others(&next.feature_states)? != others(&parent.feature_states)? {
                return Err(input_error(
                    "A feature revision cannot change another feature's state.",
                ));
            }
        }
    }
    let mut unchanged = next.clone();
    if revised.is_some() {
        unchanged.feature_states = parent.feature_states.clone();
    }
    unchanged.features = parent.features.clone();
    unchanged.revision = parent.revision.clone();
    unchanged.parent = parent.parent.clone();
    unchanged.edit = parent.edit.clone();
    if serde_json::to_vec(&unchanged)
        .map_err(|e| invalid_document(format!("Cannot encode proposed revision: {e}")))?
        != serde_json::to_vec(&parent)
            .map_err(|e| invalid_document(format!("Cannot encode parent revision: {e}")))?
    {
        return Err(input_error(
            "Metadata publication cannot change source, geometry, attributes or instances.",
        ));
    }
    let revisions = document.join("revisions");
    let revisions_meta = fs::symlink_metadata(&revisions).map_err(|e| io_error(&revisions, e))?;
    if !revisions_meta.is_dir() || revisions_meta.file_type().is_symlink() {
        return Err(invalid_document(
            "Revision directory must be a real directory.",
        ));
    }
    let mut chosen = None;
    for number in 1..=1_000_000u64 {
        let id = format!("r{number:04}");
        if manifest.revisions.contains_key(&id) {
            continue;
        }
        let path = revisions.join(&id);
        match fs::symlink_metadata(&path) {
            Ok(_) => continue, // orphan evidence is never reused or deleted
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&path).map_err(|e| io_error(&path, e))?;
                chosen = Some((id, path));
                break;
            }
            Err(e) => return Err(io_error(&path, e)),
        }
    }
    let (revision, revision_dir) = chosen.ok_or_else(|| {
        ModelError::new(
            "model_revision_budget_exceeded",
            "No unused revision handle in bounded scan.",
            2,
        )
    })?;
    next.revision = revision.clone();
    next.parent = Some(expected_parent.clone());
    validate_record(&next, &unbounded_limits())?;
    let bytes = manifest_bytes(&next)?;
    let record_path = revision_dir.join("record.json");
    write_new_file(&record_path, &bytes)?;
    sync_directory(&revision_dir)?;
    sync_directory(&revisions)?;
    let reference = RecordRef {
        path: format!("revisions/{revision}/record.json"),
        sha256: digest(&bytes),
        byte_length: bytes.len() as u64,
    };
    manifest
        .revisions
        .insert(revision.clone(), reference.clone());
    manifest.current_revision = revision.clone();
    let head_bytes = manifest_bytes(&manifest)?;
    let pending = document.join(format!(".model-{}.pending", uuid::Uuid::new_v4()));
    write_new_file(&pending, &head_bytes)?;
    before_head()?;
    // Under the document lock this rename is the only head mutation. Failure
    // leaves the old model.json, the immutable record and pending bytes intact.
    fs::rename(&pending, document.join("model.json"))
        .map_err(|e| io_error(&document.join("model.json"), e))?;
    sync_directory(document).map_err(|e| {
        let mut error = ModelError::new(
            "model_publication_durability",
            format!("New head is visible but document directory sync failed: {e}"),
            4,
        );
        error.hint =
            "Inspect model status before retrying; published evidence is never removed.".into();
        error
    })?;
    Ok(ModelBinding {
        document_id: manifest.document_id,
        revision,
        revision_sha256: reference.sha256,
    })
}

fn status_value(document: &Path, manifest: &DocumentManifest, record: &RevisionRecord) -> Value {
    json!({
        "document": document.to_string_lossy(), "document_id": manifest.document_id,
        "revision": record.revision,
        "revision_sha256": manifest.revisions[&record.revision].sha256,
        "revision_count": manifest.revisions.len(), "counts": record.counts,
        "source": { "format": record.source.format, "sha256": record.source.blob.sha256,
            "byte_length": record.source.blob.byte_length, "path": record.source.blob.path },
        "diagnostic_count": record.diagnostics.len(), "integrity": "verified",
        "integrity_scope": "revision, source, geometry, attribute, texture and optional lineage blobs verified; lineage metadata shape is checked, not geometric correspondence; original intent inventory and file hashes verified without source-tree parsing; referenced selection membership and optional highlight are verified on resolution",
        "feature_count": record.features.len(),
        "protected_feature_count": record.features.iter().filter(|feature| feature.protect).count(),
        "intent": if record.intent_sources.is_empty() { "missing" } else { "bound" },
        "intent_source_count": record.intent_sources.len(),
        "geometry_checks": "unchecked", "manufacturing_checks": "unchecked"
    })
}

struct StagingDirectory {
    path: PathBuf,
}

impl StagingDirectory {
    fn new(parent: &Path) -> ModelResult<Self> {
        let path = parent.join(format!(".fmodeller-{}.pending", uuid::Uuid::new_v4()));
        fs::create_dir(&path).map_err(|e| io_error(&path, e))?;
        Ok(Self { path })
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        // Own only the unique staging directory. After successful rename it no
        // longer exists; an error here never removes the published destination.
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_initial_document(
    root: &Path,
    source: &Path,
    bytes: &[u8],
    format: &str,
    asset: &ModelAsset,
    intent_sources: Vec<super::intent::IntentSource>,
) -> ModelResult<(DocumentManifest, RevisionRecord)> {
    for path in [
        root.join("blobs"),
        root.join("revisions"),
        root.join("revisions").join(INITIAL_REVISION),
    ] {
        fs::create_dir(&path).map_err(|e| io_error(&path, e))?;
    }
    let source = SourceRecord {
        original_path: source.to_string_lossy().into_owned(),
        format: format.into(),
        blob: put_bytes(root, BufferKind::Source, bytes)?,
    };
    #[cfg(test)]
    tests::interrupt_after_source(root);
    let mut meshes = Vec::with_capacity(asset.meshes.len());
    for mesh in &asset.meshes {
        meshes.push(MeshRecord {
            id: mesh.id.clone(),
            positions: put_f64(root, BufferKind::Positions, &mesh.positions)?,
            triangles: put_u32(root, BufferKind::Triangles, &mesh.triangles)?,
            corner_normals: mesh
                .corner_normals
                .as_ref()
                .map(|v| put_f64(root, BufferKind::CornerNormals, v))
                .transpose()?,
            corner_uv0: mesh
                .corner_uv0
                .as_ref()
                .map(|v| put_f64(root, BufferKind::CornerUv0, v))
                .transpose()?,
            corner_colours: mesh
                .corner_colours
                .as_ref()
                .map(|v| put_f64(root, BufferKind::CornerColours, v))
                .transpose()?,
            face_materials: put_blob(
                root,
                BufferKind::FaceMaterials,
                ComponentType::U32,
                1,
                mesh.face_materials.len() as u64,
                |writer| {
                    let mut bytes = Vec::with_capacity(16 * 1024);
                    for chunk in mesh.face_materials.chunks(4096) {
                        bytes.clear();
                        for index in chunk {
                            bytes.extend_from_slice(&index.unwrap_or(NO_MATERIAL).to_le_bytes());
                        }
                        writer.write_all(&bytes)?;
                    }
                    Ok(())
                },
            )?,
        });
    }
    let mut textures = Vec::with_capacity(asset.textures.len());
    for texture in &asset.textures {
        textures.push(TextureRecord {
            name: texture.name.clone(),
            mime_type: texture.mime_type.clone(),
            blob: put_bytes(root, BufferKind::Texture, &texture.bytes)?,
        });
    }
    let document_id = uuid::Uuid::new_v4().to_string();
    let mut record = RevisionRecord {
        intent_sources,
        schema: REVISION_SCHEMA.into(),
        document_id: document_id.clone(),
        revision: INITIAL_REVISION.into(),
        parent: None,
        features: Vec::new(),
        feature_states: Vec::new(),
        edit: None,
        lineage: None,
        source,
        counts: AssetCounts {
            meshes: 0,
            vertices: 0,
            triangles: 0,
            objects: 0,
            materials: 0,
            textures: 0,
            texture_bytes: 0,
        },
        meshes,
        objects: asset.objects.clone(),
        materials: asset.materials.clone(),
        textures,
        source_to_mm_z_up: asset.source_to_mm_z_up,
        normalization: asset.normalization,
        diagnostics: asset.diagnostics.clone(),
    };
    record.counts = counts(&record)?;
    validate_record(&record, &unbounded_limits())?;
    let bytes = manifest_bytes(&record)?;
    let path = format!("revisions/{INITIAL_REVISION}/record.json");
    write_new_file(&root.join(&path), &bytes)?;
    let reference = RecordRef {
        path,
        sha256: digest(&bytes),
        byte_length: bytes.len() as u64,
    };
    let manifest = DocumentManifest {
        schema: DOCUMENT_SCHEMA.into(),
        document_id,
        current_revision: INITIAL_REVISION.into(),
        revisions: BTreeMap::from([(INITIAL_REVISION.into(), reference)]),
        request_outcomes: BTreeMap::new(),
    };
    // Write the head last. No partially populated staging directory has a head.
    write_new_file(&root.join("model.json"), &manifest_bytes(&manifest)?)?;
    Ok((manifest, record))
}

struct CappedManifest {
    bytes: Vec<u8>,
    max: usize,
    exceeded: bool,
    allocation_failed: bool,
}
impl Write for CappedManifest {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        if self
            .bytes
            .len()
            .checked_add(chunk.len())
            .is_none_or(|n| n > self.max)
        {
            self.exceeded = true;
            return Err(io::Error::other("model manifest byte budget exceeded"));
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
                return Err(io::Error::other("model manifest allocation failed"));
            }
        }
        self.bytes.extend_from_slice(chunk);
        Ok(chunk.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub(crate) fn manifest_bytes(value: &impl Serialize) -> ModelResult<Vec<u8>> {
    let mut writer = CappedManifest {
        bytes: Vec::new(),
        max: usize::try_from(MAX_MANIFEST_BYTES).unwrap_or(usize::MAX),
        exceeded: false,
        allocation_failed: false,
    };
    let encoded = serde_json::to_writer(&mut writer, value);
    if writer.exceeded {
        return Err(invalid_document(format!(
            "Manifest exceeds the native format's {MAX_MANIFEST_BYTES}-byte metadata cap."
        )));
    }
    if writer.allocation_failed {
        return Err(allocation_error("Cannot allocate bounded manifest."));
    }
    encoded.map_err(|e| invalid_document(format!("Cannot encode manifest: {e}")))?;
    Ok(writer.bytes)
}

pub(crate) fn write_new_file(path: &Path, bytes: &[u8]) -> ModelResult<()> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| io_error(path, e))
}

struct DigestWriter {
    writer: BufWriter<File>,
    hash: Sha256,
    length: u64,
}

impl Write for DigestWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let size = self.writer.write(bytes)?;
        self.length = self
            .length
            .checked_add(size as u64)
            .ok_or_else(|| io::Error::other("Blob length overflow"))?;
        self.hash.update(&bytes[..size]);
        Ok(size)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

pub(crate) fn put_blob(
    root: &Path,
    kind: BufferKind,
    component_type: ComponentType,
    arity: u32,
    count: u64,
    encode: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> ModelResult<BufferRef> {
    let temporary = root
        .join("blobs")
        .join(format!(".{}.pending", uuid::Uuid::new_v4()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| io_error(&temporary, e))?;
    let mut writer = DigestWriter {
        writer: BufWriter::with_capacity(64 * 1024, file),
        hash: Sha256::new(),
        length: 0,
    };
    encode(&mut writer)
        .and_then(|()| writer.flush())
        .and_then(|()| writer.writer.get_ref().sync_all())
        .map_err(|e| io_error(&temporary, e))?;
    let DigestWriter {
        writer,
        hash,
        length,
    } = writer;
    drop(writer);
    let sha256 = crate::evidence::hex_lower(&hash.finalize());
    let reference = BufferRef {
        path: format!("blobs/{sha256}"),
        sha256,
        byte_length: length,
        count,
        component_type,
        arity,
        kind,
    };
    reference.validate(kind, component_type, arity)?;
    let destination = root.join(&reference.path);
    match crate::evidence::publish_no_replace(&temporary, &destination) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            verify_blob(root, &reference)?;
            fs::remove_file(&temporary).map_err(|e| io_error(&temporary, e))?;
        }
        Err(e) => return Err(io_error(&destination, e)),
    }
    Ok(reference)
}

fn put_bytes(root: &Path, kind: BufferKind, bytes: &[u8]) -> ModelResult<BufferRef> {
    put_blob(
        root,
        kind,
        ComponentType::U8,
        1,
        bytes.len() as u64,
        |writer| writer.write_all(bytes),
    )
}

pub(crate) fn put_f64<const N: usize>(
    root: &Path,
    kind: BufferKind,
    values: &[[f64; N]],
) -> ModelResult<BufferRef> {
    put_f64_checked(root, kind, values, || Ok(()))
}

pub(crate) fn put_f64_checked<const N: usize>(
    root: &Path,
    kind: BufferKind,
    values: &[[f64; N]],
    mut check: impl FnMut() -> ModelResult<()>,
) -> ModelResult<BufferRef> {
    check()?;
    let mut stopped = None;
    let result = put_blob(
        root,
        kind,
        ComponentType::F64,
        N as u32,
        values.len() as u64,
        |writer| {
            let mut bytes = Vec::with_capacity(4096 * N * 8);
            for chunk in values.chunks(4096) {
                if let Err(error) = check() {
                    stopped = Some(error);
                    return Err(io::Error::other("numeric buffer write stopped"));
                }
                bytes.clear();
                for tuple in chunk {
                    for value in tuple {
                        bytes.extend_from_slice(&value.to_le_bytes());
                    }
                }
                writer.write_all(&bytes)?;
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

pub(crate) fn put_u32<const N: usize>(
    root: &Path,
    kind: BufferKind,
    values: &[[u32; N]],
) -> ModelResult<BufferRef> {
    put_u32_checked(root, kind, values, || Ok(()))
}

pub(crate) fn put_u32_checked<const N: usize>(
    root: &Path,
    kind: BufferKind,
    values: &[[u32; N]],
    mut check: impl FnMut() -> ModelResult<()>,
) -> ModelResult<BufferRef> {
    check()?;
    let mut stopped = None;
    let result = put_blob(
        root,
        kind,
        ComponentType::U32,
        N as u32,
        values.len() as u64,
        |writer| {
            let mut bytes = Vec::with_capacity(4096 * N * 4);
            for chunk in values.chunks(4096) {
                if let Err(error) = check() {
                    stopped = Some(error);
                    return Err(io::Error::other("numeric buffer write stopped"));
                }
                bytes.clear();
                for tuple in chunk {
                    for value in tuple {
                        bytes.extend_from_slice(&value.to_le_bytes());
                    }
                }
                writer.write_all(&bytes)?;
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

/// Only the initial intent identity is needed for immutable carry. Ignored
/// geometry fields are skipped by serde rather than decoded into a second
/// RevisionRecord alongside the current revision.
#[derive(serde::Deserialize)]
struct InitialIntentInventory {
    schema: String,
    document_id: String,
    revision: String,
    #[serde(default)]
    parent: Option<ModelBinding>,
    #[serde(default)]
    intent_sources: Vec<super::intent::IntentSource>,
}

pub(crate) fn read_records(
    document: &Path,
    revision: Option<&str>,
    limits: &ImportLimits,
) -> ModelResult<(DocumentManifest, RevisionRecord)> {
    read_records_with_intent_limits(document, revision, limits, &IntentLimits::default())
}

/// Transaction callers pass their remaining deadline and cancellation through
/// the source-hash stream while they hold the publication lock. The caller
/// admits the fixed 64 KiB scratch and initial record metadata separately.
pub(crate) fn read_records_with_intent_limits(
    document: &Path,
    revision: Option<&str>,
    limits: &ImportLimits,
    intent_limits: &IntentLimits,
) -> ModelResult<(DocumentManifest, RevisionRecord)> {
    let intent_guard = intent_store::Guard::new(intent_limits)?;
    let manifest: DocumentManifest = read_manifest(document, "model.json", None)?;
    if manifest.schema != DOCUMENT_SCHEMA
        || !uuid::Uuid::parse_str(&manifest.document_id)
            .is_ok_and(|id| id.to_string() == manifest.document_id)
        || !manifest.revisions.contains_key(&manifest.current_revision)
    {
        return Err(invalid_document(
            "Invalid document schema, identity or current revision.",
        ));
    }
    for (handle, reference) in &manifest.revisions {
        reference.validate(handle)?;
    }
    super::transaction_store::validate_outcomes(&manifest)?;
    let revision = revision.unwrap_or(&manifest.current_revision);
    if !valid_revision(revision) {
        return Err(revision_error(
            "Revision must be a document-local handle such as r0001.",
        ));
    }
    let reference = manifest
        .revisions
        .get(revision)
        .ok_or_else(|| revision_error(format!("Document has no revision {revision}.")))?;
    let record: RevisionRecord = read_manifest(document, &reference.path, Some(reference))?;
    if record.schema != REVISION_SCHEMA
        || record.document_id != manifest.document_id
        || record.revision != revision
    {
        return Err(invalid_document(
            "Revision schema, identity or handle disagrees with model.json.",
        ));
    }
    if let Some(parent) = &record.parent {
        if parent.document_id != manifest.document_id
            || manifest
                .revisions
                .get(&parent.revision)
                .is_none_or(|reference| reference.sha256 != parent.revision_sha256)
            || parent.revision == record.revision
        {
            return Err(invalid_document(
                "Revision parent binding is missing or changed.",
            ));
        }
    }
    validate_record(&record, limits)?;
    if let Some(lineage) = &record.lineage {
        if lineage.parent.revision == record.revision
            || manifest
                .revisions
                .get(&lineage.parent.revision)
                .is_none_or(|reference| reference.sha256 != lineage.parent.revision_sha256)
        {
            return Err(invalid_document(
                "Lineage source revision is missing, self-referential or changed.",
            ));
        }
    }
    if record.revision != INITIAL_REVISION {
        let initial_ref = manifest.revisions.get(INITIAL_REVISION).ok_or_else(|| {
            invalid_document("Document has no initial revision to bind intent inventory.")
        })?;
        let initial: InitialIntentInventory =
            read_manifest(document, &initial_ref.path, Some(initial_ref))?;
        if initial.schema != REVISION_SCHEMA
            || initial.document_id != manifest.document_id
            || initial.revision != INITIAL_REVISION
            || initial.parent.is_some()
        {
            return Err(invalid_document(
                "Initial revision identity or ancestry changed.",
            ));
        }
        if initial.intent_sources != record.intent_sources {
            return Err(ModelError::new(
                "intent_lost",
                "Revision changed the immutable initial intent inventory.",
                1,
            ));
        }
    }
    intent_store::verify_inventory(
        document,
        &record.intent_sources,
        &intent_guard.parser_limits()?,
    )?;
    intent_guard.check()?;
    Ok((manifest, record))
}

fn read_manifest<T: DeserializeOwned>(
    root: &Path,
    relative: &str,
    reference: Option<&RecordRef>,
) -> ModelResult<T> {
    let mut file = open_document_file(root, relative)?;
    let length = file
        .metadata()
        .map_err(|e| io_error(&root.join(relative), e))?
        .len();
    if length == 0 || length > MAX_MANIFEST_BYTES {
        return Err(invalid_document("Empty or oversized manifest."));
    }
    if reference.is_some_and(|r| r.byte_length != length) {
        return Err(changed(relative, "manifest size changed"));
    }
    let size = usize::try_from(length)
        .map_err(|_| invalid_document("Manifest exceeds platform index range."))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| allocation_error("Cannot reserve bounded manifest."))?;
    bytes.resize(size, 0);
    file.read_exact(&mut bytes).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            changed(relative, "manifest shrank during read")
        } else {
            io_error(&root.join(relative), e)
        }
    })?;
    let mut extra = [0u8];
    if file
        .read(&mut extra)
        .map_err(|e| io_error(&root.join(relative), e))?
        != 0
    {
        return Err(changed(relative, "manifest grew during read"));
    }
    if reference.is_some_and(|r| digest(&bytes) != r.sha256) {
        return Err(changed(relative, "manifest hash changed"));
    }
    serde_json::from_slice(&bytes).map_err(|e| invalid_document(format!("Invalid {relative}: {e}")))
}

pub(crate) fn counts(record: &RevisionRecord) -> ModelResult<AssetCounts> {
    let mut counts = AssetCounts {
        meshes: record.meshes.len() as u64,
        vertices: 0,
        triangles: 0,
        objects: record.objects.len() as u64,
        materials: record.materials.len() as u64,
        textures: record.textures.len() as u64,
        texture_bytes: 0,
    };
    for mesh in &record.meshes {
        counts.vertices = checked_add(counts.vertices, mesh.positions.count)?;
        counts.triangles = checked_add(counts.triangles, mesh.triangles.count)?;
    }
    for texture in &record.textures {
        counts.texture_bytes = checked_add(counts.texture_bytes, texture.blob.byte_length)?;
    }
    Ok(counts)
}

pub(crate) fn validate_record(record: &RevisionRecord, limits: &ImportLimits) -> ModelResult<()> {
    intent_store::validate_inventory_shape(&record.intent_sources, &IntentLimits::default())?;
    super::feature::validate_stored_features(record)?;
    super::feature::validate_feature_states(record)?;
    super::transaction_store::validate_trace(record)?;
    record
        .source
        .blob
        .validate(BufferKind::Source, ComponentType::U8, 1)?;
    if !matches!(record.source.format.as_str(), "stl" | "glb") {
        return Err(invalid_document("Unsupported stored source format."));
    }
    let computed = counts(record)?;
    if computed != record.counts {
        return Err(invalid_document(
            "Revision inventory counts disagree with its buffers and tables.",
        ));
    }
    for (field, actual, requested, context) in [
        (
            "max_vertices",
            computed.vertices,
            limits.max_vertices as u64,
            "Stored vertices",
        ),
        (
            "max_triangles",
            computed.triangles,
            limits.max_triangles as u64,
            "Stored triangles",
        ),
        (
            "max_objects",
            computed.objects,
            limits.max_objects as u64,
            "Stored objects",
        ),
        (
            "max_texture_bytes",
            computed.texture_bytes,
            limits.max_texture_bytes,
            "Encoded texture bytes",
        ),
        (
            "max_source_bytes",
            record.source.blob.byte_length,
            limits.max_source_bytes,
            "Preserved source bytes",
        ),
    ] {
        if actual > requested {
            return Err(limit_error(field, actual, requested, context));
        }
    }
    let mut decoded = computed.texture_bytes;
    let mut mesh_ids = BTreeSet::new();
    for mesh in &record.meshes {
        if mesh.id.is_empty() || !mesh_ids.insert(&mesh.id) {
            return Err(invalid_document(
                "Mesh identities must be nonempty and unique.",
            ));
        }
        mesh.positions
            .validate(BufferKind::Positions, ComponentType::F64, 3)?;
        mesh.triangles
            .validate(BufferKind::Triangles, ComponentType::U32, 3)?;
        mesh.face_materials
            .validate(BufferKind::FaceMaterials, ComponentType::U32, 1)?;
        if mesh.positions.count > u64::from(u32::MAX) + 1
            || mesh.face_materials.count != mesh.triangles.count
        {
            return Err(invalid_document(
                "Unsupported vertex index range or incorrect face-material count.",
            ));
        }
        let corners = mesh
            .triangles
            .count
            .checked_mul(3)
            .ok_or_else(|| invalid_document("Corner count overflow."))?;
        for (reference, kind, arity) in [
            (&mesh.corner_normals, BufferKind::CornerNormals, 3),
            (&mesh.corner_uv0, BufferKind::CornerUv0, 2),
            (&mesh.corner_colours, BufferKind::CornerColours, 4),
        ] {
            if let Some(reference) = reference {
                reference.validate(kind, ComponentType::F64, arity)?;
                if reference.count != corners {
                    return Err(invalid_document(
                        "Corner-attribute count does not match the triangles.",
                    ));
                }
                decoded = checked_add(decoded, reference.byte_length)?;
            }
        }
        decoded = checked_add(decoded, mesh.positions.byte_length)?;
        decoded = checked_add(decoded, mesh.triangles.byte_length)?;
        let material_bytes = mesh
            .face_materials
            .count
            .checked_mul(std::mem::size_of::<Option<u32>>() as u64)
            .ok_or_else(|| invalid_document("Material decode size overflow."))?;
        decoded = checked_add(decoded, material_bytes)?;
    }
    for texture in &record.textures {
        texture
            .blob
            .validate(BufferKind::Texture, ComponentType::U8, 1)?;
    }
    if decoded > limits.max_decoded_bytes {
        return Err(limit_error(
            "max_decoded_bytes",
            decoded,
            limits.max_decoded_bytes,
            "Decoded numeric and texture buffers",
        ));
    }
    let finite = |matrix: &super::mesh::Matrix4| {
        matrix.iter().flatten().all(|n| n.is_finite()) && matrix[3] == [0.0, 0.0, 0.0, 1.0]
    };
    if !finite(&record.source_to_mm_z_up) || !finite(&record.normalization) {
        return Err(invalid_document(
            "Source and normalization transforms must be finite and affine.",
        ));
    }
    let mut object_ids = BTreeSet::new();
    let mut world_vertices = 0;
    for object in &record.objects {
        if object.id.is_empty()
            || !object_ids.insert(&object.id)
            || object.mesh >= record.meshes.len()
            || !finite(&object.transform)
        {
            return Err(invalid_document(
                "Invalid object identity, mesh reference or transform.",
            ));
        }
        world_vertices = checked_add(world_vertices, record.meshes[object.mesh].positions.count)?;
    }
    if world_vertices > limits.max_vertices as u64 {
        return Err(limit_error(
            "max_vertices",
            world_vertices,
            limits.max_vertices as u64,
            "Instance-expanded world vertices",
        ));
    }
    if let Some(lineage) = &record.lineage {
        let lineage_limits = super::lineage_store::LineageStoreLimits::default();
        super::lineage_store::validate_shape(lineage, &lineage_limits)?;
        if record.parent.is_none() || lineage.parent.document_id != record.document_id {
            return Err(invalid_document(
                "Lineage must name a source in the same document as a derived revision.",
            ));
        }
        let child_faces = record.objects.iter().try_fold(0_u64, |total, object| {
            checked_add(total, record.meshes[object.mesh].triangles.count)
        })?;
        if lineage.child_objects != record.objects.len() as u64
            || lineage.child_faces != child_faces
        {
            return Err(invalid_document(
                "Lineage child counts disagree with this revision's object instances.",
            ));
        }
        let mut source_keys = BTreeSet::new();
        for source in &lineage.source_table {
            if source.object as usize >= record.objects.len()
                || !source_keys.insert((source.object, source.mesh))
                || !valid_digest(&source.positions_sha256)
                || !valid_digest(&source.triangles_sha256)
                || !valid_digest(&source.face_materials_sha256)
                || [
                    source.corner_normals_sha256.as_deref(),
                    source.corner_uv0_sha256.as_deref(),
                    source.corner_colours_sha256.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|hash| !valid_digest(hash))
            {
                return Err(invalid_document(
                    "Lineage source identity or mesh hash is malformed.",
                ));
            }
        }
        let mut admitted = (lineage.source_table.len() as u64)
            .checked_mul(1024)
            .and_then(|n| n.checked_add(64 * 1024))
            .ok_or_else(|| invalid_document("Lineage source admission overflows."))?;
        for reference in super::lineage_store::buffer_refs(lineage) {
            admitted = checked_add(admitted, reference.byte_length)?;
        }
        if admitted > lineage_limits.max_bytes {
            return Err(limit_error(
                "lineage.max_bytes",
                admitted,
                lineage_limits.max_bytes,
                "Stored lineage decode admission",
            ));
        }
    }
    // A digest can be shared across kinds; its byte length cannot disagree.
    let mut lengths = BTreeMap::new();
    for reference in buffer_refs(record) {
        if lengths
            .insert(&reference.sha256, reference.byte_length)
            .is_some_and(|n| n != reference.byte_length)
        {
            return Err(invalid_document(
                "The same blob hash has inconsistent byte lengths.",
            ));
        }
    }
    Ok(())
}

pub(crate) fn buffer_refs(record: &RevisionRecord) -> Vec<&BufferRef> {
    let mut refs = vec![&record.source.blob];
    for mesh in &record.meshes {
        refs.extend([&mesh.positions, &mesh.triangles, &mesh.face_materials]);
        refs.extend(mesh.corner_normals.iter());
        refs.extend(mesh.corner_uv0.iter());
        refs.extend(mesh.corner_colours.iter());
    }
    refs.extend(record.textures.iter().map(|texture| &texture.blob));
    for state in &record.feature_states {
        if let super::feature::FeatureState::Carried(carried) = state {
            refs.push(&carried.membership);
        }
    }
    if let Some(lineage) = &record.lineage {
        refs.extend(super::lineage_store::buffer_refs(lineage));
    }
    refs
}

/// Reject symlinks and nonregular files, including intermediate document paths.
/// Stored references have already been checked against their exact canonical
/// layout; this second boundary also protects direct internal callers.
pub(crate) fn open_document_file(root: &Path, relative: &str) -> ModelResult<File> {
    let root_meta = fs::symlink_metadata(root).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            ModelError::new(
                "model_document_missing",
                format!("Document directory {} does not exist.", root.display()),
                2,
            )
        } else {
            io_error(root, e)
        }
    })?;
    if !root_meta.is_dir() || root_meta.file_type().is_symlink() {
        return Err(invalid_document("Document root must be a real directory."));
    }
    let components: Vec<_> = Path::new(relative).components().collect();
    if components.is_empty()
        || relative.contains('\\')
        || components
            .iter()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(invalid_document("Nonlocal document reference."));
    }
    let mut path = root.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        path.push(component.as_os_str());
        let meta = fs::symlink_metadata(&path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                changed(relative, "referenced file or directory is missing")
            } else {
                io_error(&path, e)
            }
        })?;
        if meta.file_type().is_symlink()
            || if index + 1 == components.len() {
                !meta.is_file()
            } else {
                !meta.is_dir()
            }
        {
            return Err(invalid_document(format!(
                "{relative} contains a symlink or an unexpected file type."
            )));
        }
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(&path).map_err(|e| io_error(&path, e))?;
    if !file.metadata().map_err(|e| io_error(&path, e))?.is_file() {
        return Err(invalid_document("Referenced blob is not a regular file."));
    }
    Ok(file)
}

/// Reads at most the declared bytes plus an EOF probe. Scratch is at most 64 KiB;
/// the caller reserves decoded arrays only after manifest arithmetic is checked.
pub(crate) fn visit_blob_checked(
    root: &Path,
    reference: &BufferRef,
    stride: usize,
    mut check: impl FnMut() -> ModelResult<()>,
    mut visit: impl FnMut(&[u8]) -> ModelResult<()>,
) -> ModelResult<()> {
    check()?;
    let mut file = open_document_file(root, &reference.path)?;
    if file
        .metadata()
        .map_err(|e| io_error(&root.join(&reference.path), e))?
        .len()
        != reference.byte_length
    {
        return Err(changed(&reference.path, "blob length changed"));
    }
    let mut bytes = vec![0; (64 * 1024 / stride) * stride];
    let mut remaining = reference.byte_length;
    let mut hash = Sha256::new();
    while remaining != 0 {
        check()?;
        let size = remaining.min(bytes.len() as u64) as usize;
        file.read_exact(&mut bytes[..size])
            .map_err(|e| io_error(&root.join(&reference.path), e))?;
        hash.update(&bytes[..size]);
        visit(&bytes[..size])?;
        remaining -= size as u64;
    }
    check()?;
    let mut extra = [0];
    if file
        .read(&mut extra)
        .map_err(|e| io_error(&root.join(&reference.path), e))?
        != 0
    {
        return Err(changed(&reference.path, "blob grew during read"));
    }
    if crate::evidence::hex_lower(&hash.finalize()) != reference.sha256 {
        return Err(changed(&reference.path, "blob hash changed"));
    }
    Ok(())
}

fn visit_blob(
    root: &Path,
    reference: &BufferRef,
    stride: usize,
    mut visit: impl FnMut(&[u8]),
) -> ModelResult<()> {
    visit_blob_checked(
        root,
        reference,
        stride,
        || Ok(()),
        |chunk| {
            visit(chunk);
            Ok(())
        },
    )
}

pub(crate) fn verify_blob(root: &Path, reference: &BufferRef) -> ModelResult<()> {
    visit_blob(root, reference, 1, |_| {})
}

pub(crate) fn verify_blob_checked(
    root: &Path,
    reference: &BufferRef,
    check: impl FnMut() -> ModelResult<()>,
) -> ModelResult<()> {
    visit_blob_checked(root, reference, 1, check, |_| Ok(()))
}

fn reserved_vec<T>(count: u64) -> ModelResult<Vec<T>> {
    let size = usize::try_from(count)
        .map_err(|_| allocation_error("Buffer count exceeds platform address space."))?;
    let mut values = Vec::new();
    values
        .try_reserve_exact(size)
        .map_err(|_| allocation_error("Cannot reserve the requested decoded buffer."))?;
    Ok(values)
}

fn read_f64<const N: usize>(root: &Path, reference: &BufferRef) -> ModelResult<Vec<[f64; N]>> {
    read_f64_checked(root, reference, || Ok(()))
}

pub(crate) fn read_f64_checked<const N: usize>(
    root: &Path,
    reference: &BufferRef,
    mut check: impl FnMut() -> ModelResult<()>,
) -> ModelResult<Vec<[f64; N]>> {
    check()?;
    let mut values = reserved_vec(reference.count)?;
    visit_blob_checked(root, reference, N * 8, check, |chunk| {
        for tuple in chunk.chunks_exact(N * 8) {
            let mut value = [0.0; N];
            for (item, bytes) in value.iter_mut().zip(tuple.chunks_exact(8)) {
                *item = f64::from_le_bytes(bytes.try_into().expect("eight-byte chunk"));
            }
            values.push(value);
        }
        Ok(())
    })?;
    Ok(values)
}

fn read_u32<const N: usize>(root: &Path, reference: &BufferRef) -> ModelResult<Vec<[u32; N]>> {
    read_u32_checked(root, reference, || Ok(()))
}

pub(crate) fn read_u32_checked<const N: usize>(
    root: &Path,
    reference: &BufferRef,
    mut check: impl FnMut() -> ModelResult<()>,
) -> ModelResult<Vec<[u32; N]>> {
    check()?;
    let mut values = reserved_vec(reference.count)?;
    visit_blob_checked(root, reference, N * 4, check, |chunk| {
        for tuple in chunk.chunks_exact(N * 4) {
            let mut value = [0; N];
            for (item, bytes) in value.iter_mut().zip(tuple.chunks_exact(4)) {
                *item = u32::from_le_bytes(bytes.try_into().expect("four-byte chunk"));
            }
            values.push(value);
        }
        Ok(())
    })?;
    Ok(values)
}

pub(crate) fn sync_directory(path: &Path) -> ModelResult<()> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS);
    }
    options
        .open(path)
        .and_then(|file| file.sync_all())
        .map_err(|e| io_error(path, e))
}

fn digest(bytes: &[u8]) -> String {
    crate::evidence::hex_lower(&Sha256::digest(bytes))
}
fn checked_add(a: u64, b: u64) -> ModelResult<u64> {
    a.checked_add(b)
        .ok_or_else(|| invalid_document("Stored count or byte size overflows u64."))
}
pub(crate) fn unbounded_limits() -> ImportLimits {
    ImportLimits {
        max_source_bytes: u64::MAX,
        max_decoded_bytes: u64::MAX,
        max_vertices: usize::MAX,
        max_triangles: usize::MAX,
        max_objects: usize::MAX,
        max_texture_bytes: u64::MAX,
    }
}
fn revision_error(message: impl Into<String>) -> ModelError {
    let mut error = input_error(message);
    error.field = Some("revision".into());
    error.hint = "Use model status to identify the current revision, or select a handle present in model.json with --revision.".into();
    error
}
fn input_error(message: impl Into<String>) -> ModelError {
    ModelError::new("model_store_input", message, 2)
}
fn limit_error(field: &str, actual: u64, requested: u64, context: &str) -> ModelError {
    let flag = format!("--{}", field.replace('_', "-"));
    let mut error = ModelError::new(
        "import_budget_exceeded",
        format!(
            "{context} requires at least {actual}; requested {field} is {requested}. Repeat model observe with {flag} {actual} or a higher bound."
        ),
        2,
    );
    error.field = Some(field.into());
    error.hint = format!(
        "Repeat model observe for the same document/revision with {flag} at least {actual}, retaining any other explicit budget flags."
    );
    error
}
fn allocation_error(message: &str) -> ModelError {
    let mut error = ModelError::new("import_allocation_failed", message, 3);
    error.field = Some("max_decoded_bytes".into());
    error.hint = "Free memory, lower the decode budget or use a host with enough address space; raising an import limit alone cannot create memory.".into();
    error
}
fn collision(path: &Path) -> ModelError {
    let mut error = ModelError::new(
        "model_document_exists",
        format!("{} already exists; it was not changed.", path.display()),
        5,
    );
    error.hint = "Choose a new document directory, or reopen the existing document.".into();
    error
}
fn changed(path: &str, reason: &str) -> ModelError {
    let mut error = ModelError::new("model_artifact_changed", format!("{path}: {reason}."), 5);
    error.hint =
        "Restore the original referenced bytes or reimport the source into a new document.".into();
    error
}
fn io_error(path: &Path, error: io::Error) -> ModelError {
    let code = if error.kind() == io::ErrorKind::Unsupported {
        3
    } else {
        4
    };
    ModelError::new(
        "model_store_io",
        format!("{}: {error}", path.display()),
        code,
    )
}

#[cfg(test)]
mod tests {
    use super::super::mesh::{Diagnostic, IDENTITY, ImportOptions, Material, ModelObject};
    use super::*;

    #[test]
    fn shared_manifest_writer_refuses_at_format_cap() {
        assert_eq!(
            manifest_bytes(&json!({"small":true})).unwrap().as_slice(),
            br#"{"small":true}"#
        );
        let oversized = "x".repeat(MAX_MANIFEST_BYTES as usize);
        assert_eq!(
            manifest_bytes(&oversized).unwrap_err().code,
            "model_document_invalid"
        );
    }

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let root = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-store-tests"));
            let root = root.join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn document(&self) -> PathBuf {
            self.0.join("document")
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            // Retain failed-test artifacts so root can inspect the actual bytes.
            if !std::thread::panicking() {
                let _ = fs::remove_dir_all(&self.0);
            } else {
                eprintln!(
                    "Retained failed modeller store test at {}",
                    self.0.display()
                );
            }
        }
    }

    fn attributed_asset() -> ModelAsset {
        let mut second_transform = IDENTITY;
        second_transform[0][0] = 2.0;
        second_transform[1][1] = 0.5;
        second_transform[0][3] = 123.125;
        let mut normalization = IDENTITY;
        normalization[2][2] = 7.0;
        ModelAsset {
            // An open surface, deliberately not repaired or made watertight.
            meshes: vec![Mesh {
                id: "shared-surface".into(),
                positions: vec![
                    [-0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [1.0, 2.0, 3.0],
                    [0.0, 2.0, 3.0],
                ],
                triangles: vec![[0, 1, 2], [0, 2, 3]],
                corner_normals: Some(vec![[0.0, 0.0, 1.0]; 6]),
                corner_uv0: Some(vec![
                    [0.0, 0.0],
                    [1.0, 0.0],
                    [1.0, 1.0],
                    [0.25, 0.0],
                    [0.75, 1.0],
                    [0.0, 1.0],
                ]),
                corner_colours: Some(vec![[0.125, 0.25, 0.5, 1.0]; 6]),
                face_materials: vec![Some(0), None],
            }],
            objects: vec![
                ModelObject {
                    id: "first".into(),
                    name: "Original instance".into(),
                    mesh: 0,
                    transform: IDENTITY,
                },
                ModelObject {
                    id: "second".into(),
                    name: "Scaled instance".into(),
                    mesh: 0,
                    transform: second_transform,
                },
            ],
            materials: vec![Material {
                name: "Paint".into(),
                definition: json!({
                    "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } }, "extras": { "retained": "yes" }
                }),
            }],
            // Storage treats encoded bytes as opaque; the import integration test
            // below supplies an actual PNG through an actual GLB parser.
            textures: vec![Texture {
                name: "encoded source".into(),
                mime_type: "image/png".into(),
                bytes: vec![137, 80, 78, 71, 0, 255, 17],
            }],
            source_to_mm_z_up: IDENTITY,
            normalization,
            diagnostics: vec![Diagnostic {
                code: "test_open_surface".into(),
                message: "Synthetic open surface; geometry unchecked.".into(),
            }],
        }
    }

    fn create_fixture(root: &TestDirectory) -> (PathBuf, ModelAsset) {
        let document = root.document();
        let asset = attributed_asset();
        create_document(
            &document,
            Path::new("original.glb"),
            b"unaltered source\0\xff",
            "glb",
            &asset,
        )
        .unwrap();
        (document, asset)
    }

    fn record(document: &Path) -> RevisionRecord {
        read_records(document, None, &ImportLimits::default())
            .unwrap()
            .1
    }

    /// For adversarial tests, rewrite the manifest and its actual head hash. This
    /// exercises schema/reference validation past the ordinary hash-mismatch gate.
    fn rewrite_record(document: &Path, edit: impl FnOnce(&mut RevisionRecord)) {
        let mut record = record(document);
        edit(&mut record);
        let bytes = serde_json::to_vec(&record).unwrap();
        fs::write(document.join("revisions/r0001/record.json"), &bytes).unwrap();
        let mut manifest: DocumentManifest =
            serde_json::from_slice(&fs::read(document.join("model.json")).unwrap()).unwrap();
        let reference = manifest.revisions.get_mut(INITIAL_REVISION).unwrap();
        reference.sha256 = digest(&bytes);
        reference.byte_length = bytes.len() as u64;
        fs::write(
            document.join("model.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
    }

    fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn visit(root: &Path, path: &Path, result: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for item in fs::read_dir(path).unwrap() {
                let path = item.unwrap().path();
                if path.is_dir() {
                    visit(root, &path, result);
                } else {
                    result.insert(
                        path.strip_prefix(root).unwrap().into(),
                        fs::read(path).unwrap(),
                    );
                }
            }
        }
        let mut result = BTreeMap::new();
        visit(root, root, &mut result);
        result
    }

    #[test]
    fn attributed_asset_reopens_exactly_and_buffers_are_typed_binary() {
        let root = TestDirectory::new();
        let (document, asset) = create_fixture(&root);
        let (reopened, bound_status) =
            load_document_with_status(&document, Some("r0001"), &ImportLimits::default()).unwrap();
        assert_eq!(reopened, asset);
        assert_eq!(
            bound_status,
            status_revision(&document, Some("r0001")).unwrap()
        );
        assert_eq!(bound_status["revision"], "r0001");
        assert_eq!(
            bound_status["revision_sha256"],
            digest(&fs::read(document.join("revisions/r0001/record.json")).unwrap())
        );
        assert_eq!(reopened.objects[1].transform[0][0], 2.0);
        assert_eq!(reopened.objects[1].mesh, reopened.objects[0].mesh);
        assert_eq!(
            reopened.meshes[0].positions[0][0].to_bits(),
            (-0.0f64).to_bits()
        );
        let record = record(&document);
        assert_eq!(
            fs::read(document.join(&record.source.blob.path)).unwrap(),
            b"unaltered source\0\xff"
        );
        assert_eq!(
            fs::read(document.join(&record.textures[0].blob.path)).unwrap(),
            asset.textures[0].bytes
        );
        let positions = &record.meshes[0].positions;
        assert_eq!(
            (positions.count, positions.arity, positions.byte_length),
            (4, 3, 96)
        );
        let bytes = fs::read(document.join(&positions.path)).unwrap();
        assert_eq!(&bytes[..8], &(-0.0f64).to_le_bytes());
        assert_eq!(&bytes[24..32], &1.0f64.to_le_bytes());
        assert_eq!(positions.sha256, digest(&bytes));
        let materials = fs::read(document.join(&record.meshes[0].face_materials.path)).unwrap();
        assert_eq!(
            materials,
            [0u32.to_le_bytes(), u32::MAX.to_le_bytes()].concat()
        );
        let summary = status(&document).unwrap();
        assert_eq!(summary["counts"]["objects"], 2);
        assert_eq!(summary["counts"]["triangles"], 2);
        assert_eq!(
            summary["source"]["sha256"],
            digest(b"unaltered source\0\xff")
        );
        assert_eq!(summary["integrity"], "verified");
        assert_eq!(summary["geometry_checks"], "unchecked");
        assert_eq!(summary["intent"], "missing");
        assert!(serde_json::to_vec(&summary).unwrap().len() < 2048);
    }

    /// An authored GLB, explicitly synthetic: two open triangles with a UV seam,
    /// per-corner colour, an embedded PNG and two differently scaled instances.
    fn textured_glb() -> (Vec<u8>, Vec<u8>) {
        fn floats<const N: usize>(values: &[[f32; N]]) -> Vec<u8> {
            values
                .iter()
                .flatten()
                .flat_map(|n| n.to_le_bytes())
                .collect()
        }
        fn view(bin: &mut Vec<u8>, views: &mut Vec<Value>, bytes: &[u8]) -> usize {
            while bin.len() % 4 != 0 {
                bin.push(0);
            }
            let id = views.len();
            views.push(json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": bytes.len()}));
            bin.extend_from_slice(bytes);
            id
        }
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[255, 80, 0, 255]).unwrap();
        }
        let mut bin = Vec::new();
        let mut views = Vec::new();
        let positions = view(
            &mut bin,
            &mut views,
            &floats(&[
                [0.0, 0.0, 0.0],
                [0.001, 0.0, 0.0],
                [0.001, 0.002, 0.0],
                [0.0, 0.0, 0.0],
                [0.001, 0.002, 0.0],
                [0.0, 0.002, 0.0],
            ]),
        );
        let normals = view(&mut bin, &mut views, &floats(&[[0.0, 0.0, 1.0]; 6]));
        let uv = view(
            &mut bin,
            &mut views,
            &floats(&[
                [0.0, 0.0],
                [1.0, 0.0],
                [1.0, 1.0],
                [0.25, 0.0],
                [0.75, 1.0],
                [0.0, 1.0],
            ]),
        );
        let colours = view(
            &mut bin,
            &mut views,
            &floats(&[
                [1.0, 0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 0.5],
                [0.0, 0.0, 1.0, 0.5],
                [0.0, 0.0, 1.0, 0.5],
            ]),
        );
        let indices = view(
            &mut bin,
            &mut views,
            &(0u16..6).flat_map(u16::to_le_bytes).collect::<Vec<_>>(),
        );
        let image = view(&mut bin, &mut views, &png_bytes);
        let root = json!({
            "asset": {"version": "2.0"}, "scene": 0, "scenes": [{"nodes": [0, 1]}],
            "nodes": [{"name": "original", "mesh": 0},
                {"name": "scaled", "mesh": 0, "translation": [0.01, 0.0, 0.0], "scale": [1.0, 2.0, 1.0]}],
            "buffers": [{"byteLength": bin.len()}], "bufferViews": views,
            "accessors": [
                {"bufferView": positions, "componentType": 5126, "count": 6, "type": "VEC3", "min": [0,0,0], "max": [0.001,0.002,0]},
                {"bufferView": normals, "componentType": 5126, "count": 6, "type": "VEC3"},
                {"bufferView": uv, "componentType": 5126, "count": 6, "type": "VEC2"},
                {"bufferView": colours, "componentType": 5126, "count": 6, "type": "VEC4"},
                {"bufferView": indices, "componentType": 5123, "count": 6, "type": "SCALAR"}
            ],
            "meshes": [{"name": "seamed open surface", "primitives": [{
                "attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2, "COLOR_0": 3},
                "indices": 4, "material": 0, "mode": 4
            }]}],
            "images": [{"name": "orange pixel", "mimeType": "image/png", "bufferView": image}],
            "textures": [{"source": 0}],
            "materials": [{"name": "textured paint", "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}]
        });
        let mut json = serde_json::to_vec(&root).unwrap();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let mut bytes = Vec::new();
        for n in [
            0x46546c67u32,
            2,
            (12 + 8 + json.len() + 8 + bin.len()) as u32,
            json.len() as u32,
            0x4e4f534a,
        ] {
            bytes.extend_from_slice(&n.to_le_bytes());
        }
        bytes.extend_from_slice(&json);
        bytes.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x004e4942u32.to_le_bytes());
        bytes.extend_from_slice(&bin);
        (bytes, png_bytes)
    }

    #[test]
    fn imported_textured_glb_reopens_without_reapplying_height_or_instance_transforms() {
        let root = TestDirectory::new();
        let source = root.0.join("seam.glb");
        let (glb, png) = textured_glb();
        fs::write(&source, &glb).unwrap();
        let options = ImportOptions {
            height_mm: Some(30.0),
            ..ImportOptions::default()
        };
        let (asset, bytes, format) = super::super::import::load_source(&source, &options).unwrap();
        assert_eq!(format, "glb");
        assert_eq!(bytes, glb);
        assert_eq!(asset.objects.len(), 2);
        assert_eq!(asset.objects[0].mesh, asset.objects[1].mesh);
        assert_eq!(asset.textures[0].bytes, png);
        assert_eq!(asset.meshes[0].corner_uv0.as_ref().unwrap()[3], [0.25, 0.0]);
        assert_eq!(
            asset.meshes[0].corner_colours.as_ref().unwrap()[3],
            [0.0, 0.0, 1.0, 0.5]
        );
        assert_ne!(asset.normalization, IDENTITY);
        create_document(&root.document(), &source, &bytes, &format, &asset).unwrap();
        fs::remove_file(&source).unwrap(); // all needed source data lives in the document
        let reopened = load_document(&root.document(), None, &options.limits).unwrap();
        assert_eq!(reopened, asset);
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        for object in &reopened.objects {
            for p in &reopened.meshes[object.mesh].positions {
                let row = object.transform[2];
                let z = row[0] * p[0] + row[1] * p[1] + row[2] * p[2] + row[3];
                low = low.min(z);
                high = high.max(z);
            }
        }
        assert!(
            (high - low - 30.0).abs() < 1e-10,
            "Height after reopen: {}",
            high - low
        );
        let record = record(&root.document());
        assert_eq!(
            fs::read(root.document().join(record.source.blob.path)).unwrap(),
            glb
        );
        assert_eq!(
            fs::read(root.document().join(&record.textures[0].blob.path)).unwrap(),
            png
        );
    }

    #[test]
    fn status_stays_small_for_many_faces_and_deduplicates_equal_buffers() {
        let root = TestDirectory::new();
        let document = root.document();
        let mut asset = attributed_asset();
        asset.meshes[0].triangles = vec![[0, 1, 2]; 10_000];
        asset.meshes[0].face_materials = vec![Some(0); 10_000];
        asset.meshes[0].corner_normals = None;
        asset.meshes[0].corner_uv0 = None;
        asset.meshes[0].corner_colours = None;
        let mut copy = asset.meshes[0].clone();
        copy.id = "same-bytes-second-mesh".into();
        asset.meshes.push(copy);
        create_document(
            &document,
            Path::new("source.stl"),
            b"source bytes",
            "stl",
            &asset,
        )
        .unwrap();
        let record = record(&document);
        assert_eq!(
            record.meshes[0].positions.path,
            record.meshes[1].positions.path
        );
        assert_eq!(
            record.meshes[0].triangles.path,
            record.meshes[1].triangles.path
        );
        let count = fs::read_dir(document.join("blobs")).unwrap().count();
        assert_eq!(count, 5); // source, texture, positions, triangles, face materials
        let summary = status(&document).unwrap();
        assert_eq!(summary["counts"]["triangles"], 20_000);
        assert!(serde_json::to_vec(&summary).unwrap().len() < 2048);
        let manifest: Value = serde_json::from_slice(
            &fs::read(document.join("revisions/r0001/record.json")).unwrap(),
        )
        .unwrap();
        assert!(manifest["meshes"][0]["positions"].is_object());
        assert!(
            fs::metadata(document.join("revisions/r0001/record.json"))
                .unwrap()
                .len()
                < 16_384
        );
    }

    #[test]
    fn corrupt_missing_truncated_source_texture_and_geometry_are_rejected() {
        for (which, change) in [
            ("positions", "corrupt"),
            ("positions", "missing"),
            ("positions", "truncated"),
            ("texture", "corrupt"),
            ("source", "corrupt"),
            ("source", "missing"),
        ] {
            let root = TestDirectory::new();
            let (document, _) = create_fixture(&root);
            let record = record(&document);
            let reference = match which {
                "positions" => &record.meshes[0].positions,
                "texture" => &record.textures[0].blob,
                _ => &record.source.blob,
            };
            let path = document.join(&reference.path);
            match change {
                "missing" => fs::remove_file(path).unwrap(),
                "truncated" => {
                    let mut bytes = fs::read(&path).unwrap();
                    bytes.pop();
                    fs::write(path, bytes).unwrap();
                }
                _ => {
                    let mut bytes = fs::read(&path).unwrap();
                    bytes[0] ^= 1;
                    fs::write(path, bytes).unwrap();
                }
            }
            for result in [
                status(&document).map(|_| ()),
                load_document(&document, None, &ImportLimits::default()).map(|_| ()),
            ] {
                let error = result.unwrap_err();
                assert_eq!(
                    error.code, "model_artifact_changed",
                    "{which}/{change}: {error}"
                );
                assert!(error.message.contains(&reference.path));
            }
        }
    }

    #[test]
    fn manifest_hash_and_typed_counts_are_validated() {
        let root = TestDirectory::new();
        let (document, _) = create_fixture(&root);
        let path = document.join("revisions/r0001/record.json");
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] = b' ';
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            status(&document).unwrap_err().code,
            "model_artifact_changed"
        );
        for mutation in 0..5 {
            let root = TestDirectory::new();
            let (document, _) = create_fixture(&root);
            rewrite_record(&document, |record| match mutation {
                0 => record.meshes[0].corner_uv0.as_mut().unwrap().count -= 1,
                1 => record.meshes[0].positions.arity = 2,
                2 => record.counts.triangles += 1,
                3 => record.meshes[0].positions.count = u64::MAX,
                _ => record.meshes[0].positions.component_type = ComponentType::U32,
            });
            assert_eq!(
                status(&document).unwrap_err().code,
                "model_document_invalid"
            );
            assert_eq!(
                load_document(&document, None, &ImportLimits::default())
                    .unwrap_err()
                    .code,
                "model_document_invalid"
            );
        }
    }

    #[test]
    fn path_traversal_in_blob_and_revision_references_is_refused() {
        for path in [
            "../outside",
            "blobs/../../outside",
            "/etc/passwd",
            "blobs\\..\\outside",
        ] {
            let root = TestDirectory::new();
            let (document, _) = create_fixture(&root);
            rewrite_record(&document, |record| record.source.blob.path = path.into());
            assert_eq!(
                status(&document).unwrap_err().code,
                "model_document_invalid"
            );
        }
        let root = TestDirectory::new();
        let (document, _) = create_fixture(&root);
        let path = document.join("model.json");
        let mut head: DocumentManifest = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        head.revisions.get_mut(INITIAL_REVISION).unwrap().path = "../record.json".into();
        fs::write(path, serde_json::to_vec(&head).unwrap()).unwrap();
        assert_eq!(
            status(&document).unwrap_err().code,
            "model_document_invalid"
        );
    }

    #[test]
    fn shared_hash_cannot_hide_an_incompatible_length_from_status() {
        let root = TestDirectory::new();
        let (document, _) = create_fixture(&root);
        rewrite_record(&document, |record| {
            // Source is visited first. A status implementation that simply skips
            // previously seen hashes would miss this contradictory texture size.
            let original = &record.source.blob;
            record.textures[0].blob.path = original.path.clone();
            record.textures[0].blob.sha256 = original.sha256.clone();
            record.textures[0].blob.byte_length = original.byte_length + 1;
            record.textures[0].blob.count = original.count + 1;
            record.counts.texture_bytes = original.byte_length + 1;
        });
        let error = status(&document).unwrap_err();
        assert_eq!(error.code, "model_document_invalid");
        assert!(error.message.contains("inconsistent byte lengths"));
    }

    #[test]
    fn status_revision_binds_the_requested_record_and_rejects_unbound_handles() {
        let root = TestDirectory::new();
        let (document, _) = create_fixture(&root);
        assert_eq!(
            status_revision(&document, Some("r0001")).unwrap(),
            status(&document).unwrap()
        );
        let summary = status_revision(&document, Some("r0001")).unwrap();
        assert_eq!(summary["revision"], "r0001");
        assert_eq!(
            summary["revision_sha256"],
            digest(&fs::read(document.join("revisions/r0001/record.json")).unwrap())
        );
        assert_eq!(
            status_revision(&document, Some("r0002")).unwrap_err().code,
            "model_store_input"
        );
        assert_eq!(
            status_revision(&document, Some("../r0001"))
                .unwrap_err()
                .code,
            "model_store_input"
        );
        for handle in ["r0002", "../r0001"] {
            let error = status_revision(&document, Some(handle)).unwrap_err();
            assert_eq!(error.field.as_deref(), Some("revision"));
            assert!(error.hint.contains("--revision"));
        }
    }

    #[test]
    fn selecting_an_older_bound_revision_does_not_read_the_current_record() {
        let root = TestDirectory::new();
        let (document, original) = create_fixture(&root);
        let mut later = record(&document);
        later.revision = "r0002".into();
        later.objects[0].name = "Later name".into();
        // The test authors a second immutable record; this is read-path coverage,
        // not a claim to implement the later history/transaction API.
        fs::create_dir(document.join("revisions/r0002")).unwrap();
        let bytes = manifest_bytes(&later).unwrap();
        fs::write(document.join("revisions/r0002/record.json"), &bytes).unwrap();
        let mut head: DocumentManifest =
            serde_json::from_slice(&fs::read(document.join("model.json")).unwrap()).unwrap();
        head.current_revision = "r0002".into();
        head.revisions.insert(
            "r0002".into(),
            RecordRef {
                path: "revisions/r0002/record.json".into(),
                sha256: digest(&bytes),
                byte_length: bytes.len() as u64,
            },
        );
        fs::write(document.join("model.json"), manifest_bytes(&head).unwrap()).unwrap();
        assert_eq!(status(&document).unwrap()["revision"], "r0002");
        assert_eq!(
            status_revision(&document, Some("r0001")).unwrap()["revision"],
            "r0001"
        );
        assert_ne!(
            status(&document).unwrap()["revision_sha256"],
            status_revision(&document, Some("r0001")).unwrap()["revision_sha256"]
        );
        assert_eq!(
            load_document(&document, Some("r0001"), &ImportLimits::default()).unwrap(),
            original
        );
        let current = load_document(&document, None, &ImportLimits::default()).unwrap();
        assert_eq!(current.objects[0].name, "Later name");
        assert_eq!(current.meshes, original.meshes);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_blobs_and_intermediate_directories_are_not_followed() {
        use std::os::unix::fs::symlink;
        for directory in [false, true] {
            let root = TestDirectory::new();
            let (document, _) = create_fixture(&root);
            let path = if directory {
                document.join("blobs")
            } else {
                document.join(record(&document).source.blob.path)
            };
            let outside = root.0.join("outside");
            fs::rename(&path, &outside).unwrap();
            symlink(&outside, &path).unwrap();
            assert_eq!(
                status(&document).unwrap_err().code,
                "model_document_invalid"
            );
            assert_eq!(
                load_document(&document, None, &ImportLimits::default())
                    .unwrap_err()
                    .code,
                "model_document_invalid"
            );
        }
    }

    #[test]
    fn sequential_and_concurrent_collisions_preserve_the_winner() {
        let root = TestDirectory::new();
        let (document, asset) = create_fixture(&root);
        let before = snapshot(&document);
        let error = create_document(
            &document,
            Path::new("different.stl"),
            b"different",
            "stl",
            &asset,
        )
        .unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("model_document_exists", 5)
        );
        assert_eq!(snapshot(&document), before);
        let other = root.0.join("racing-document");
        let barrier = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                barrier.wait();
                create_document(&other, Path::new("a.glb"), b"a", "glb", &asset)
            });
            let second = scope.spawn(|| {
                barrier.wait();
                create_document(&other, Path::new("b.glb"), b"b", "glb", &asset)
            });
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter_map(|r| r.as_ref().err())
                .next()
                .unwrap()
                .code,
            "model_document_exists"
        );
        let winner = results.iter().find_map(|r| r.as_ref().ok()).unwrap();
        assert_eq!(status(&other).unwrap()["source"], winner["source"]);
        assert_eq!(
            load_document(&other, None, &ImportLimits::default()).unwrap(),
            asset
        );
    }

    #[test]
    fn existing_empty_file_and_incomplete_directory_are_never_overwritten() {
        for directory in [false, true] {
            let root = TestDirectory::new();
            let document = root.document();
            if directory {
                fs::create_dir(&document).unwrap();
            } else {
                fs::write(&document, b"original").unwrap();
            }
            assert_eq!(
                create_document(
                    &document,
                    Path::new("source.glb"),
                    b"new",
                    "glb",
                    &attributed_asset()
                )
                .unwrap_err()
                .exit_code,
                5
            );
            assert!(status(&document).is_err());
            assert!(load_document(&document, None, &ImportLimits::default()).is_err());
            if directory {
                assert_eq!(fs::read_dir(&document).unwrap().count(), 0);
            } else {
                assert_eq!(fs::read(&document).unwrap(), b"original");
            }
        }
    }

    #[test]
    fn incomplete_or_unbound_revision_does_not_look_valid() {
        let root = TestDirectory::new();
        let (document, _) = create_fixture(&root);
        fs::remove_file(document.join("revisions/r0001/record.json")).unwrap();
        assert_eq!(
            status(&document).unwrap_err().code,
            "model_artifact_changed"
        );
        let root = TestDirectory::new();
        let (document, _) = create_fixture(&root);
        fs::remove_file(document.join("model.json")).unwrap();
        assert!(status(&document).is_err());
        assert!(load_document(&document, Some("r0001"), &ImportLimits::default()).is_err());
    }

    #[test]
    fn budgets_refuse_before_decoding_and_invalid_geometry_cannot_publish() {
        let root = TestDirectory::new();
        let (document, _) = create_fixture(&root);
        let original = snapshot(&document);
        let decoded = 4 * 24
            + 2 * 12
            + 6 * (24 + 16 + 32)
            + 2 * std::mem::size_of::<Option<u32>>() as u64
            + 7;
        for (field, requested, actual) in [
            ("max_vertices", 3, 4),
            ("max_triangles", 1, 2),
            ("max_objects", 1, 2),
            ("max_decoded_bytes", 1, decoded),
            ("max_texture_bytes", 1, 7),
            (
                "max_source_bytes",
                1,
                b"unaltered source\0\xff".len() as u64,
            ),
            // The stored mesh has four vertices, but two instances require eight
            // world-position evaluations. Sharing cannot evade that same limit.
            ("max_vertices", 7, 8),
        ] {
            let mut limits = ImportLimits::default();
            match field {
                "max_vertices" => limits.max_vertices = requested as usize,
                "max_triangles" => limits.max_triangles = requested as usize,
                "max_objects" => limits.max_objects = requested as usize,
                "max_decoded_bytes" => limits.max_decoded_bytes = requested,
                "max_texture_bytes" => limits.max_texture_bytes = requested,
                "max_source_bytes" => limits.max_source_bytes = requested,
                _ => unreachable!(),
            }
            let error = load_document(&document, None, &limits).unwrap_err();
            assert_eq!(error.code, "import_budget_exceeded");
            assert_eq!(error.exit_code, 2);
            assert_eq!(error.field.as_deref(), Some(field));
            assert!(
                error
                    .message
                    .contains(&format!("requires at least {actual};")),
                "{error}"
            );
            assert!(
                error
                    .message
                    .contains(&format!("requested {field} is {requested}.")),
                "{error}"
            );
            let flag = format!("--{}", field.replace('_', "-"));
            assert!(
                error
                    .message
                    .contains(&format!("model observe with {flag} {actual}")),
                "{error}"
            );
            assert!(error.hint.contains("model observe") && error.hint.contains(&flag));
        }
        // Numeric blobs alone fit here; owned strings, objects and materials are
        // still charged by validate_asset. This later refusal uses the same field
        // and recovery, preserving its actual byte requirement in the message.
        let metadata_limit = ImportLimits {
            max_decoded_bytes: decoded,
            ..ImportLimits::default()
        };
        let error = load_document(&document, None, &metadata_limit).unwrap_err();
        assert_eq!(error.code, "import_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_decoded_bytes"));
        assert!(error.message.contains("needs at least"), "{error}");
        assert!(
            error
                .message
                .contains(&format!("max_decoded_bytes is {decoded}")),
            "{error}"
        );
        assert!(error.hint.contains("model observe") && error.hint.contains("--max-decoded-bytes"));
        assert_eq!(snapshot(&document), original);
        // Retrying with sufficient explicit limits still reopens the same asset.
        let sufficient = ImportLimits {
            max_vertices: 8,
            max_triangles: 2,
            max_objects: 2,
            max_texture_bytes: 7,
            max_source_bytes: b"unaltered source\0\xff".len() as u64,
            ..ImportLimits::default()
        };
        assert_eq!(
            load_document(&document, None, &sufficient).unwrap(),
            attributed_asset()
        );
        for nonfinite in [false, true] {
            let root = TestDirectory::new();
            let mut asset = attributed_asset();
            if nonfinite {
                asset.meshes[0].positions[0][0] = f64::NAN;
            } else {
                asset.meshes[0].triangles[0][0] = 4;
            }
            assert!(
                create_document(
                    &root.document(),
                    Path::new("bad.glb"),
                    b"bad",
                    "glb",
                    &asset
                )
                .is_err()
            );
            assert!(!root.document().exists());
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
        }
    }

    /// Only the child test process has this variable, and only its own unique
    /// parent matches. Exit skips Rust destructors, as an interrupted process does.
    pub(super) fn interrupt_after_source(root: &Path) {
        if std::env::var_os("FMODELLER_CRASH_CHILD")
            .map(PathBuf::from)
            .as_deref()
            == root.parent()
        {
            eprintln!(
                "Intentional interruption after durable source blob, before revision/head publication."
            );
            std::process::exit(86);
        }
    }

    #[test]
    fn interrupted_process_leaves_no_valid_document_and_retry_is_safe() {
        if let Some(root) = std::env::var_os("FMODELLER_CRASH_CHILD") {
            let document = PathBuf::from(root).join("document");
            create_document(
                &document,
                Path::new("crash.glb"),
                b"preserved before interruption",
                "glb",
                &attributed_asset(),
            )
            .unwrap();
            panic!("Child did not reach the storage interruption checkpoint");
        }
        let root = TestDirectory::new();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "modeller::store::tests::interrupted_process_leaves_no_valid_document_and_retry_is_safe",
                "--nocapture",
            ])
            .env("FMODELLER_CRASH_CHILD", fs::canonicalize(&root.0).unwrap())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(86),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("Intentional interruption"));
        assert!(!root.document().exists());
        assert!(status(&root.document()).is_err());
        let stages: Vec<_> = fs::read_dir(&root.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(stages.len(), 1);
        assert!(status(&stages[0]).is_err());
        assert!(load_document(&stages[0], None, &ImportLimits::default()).is_err());
        let blobs: Vec<_> = fs::read_dir(stages[0].join("blobs"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(blobs.len(), 1);
        assert_eq!(
            fs::read(&blobs[0]).unwrap(),
            b"preserved before interruption"
        );
        create_document(
            &root.document(),
            Path::new("crash.glb"),
            b"preserved before interruption",
            "glb",
            &attributed_asset(),
        )
        .unwrap();
        assert_eq!(
            load_document(&root.document(), None, &ImportLimits::default()).unwrap(),
            attributed_asset()
        );
        assert!(stages[0].exists()); // retry neither adopts nor erases the orphan
    }

    fn intent_fixture(root: &TestDirectory) -> (PathBuf, Vec<u8>, Vec<u8>) {
        let brief = b"{\"schema\":\"3dp/brief/1\",\"interfaces\":[],\"requirements\":[],\"note\":\"exact \\u00e9 bytes\"}".to_vec();
        let recipe =
            b"{\"schema\":\"3dp/recipe/1\",\"protected_features\":[],\"note\":\"unaltered\"}"
                .to_vec();
        let brief_path = root.0.join("brief.json");
        let recipe_path = root.0.join("recipe.json");
        fs::write(&brief_path, &brief).unwrap();
        fs::write(&recipe_path, &recipe).unwrap();
        let document = root.document();
        let response = create_document_with_intent(
            &document,
            Path::new("original.glb"),
            b"original mesh bytes",
            "glb",
            &attributed_asset(),
            &[
                IntentInput {
                    kind: super::super::intent::IntentKind::Brief,
                    path: &brief_path,
                },
                IntentInput {
                    kind: super::super::intent::IntentKind::Recipe,
                    path: &recipe_path,
                },
            ],
            &IntentLimits::default(),
        )
        .unwrap();
        assert_eq!(response["intent"], "bound");
        assert_eq!(response["intent_source_count"], 2);
        (document, brief, recipe)
    }

    #[test]
    fn bounded_record_reader_passes_cancellation_and_aggregate_hash_budget() {
        let root = TestDirectory::new();
        let (document, brief, recipe) = intent_fixture(&root);
        let before = snapshot(&document);
        let mut cancelled = IntentLimits::default();
        cancelled.cancellation = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            true,
        )));
        let error =
            read_records_with_intent_limits(&document, None, &ImportLimits::default(), &cancelled)
                .unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("intent_cancelled", 130)
        );

        let mut small = IntentLimits::default();
        small.max_total_bytes = (brief.len() + recipe.len() - 1) as u64;
        let error =
            read_records_with_intent_limits(&document, None, &ImportLimits::default(), &small)
                .unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("intent_budget_exceeded", 2)
        );
        assert_eq!(error.field.as_deref(), Some("max_total_bytes"));
        assert_eq!(snapshot(&document), before);
        assert_eq!(status(&document).unwrap()["integrity"], "verified");
    }

    #[test]
    fn cancellation_at_final_import_boundary_leaves_stage_unpublished() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let root = TestDirectory::new();
        let stage = root.0.join("pending-intent-import");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("marker"), b"unpublished bytes").unwrap();
        let signal = std::sync::Arc::new(AtomicBool::new(false));
        let mut limits = IntentLimits::default();
        limits.cancellation = Some(signal.clone());
        let guard = intent_store::Guard::new(&limits).unwrap();
        signal.store(true, Ordering::Relaxed);

        let error = publish_initial_stage(&stage, &root.document(), &guard).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("intent_cancelled", 130)
        );
        assert!(!root.document().exists());
        assert_eq!(
            fs::read(stage.join("marker")).unwrap(),
            b"unpublished bytes"
        );
    }

    #[test]
    fn original_intent_bytes_reopen_and_carry_without_external_inputs() {
        let root = TestDirectory::new();
        let (document, brief, recipe) = intent_fixture(&root);
        fs::remove_file(root.0.join("brief.json")).unwrap();
        fs::remove_file(root.0.join("recipe.json")).unwrap();
        let (_, original) = read_records(&document, None, &ImportLimits::default()).unwrap();
        let mut hash_only = IntentLimits::default();
        hash_only.max_admitted_bytes = 1;
        // Ordinary status/reopen hashes fixed-size chunks; full source-tree
        // admission is reserved for the explicit export verification path.
        intent_store::verify_inventory(&document, &original.intent_sources, &hash_only).unwrap();
        assert_eq!(
            intent_store::read_sources(&document, &original.intent_sources, &hash_only)
                .unwrap_err()
                .field
                .as_deref(),
            Some("max_admitted_bytes")
        );
        let stored = intent_store::read_sources(
            &document,
            &original.intent_sources,
            &IntentLimits::default(),
        )
        .unwrap();
        assert_eq!(stored, vec![brief.clone(), recipe.clone()]);
        for (reference, bytes) in original.intent_sources.iter().zip([brief, recipe]) {
            assert_eq!(
                fs::read(document.join(&reference.artifact.path)).unwrap(),
                bytes
            );
            assert_eq!(reference.artifact.sha256, digest(&bytes));
        }
        assert_eq!(
            load_document(&document, None, &ImportLimits::default()).unwrap(),
            attributed_asset()
        );
        assert_eq!(status(&document).unwrap()["intent"], "bound");
        let mut dropped = original.clone();
        dropped.intent_sources.clear();
        assert_eq!(
            intent_store::ensure_intent_carried(&original, &dropped)
                .unwrap_err()
                .code,
            "intent_lost"
        );
        assert!(intent_store::ensure_intent_carried(&original, &original).is_ok());
    }

    #[test]
    fn retained_first_source_plus_second_parse_is_admitted_as_one_peak() {
        let root = TestDirectory::new();
        let (document, brief, recipe) = intent_fixture(&root);
        let (_, record) = read_records(&document, None, &ImportLimits::default()).unwrap();
        let reversed = [
            record.intent_sources[1].clone(),
            record.intent_sources[0].clone(),
        ];
        let first_peak = recipe.len() as u64 * 65;
        let second_peak = recipe.len() as u64 + brief.len() as u64 * 65;
        assert!(second_peak > first_peak);
        let mut limits = IntentLimits::default();
        limits.max_admitted_bytes = second_peak - 1;
        let error = intent_store::read_sources(&document, &reversed, &limits).unwrap_err();
        assert_eq!(error.code, "intent_budget_exceeded");
        assert_eq!(error.exit_code, 2);
        assert_eq!(error.field.as_deref(), Some("max_admitted_bytes"));
        limits.max_admitted_bytes = second_peak;
        assert_eq!(
            intent_store::read_sources(&document, &reversed, &limits).unwrap(),
            vec![recipe, brief]
        );
    }

    #[test]
    fn intent_corruption_missing_blob_and_noncanonical_reference_refuse_status_and_reopen() {
        let root = TestDirectory::new();
        let (document, _, _) = intent_fixture(&root);
        let reference = record(&document).intent_sources[0].artifact.path.clone();
        fs::write(document.join(&reference), b"changed bytes").unwrap();
        assert_eq!(
            status(&document).unwrap_err().code,
            "intent_artifact_changed"
        );
        assert!(load_document(&document, None, &ImportLimits::default()).is_err());

        let other = TestDirectory::new();
        let (document, _, _) = intent_fixture(&other);
        let reference = record(&document).intent_sources[0].artifact.path.clone();
        fs::remove_file(document.join(&reference)).unwrap();
        assert!(status(&document).is_err());
        assert!(load_document(&document, None, &ImportLimits::default()).is_err());

        let third = TestDirectory::new();
        let (document, _, _) = intent_fixture(&third);
        rewrite_record(&document, |record| {
            record.intent_sources[0].artifact.path = PathBuf::from("intent/../outside.json");
        });
        assert_eq!(
            status(&document).unwrap_err().field.as_deref(),
            Some("intent_sources.path")
        );
    }

    #[test]
    fn explicit_intent_parse_refuses_semantic_relabel_and_later_revision_cannot_drop_inventory() {
        let root = TestDirectory::new();
        let (document, _, _) = intent_fixture(&root);
        let original = record(&document);
        let intent_path = document.join(&original.intent_sources[0].artifact.path);
        let bad = b"{\"schema\":\"3dp/recipe/1\",\"protected_features\":[]}";
        let bad_digest = digest(bad);
        let bad_relative = format!("intent/{bad_digest}.json");
        fs::write(document.join(&bad_relative), bad).unwrap();
        rewrite_record(&document, |record| {
            record.intent_sources[0].artifact.path = PathBuf::from(&bad_relative);
            record.intent_sources[0].artifact.sha256 = bad_digest;
        });
        assert_eq!(status(&document).unwrap()["intent"], "bound");
        let sources = record(&document).intent_sources;
        assert_eq!(
            intent_store::read_sources(&document, &sources, &IntentLimits::default())
                .unwrap_err()
                .code,
            "intent_invalid"
        );
        assert!(intent_path.exists()); // The original bytes are never rewritten.

        let other = TestDirectory::new();
        let (document, _, _) = intent_fixture(&other);
        let mut manifest: DocumentManifest =
            serde_json::from_slice(&fs::read(document.join("model.json")).unwrap()).unwrap();
        let mut next = record(&document);
        next.revision = "r0002".into();
        next.parent = Some(ModelBinding {
            document_id: manifest.document_id.clone(),
            revision: INITIAL_REVISION.into(),
            revision_sha256: manifest.revisions[INITIAL_REVISION].sha256.clone(),
        });
        next.intent_sources.clear();
        let bytes = manifest_bytes(&next).unwrap();
        let dir = document.join("revisions/r0002");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("record.json"), &bytes).unwrap();
        manifest.revisions.insert(
            "r0002".into(),
            RecordRef {
                path: "revisions/r0002/record.json".into(),
                sha256: digest(&bytes),
                byte_length: bytes.len() as u64,
            },
        );
        manifest.current_revision = "r0002".into();
        fs::write(
            document.join("model.json"),
            manifest_bytes(&manifest).unwrap(),
        )
        .unwrap();
        assert_eq!(status(&document).unwrap_err().code, "intent_lost");
        assert!(load_document(&document, None, &ImportLimits::default()).is_err());
    }

    #[test]
    fn intent_input_limits_cancellation_and_collision_leave_existing_document_unchanged() {
        let root = TestDirectory::new();
        let input = root.0.join("brief.json");
        let bytes = br#"{"schema":"3dp/brief/1","interfaces":[],"requirements":[]}"#;
        fs::write(&input, bytes).unwrap();
        let intents = [IntentInput {
            kind: super::super::intent::IntentKind::Brief,
            path: &input,
        }];
        let mut small = IntentLimits::default();
        small.max_total_bytes = (bytes.len() - 1) as u64;
        assert_eq!(
            create_document_with_intent(
                &root.document(),
                Path::new("original.glb"),
                b"source",
                "glb",
                &attributed_asset(),
                &intents,
                &small
            )
            .unwrap_err()
            .field
            .as_deref(),
            Some("max_total_bytes")
        );
        assert!(!root.document().exists());
        let mut decoded = IntentLimits::default();
        decoded.max_admitted_bytes = (bytes.len() as u64 * 64) - 1;
        assert_eq!(
            create_document_with_intent(
                &root.document(),
                Path::new("original.glb"),
                b"source",
                "glb",
                &attributed_asset(),
                &intents,
                &decoded,
            )
            .unwrap_err()
            .field
            .as_deref(),
            Some("max_admitted_bytes")
        );
        assert!(!root.document().exists());
        let mut cancelled = IntentLimits::default();
        cancelled.cancellation = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            true,
        )));
        assert_eq!(
            create_document_with_intent(
                &root.document(),
                Path::new("original.glb"),
                b"source",
                "glb",
                &attributed_asset(),
                &intents,
                &cancelled
            )
            .unwrap_err()
            .code,
            "intent_cancelled"
        );
        assert!(!root.document().exists());
        create_document_with_intent(
            &root.document(),
            Path::new("original.glb"),
            b"source",
            "glb",
            &attributed_asset(),
            &intents,
            &IntentLimits::default(),
        )
        .unwrap();
        let before = snapshot(&root.document());
        assert_eq!(
            create_document_with_intent(
                &root.document(),
                Path::new("original.glb"),
                b"different",
                "glb",
                &attributed_asset(),
                &intents,
                &IntentLimits::default()
            )
            .unwrap_err()
            .code,
            "model_document_exists"
        );
        assert_eq!(snapshot(&root.document()), before);
    }

    #[cfg(unix)]
    #[test]
    fn intent_input_and_stored_symlinks_are_rejected() {
        use std::os::unix::fs::symlink;
        let root = TestDirectory::new();
        let input = root.0.join("brief.json");
        fs::write(
            &input,
            br#"{"schema":"3dp/brief/1","interfaces":[],"requirements":[]}"#,
        )
        .unwrap();
        let link = root.0.join("brief-link.json");
        symlink(&input, &link).unwrap();
        let intents = [IntentInput {
            kind: super::super::intent::IntentKind::Brief,
            path: &link,
        }];
        assert_eq!(
            create_document_with_intent(
                &root.document(),
                Path::new("original.glb"),
                b"source",
                "glb",
                &attributed_asset(),
                &intents,
                &IntentLimits::default()
            )
            .unwrap_err()
            .code,
            "intent_invalid"
        );
        assert!(!root.document().exists());
        let fifo = root.0.join("brief-pipe.json");
        let name = std::ffi::CString::new({
            use std::os::unix::ffi::OsStrExt;
            fifo.as_os_str().as_bytes()
        })
        .unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let pipe = [IntentInput {
            kind: super::super::intent::IntentKind::Brief,
            path: &fifo,
        }];
        assert_eq!(
            create_document_with_intent(
                &root.document(),
                Path::new("original.glb"),
                b"source",
                "glb",
                &attributed_asset(),
                &pipe,
                &IntentLimits::default(),
            )
            .unwrap_err()
            .code,
            "intent_invalid"
        );
        assert!(!root.document().exists());
        let intents = [IntentInput {
            kind: super::super::intent::IntentKind::Brief,
            path: &input,
        }];
        create_document_with_intent(
            &root.document(),
            Path::new("original.glb"),
            b"source",
            "glb",
            &attributed_asset(),
            &intents,
            &IntentLimits::default(),
        )
        .unwrap();
        let relative = record(&root.document()).intent_sources[0]
            .artifact
            .path
            .clone();
        fs::remove_file(root.document().join(&relative)).unwrap();
        symlink(&input, root.document().join(&relative)).unwrap();
        assert!(status(&root.document()).is_err());
        assert!(load_document(&root.document(), None, &ImportLimits::default()).is_err());
    }
}
