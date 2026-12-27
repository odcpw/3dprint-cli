//! One private export directory becomes visible only after all bound files exist.
//! Geometry qualification and admission belong to the caller. Publication never
//! changes model.json or turns a failed geometric check into an accepted export.
use crate::evidence::{self, Artifact};
use crate::modeller::mesh::{ImportLimits, ModelError, ModelResult};
use crate::modeller::observation::ModelBinding;
use crate::modeller::store;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

fn error(code: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.hint = "Preserve the original revision; inspect the named export files before retrying. Existing exports are never replaced.".into();
    e
}
fn io(path: &Path, e: std::io::Error) -> ModelError {
    error("model_export_io", format!("{}: {e}", path.display()), 4)
}

// One opened regular file supplies the bytes checked and synced. The caller
// reserves this fixed 16 KiB scratch alongside publication metadata.
fn verify_member(
    item: &Artifact,
    remaining_bytes: u64,
    check_budget: &impl Fn() -> ModelResult<()>,
) -> ModelResult<u64> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(&item.path).map_err(|e| io(&item.path, e))?;
    let meta = file.metadata().map_err(|e| io(&item.path, e))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(error(
            "model_export_invalid",
            "Export member must be a nonempty regular file",
            2,
        ));
    }
    if meta.len() > remaining_bytes {
        return Err(error(
            "model_export_budget_exceeded",
            "Export member is not a bounded regular file",
            2,
        ));
    }
    let mut bytes = 0_u64;
    let mut digest = Sha256::new();
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        check_budget()?;
        let count = match file.read(&mut chunk) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io(&item.path, e)),
        };
        if count == 0 {
            break;
        }
        bytes = bytes
            .checked_add(count as u64)
            .filter(|n| *n <= remaining_bytes)
            .ok_or_else(|| {
                error(
                    "model_export_budget_exceeded",
                    "Export member grew beyond its byte allowance",
                    2,
                )
            })?;
        digest.update(&chunk[..count]);
    }
    if evidence::hex_lower(&digest.finalize()) != item.sha256 {
        return Err(error(
            "model_artifact_changed",
            "Export file changed after qualification",
            5,
        ));
    }
    file.sync_all().map_err(|e| io(&item.path, e))?;
    let after = file.metadata().map_err(|e| io(&item.path, e))?;
    let mut changed = after.len() != bytes
        || meta.len() != bytes
        || meta.modified().ok() != after.modified().ok();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        changed |= meta.ctime() != after.ctime() || meta.ctime_nsec() != after.ctime_nsec();
    }
    if changed {
        return Err(error(
            "model_artifact_changed",
            "Export member changed during verification",
            5,
        ));
    }
    Ok(bytes)
}
fn same_revision(root: &Path, model: &ModelBinding, limits: &ImportLimits) -> ModelResult<()> {
    let (manifest, record) = store::read_records(root, Some(&model.revision), limits)?;
    if manifest.document_id != model.document_id
        || record.revision != model.revision
        || manifest
            .revisions
            .get(&record.revision)
            .is_none_or(|r| r.sha256 != model.revision_sha256)
    {
        return Err(error(
            "model_artifact_changed",
            "The exact export source revision changed",
            5,
        ));
    }
    Ok(())
}

pub(super) struct ExportStage {
    root: PathBuf,
    stage: PathBuf,
    destination: PathBuf,
    model: ModelBinding,
}

impl ExportStage {
    /// The caller must admit source metadata before this bounded record read.
    /// Staging holds no document lock; only final publication takes it briefly.
    pub(super) fn new(
        document: &Path,
        model: &ModelBinding,
        limits: &ImportLimits,
        max_entries: usize,
        check_budget: impl Fn() -> ModelResult<()>,
    ) -> ModelResult<Self> {
        check_budget()?;
        if model.document_id.is_empty()
            || model.document_id.len() > 256
            || !crate::modeller::document::valid_revision(&model.revision)
            || !crate::modeller::document::valid_digest(&model.revision_sha256)
        {
            return Err(error(
                "model_export_invalid",
                "Invalid model revision binding",
                2,
            ));
        }
        if max_entries == 0 || max_entries > 100_000 {
            return Err(error(
                "model_export_invalid",
                "Require 1..=100000 export directory entries",
                2,
            ));
        }
        let meta = fs::symlink_metadata(document).map_err(|e| io(document, e))?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(error(
                "model_export_invalid",
                "Document must be a real directory",
                2,
            ));
        }
        let root = fs::canonicalize(document).map_err(|e| io(document, e))?;
        same_revision(&root, model, limits)?;
        let exports = root.join("exports");
        match fs::create_dir(&exports) {
            Ok(()) => store::sync_directory(&root)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = fs::symlink_metadata(&exports).map_err(|e| io(&exports, e))?;
                if !meta.is_dir() || meta.file_type().is_symlink() {
                    return Err(error(
                        "model_export_invalid",
                        "exports must be a real directory",
                        2,
                    ));
                }
            }
            Err(e) => return Err(io(&exports, e)),
        }
        let mut next = 1_u64;
        for (count, entry) in fs::read_dir(&exports)
            .map_err(|e| io(&exports, e))?
            .enumerate()
        {
            check_budget()?;
            if count >= max_entries {
                return Err(error(
                    "model_export_budget_exceeded",
                    "Export inventory, including pending and foreign entries, exceeds max_entries; preserve and inspect orphan evidence or raise this explicit cap",
                    2,
                ));
            }
            let entry = entry.map_err(|e| io(&exports, e))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(digits) = name.strip_prefix('e') else {
                continue;
            };
            if digits.len() < 4 || !digits.bytes().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let n = digits.parse::<u64>().map_err(|_| {
                error(
                    "model_export_invalid",
                    "Export directory number overflows",
                    2,
                )
            })?;
            next = next.max(n.checked_add(1).ok_or_else(|| {
                error(
                    "model_export_invalid",
                    "Export directory number exhausted",
                    2,
                )
            })?);
        }
        let destination = exports.join(format!("e{next:04}"));
        let stage = exports.join(format!(".export-{}.pending", uuid::Uuid::new_v4()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&stage).map_err(|e| io(&stage, e))?;
        Ok(Self {
            root,
            stage,
            destination,
            model: model.clone(),
        })
    }

    pub(super) fn stage(&self) -> &Path {
        &self.stage
    }
    pub(super) fn destination(&self) -> &Path {
        &self.destination
    }

    /// Every staged file is named and hash-bound; undeclared extra files and
    /// incomplete sets refuse. `record.json` is mandatory and returned at its
    /// final location. Child paths are deliberately a flat known file set.
    pub(super) fn finish(
        self,
        files: &[Artifact],
        limits: &ImportLimits,
        max_output_bytes: u64,
        check_budget: impl Fn() -> ModelResult<()>,
    ) -> ModelResult<Artifact> {
        if files.is_empty() || files.len() > 32 {
            return Err(error(
                "model_export_invalid",
                "Require 1..=32 bound export files",
                2,
            ));
        }
        let mut names = BTreeSet::new();
        let mut total = 0_u64;
        let mut record_hash = None;
        for item in files {
            check_budget()?;
            let name = item
                .path
                .file_name()
                .ok_or_else(|| error("model_export_invalid", "Export file lacks a name", 2))?;
            if item.path != self.stage.join(name) || !names.insert(name.to_owned()) {
                return Err(error(
                    "model_export_invalid",
                    "Export file is duplicated or outside its private directory",
                    2,
                ));
            }
            let meta = fs::symlink_metadata(&item.path).map_err(|e| io(&item.path, e))?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(error(
                    "model_export_invalid",
                    "Export members must be regular files",
                    2,
                ));
            }
            total += verify_member(item, max_output_bytes - total, &check_budget)?;
            if name == "record.json" {
                record_hash = Some(item.sha256.clone());
            }
        }
        let hash = record_hash
            .ok_or_else(|| error("model_export_invalid", "Export record.json is missing", 2))?;
        let mut count = 0;
        for entry in fs::read_dir(&self.stage).map_err(|e| io(&self.stage, e))? {
            check_budget()?;
            let entry = entry.map_err(|e| io(&self.stage, e))?;
            if !names.contains(&entry.file_name()) {
                return Err(error(
                    "model_export_invalid",
                    "Undeclared file in private export",
                    5,
                ));
            }
            count += 1;
            if count > files.len() {
                return Err(error(
                    "model_export_invalid",
                    "Export membership changed",
                    5,
                ));
            }
        }
        if count != files.len() {
            return Err(error(
                "model_artifact_changed",
                "Export file disappeared",
                5,
            ));
        }
        store::sync_directory(&self.stage)?;
        let _lock = store::acquire_model_lock(&self.root)?;
        same_revision(&self.root, &self.model, limits)?;
        check_budget()?;
        evidence::publish_no_replace(&self.stage, &self.destination).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                error(
                    "model_export_exists",
                    "Export destination exists; nothing was replaced",
                    5,
                )
            } else {
                io(&self.destination, e)
            }
        })?;
        store::sync_directory(self.destination.parent().expect("export parent")).map_err(|e| {
            error(
                "model_export_publication_durability",
                format!(
                    "Export is visible at {}, but directory sync failed: {e}",
                    self.destination.display()
                ),
                4,
            )
        })?;
        Ok(Artifact {
            path: self.destination.join("record.json"),
            sha256: hash,
        })
    }
}

impl Drop for ExportStage {
    fn drop(&mut self) {
        // This UUID directory was exclusively created by this instance. A
        // successfully published directory has already moved to its final name.
        let _ = fs::remove_dir_all(&self.stage);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let root = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(format!("fm05-publication-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn document(&self) -> PathBuf {
            self.0.join("document")
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = fs::remove_dir_all(&self.0);
            } else {
                eprintln!("Retained publication test at {}", self.0.display());
            }
        }
    }
    fn create(dir: &Directory) -> ModelBinding {
        // Publication-only fixture. This open triangle makes no geometric pass claim.
        let asset = ModelAsset {
            meshes: vec![Mesh {
                id: "m".into(),
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
            objects: vec![ModelObject {
                id: "o".into(),
                name: "o".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![],
            textures: vec![],
            diagnostics: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
        };
        let status = store::create_document(
            &dir.document(),
            Path::new("publication-fixture.stl"),
            b"publication fixture source",
            "stl",
            &asset,
        )
        .unwrap();
        ModelBinding::from_status(&status).unwrap()
    }
    fn members(stage: &ExportStage) -> Vec<Artifact> {
        [
            ("model.stl", b"geometry bytes".as_slice()),
            (
                "record.json",
                br#"{"fixture":"publication only"}"#.as_slice(),
            ),
        ]
        .into_iter()
        .map(|(name, bytes)| {
            let path = stage.stage().join(name);
            store::write_new_file(&path, bytes).unwrap();
            Artifact {
                path,
                sha256: evidence::digest_bytes(bytes),
            }
        })
        .collect()
    }
    #[test]
    fn complete_directory_publishes_once_without_changing_head() {
        let dir = Directory::new();
        let model = create(&dir);
        let limits = ImportLimits::default();
        let head = fs::read(dir.document().join("model.json")).unwrap();
        let stage = ExportStage::new(&dir.document(), &model, &limits, 100, || Ok(())).unwrap();
        let destination = stage.destination().to_owned();
        let pending = stage.stage().to_owned();
        let files = members(&stage);
        assert!(!destination.exists());
        let record = stage.finish(&files, &limits, 1024, || Ok(())).unwrap();
        assert_eq!(record.path, destination.join("record.json"));
        assert_eq!(record.sha256, files[1].sha256);
        assert!(!pending.exists());
        assert_eq!(
            fs::read(destination.join("model.stl")).unwrap(),
            b"geometry bytes"
        );
        assert_eq!(fs::read(dir.document().join("model.json")).unwrap(), head);
        let next = ExportStage::new(&dir.document(), &model, &limits, 100, || Ok(())).unwrap();
        assert_eq!(next.destination().file_name().unwrap(), "e0002");
    }
    #[test]
    fn changed_or_undeclared_member_cannot_publish_and_private_stage_is_removed() {
        for extra in [false, true] {
            let dir = Directory::new();
            let model = create(&dir);
            let limits = ImportLimits::default();
            let head = fs::read(dir.document().join("model.json")).unwrap();
            let stage = ExportStage::new(&dir.document(), &model, &limits, 100, || Ok(())).unwrap();
            let destination = stage.destination().to_owned();
            let pending = stage.stage().to_owned();
            let files = members(&stage);
            if extra {
                fs::write(stage.stage().join("unbound"), b"unexpected").unwrap();
            } else {
                fs::write(&files[0].path, b"changed geometry").unwrap();
            }
            let e = stage.finish(&files, &limits, 1024, || Ok(())).unwrap_err();
            assert_eq!(
                e.code,
                if extra {
                    "model_export_invalid"
                } else {
                    "model_artifact_changed"
                }
            );
            assert!(!pending.exists());
            assert!(!destination.exists());
            assert_eq!(fs::read(dir.document().join("model.json")).unwrap(), head);
        }
    }
    #[test]
    fn cancellation_and_new_destination_preserve_existing_evidence() {
        for collision in [false, true] {
            let dir = Directory::new();
            let model = create(&dir);
            let limits = ImportLimits::default();
            let stage = ExportStage::new(&dir.document(), &model, &limits, 100, || Ok(())).unwrap();
            let destination = stage.destination().to_owned();
            let files = members(&stage);
            if collision {
                fs::create_dir(&destination).unwrap();
                fs::write(destination.join("retained"), b"prior").unwrap();
            }
            let e = stage
                .finish(&files, &limits, 1024, || {
                    if collision {
                        Ok(())
                    } else {
                        Err(error("model_export_cancelled", "Cancelled", 130))
                    }
                })
                .unwrap_err();
            assert_eq!(e.exit_code, if collision { 5 } else { 130 });
            if collision {
                assert_eq!(fs::read(destination.join("retained")).unwrap(), b"prior");
            } else {
                assert!(!destination.exists());
            }
        }
    }
    #[test]
    fn stale_binding_refuses_and_staging_leaves_model_writers_available() {
        let dir = Directory::new();
        let model = create(&dir);
        let limits = ImportLimits::default();
        let mut stale = model.clone();
        stale.revision_sha256 = "a".repeat(64);
        assert_eq!(
            ExportStage::new(&dir.document(), &stale, &limits, 100, || Ok(()))
                .err()
                .unwrap()
                .code,
            "model_artifact_changed"
        );
        let stage = ExportStage::new(&dir.document(), &model, &limits, 100, || Ok(())).unwrap();
        let writer = store::acquire_model_lock(&dir.document()).unwrap();
        drop(writer);
        let competing = ExportStage::new(&dir.document(), &model, &limits, 100, || Ok(())).unwrap();
        assert_eq!(competing.destination(), stage.destination());
        drop(competing);
        drop(stage);
    }
    #[test]
    fn low_output_budget_cannot_publish() {
        let dir = Directory::new();
        let model = create(&dir);
        let limits = ImportLimits::default();
        let stage = ExportStage::new(&dir.document(), &model, &limits, 100, || Ok(())).unwrap();
        let destination = stage.destination().to_owned();
        let files = members(&stage);
        assert_eq!(
            stage
                .finish(&files, &limits, 1, || Ok(()))
                .unwrap_err()
                .code,
            "model_export_budget_exceeded"
        );
        assert!(!destination.exists());
    }
}
