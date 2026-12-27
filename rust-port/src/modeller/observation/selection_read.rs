//! One verified bulk read for a saved-view selector. No new artifact trust path.
use super::*;
use std::mem::size_of;

#[derive(Debug, Clone)]
pub struct VerifiedView {
    pub camera: Camera,
    pub model: ModelBinding,
    pub implementation_sha256: String,
    pub image_sha256: String,
    pub mode: String,
    pub face_ids: Vec<u32>,
    pub depth_mm: Vec<f32>,
    pub face_table: Vec<FaceRef>,
}

/// Read the exact original saved view once. The callback charges hashed bytes and
/// decoded elements to the caller's work/deadline/cancellation scope. This verifies
/// identity and encoding, not whether every face-table entry belongs to an asset;
/// the selector must validate those references against its bound ModelAsset.
pub fn read_bound_view(
    directory: &Path,
    expected_manifest_sha256: &str,
    model: &ModelBinding,
    view_id: &str,
    image: &PresentedImage,
    limits: &ObservationLimits,
    max_input_bytes: u64,
    checkpoint: &mut dyn FnMut(u64) -> ModelResult<()>,
) -> ModelResult<VerifiedView> {
    checkpoint(0)?;
    let mut bounded = limits.clone();
    bounded.max_manifest_bytes = bounded.max_manifest_bytes.min(max_input_bytes);
    bounded.max_output_bytes = bounded.max_output_bytes.min(max_input_bytes);
    let manifest = read_manifest_checked(
        directory,
        expected_manifest_sha256,
        model,
        &bounded,
        checkpoint,
    )?;
    let view = manifest
        .views
        .iter()
        .find(|v| v.id == view_id)
        .ok_or_else(|| invalid("view", "Unknown observation view."))?;
    let mode = super::comparison::visibility_mode(view)?.to_owned();
    if image.width != view.camera.width
        || image.height != view.camera.height
        || image.pixel_origin != "top_left"
        || image.image_to_render != IDENTITY_IMAGE
    {
        return Err(conflict(
            "image",
            "Unbound crop, resize or pixel origin. Use the original image at its recorded dimensions.",
        ));
    }
    // The presented original is hashed separately, even when its locator is the
    // observation's own PNG. Charge the actual duplicate read, not an assumed alias.
    let total = view
        .artifacts()
        .iter()
        .try_fold(view.colour.byte_length, |n, a| {
            n.checked_add(a.byte_length)
                .ok_or_else(|| budget("Selected-view input byte count overflow."))
        })?;
    if total > max_input_bytes {
        return Err(budget(
            "Selected-view artifacts and presented image exceed max_input_bytes.",
        ));
    }
    let pixels = u64::from(view.camera.width) * u64::from(view.camera.height);
    let decoded = checked_bytes(pixels, 8)?
        .checked_add(checked_bytes(view.face_count, size_of::<FaceRef>() as u64)?)
        .ok_or_else(|| budget("Selected-view decoded allocation overflow."))?;
    // At most one raw numeric blob coexists with all typed outputs. The manifest
    // has its own bounded parse; this allowance includes its retained metadata.
    let largest_raw = view.face_table.byte_length.max(view.face_ids.byte_length);
    let working = decoded
        .checked_add(largest_raw)
        .and_then(|n| n.checked_add(bounded.max_manifest_bytes))
        .and_then(|n| n.checked_add(128 * 1024))
        .ok_or_else(|| budget("Selected-view working allocation overflow."))?;
    if working > max_input_bytes {
        return Err(budget(
            "Selected-view raw and decoded working buffers exceed max_input_bytes.",
        ));
    }
    let png = verified_range_checked(
        &image.path,
        &view.colour,
        0,
        24,
        max_input_bytes,
        checkpoint,
    )?;
    validate_png_header(&png, image.width, image.height)?;
    for artifact in [&view.colour, &view.normals_world] {
        verified_range_checked(
            &directory.join(&artifact.path),
            artifact,
            0,
            0,
            max_input_bytes,
            checkpoint,
        )?;
    }
    let raw_ids = whole(directory, &view.face_ids, max_input_bytes, checkpoint)?;
    let mut face_ids = reserve::<u32>(pixels)?;
    for bytes in raw_ids.chunks_exact(4) {
        if face_ids.len() % 4096 == 0 {
            checkpoint((pixels - face_ids.len() as u64).min(4096))?;
        }
        let id = u32::from_le_bytes(bytes.try_into().unwrap());
        if u64::from(id) > view.face_count {
            return Err(invalid(
                "face_ids",
                "Saved face ID exceeds its verified face table.",
            ));
        }
        face_ids.push(id);
    }
    checkpoint(0)?;
    drop(raw_ids);
    let raw_depth = whole(directory, &view.depth_mm, max_input_bytes, checkpoint)?;
    let mut depth_mm = reserve::<f32>(pixels)?;
    for (index, bytes) in raw_depth.chunks_exact(4).enumerate() {
        if index % 4096 == 0 {
            checkpoint((pixels - index as u64).min(4096))?;
        }
        let depth = f32::from_le_bytes(bytes.try_into().unwrap());
        let id = face_ids[index];
        if !depth.is_finite() || (id == 0 && depth != 0.) || (id != 0 && depth <= 0.) {
            return Err(invalid(
                "buffers",
                format!(
                    "Saved ID and depth are inconsistent at pixel [{},{}].",
                    index % image.width as usize,
                    index / image.width as usize
                ),
            ));
        }
        depth_mm.push(depth);
    }
    checkpoint(0)?;
    drop(raw_depth);
    let raw_faces = whole(directory, &view.face_table, max_input_bytes, checkpoint)?;
    let mut face_table = reserve::<FaceRef>(view.face_count)?;
    for bytes in raw_faces.chunks_exact(24) {
        if face_table.len() % 4096 == 0 {
            checkpoint((view.face_count - face_table.len() as u64).min(4096))?;
        }
        let mut value = [0_usize; 3];
        for (v, encoded) in value.iter_mut().zip(bytes.chunks_exact(8)) {
            *v =
                usize::try_from(u64::from_le_bytes(encoded.try_into().unwrap())).map_err(|_| {
                    invalid("face_table", "Face index does not fit this address space.")
                })?;
        }
        face_table.push(FaceRef {
            object: value[0],
            mesh: value[1],
            face: value[2],
        });
    }
    checkpoint(0)?;
    drop(raw_faces);
    Ok(VerifiedView {
        camera: view.camera.clone(),
        model: manifest.model.clone(),
        implementation_sha256: manifest.implementation_sha256.clone(),
        image_sha256: view.colour.sha256.clone(),
        mode,
        face_ids,
        depth_mm,
        face_table,
    })
}

fn reserve<T>(count: u64) -> ModelResult<Vec<T>> {
    let count = usize::try_from(count)
        .map_err(|_| budget("Selected-view allocation exceeds address space."))?;
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| budget("Selected-view typed allocation refused."))?;
    Ok(out)
}

/// Reopen the exact source PNG for a review overlay, hashing the bytes returned.
/// The encoder subsequently decodes these same bytes. A path change cannot turn
/// a thumbnail or substituted image into the original bound view.
pub fn read_original_png(
    view: &VerifiedView,
    image: &PresentedImage,
    max_bytes: u64,
    checkpoint: &mut dyn FnMut(u64) -> ModelResult<()>,
) -> ModelResult<Vec<u8>> {
    checkpoint(0)?;
    if image.width != view.camera.width
        || image.height != view.camera.height
        || image.pixel_origin != "top_left"
        || image.image_to_render != IDENTITY_IMAGE
    {
        return Err(conflict(
            "image",
            "Use the exact original PNG and recorded image frame for a highlight.",
        ));
    }
    let file = open_regular(&image.path)?;
    let length = file.metadata().map_err(|e| io_error(&image.path, e))?.len();
    drop(file);
    if length > max_bytes {
        return Err(budget("Original PNG exceeds highlight input budget."));
    }
    let reference = ArtifactRef {
        path: image.path.to_string_lossy().into_owned(),
        sha256: view.image_sha256.clone(),
        byte_length: length,
    };
    let bytes = verified_range_checked(
        &image.path,
        &reference,
        0,
        usize::try_from(length).map_err(|_| budget("Original PNG exceeds address space."))?,
        max_bytes,
        checkpoint,
    )?;
    validate_png_header(bytes.get(..24).unwrap_or(&bytes), image.width, image.height)?;
    Ok(bytes)
}

fn whole(
    directory: &Path,
    artifact: &ArtifactRef,
    max_bytes: u64,
    checkpoint: &mut dyn FnMut(u64) -> ModelResult<()>,
) -> ModelResult<Vec<u8>> {
    let length = usize::try_from(artifact.byte_length)
        .map_err(|_| budget("Selected-view blob exceeds address space."))?;
    verified_range_checked(
        &directory.join(&artifact.path),
        artifact,
        0,
        length,
        max_bytes,
        checkpoint,
    )
}

#[cfg(test)]
mod tests {
    use super::super::super::camera::Projection;
    use super::*;
    use image::ImageEncoder;

    struct Fixture {
        directory: PathBuf,
        manifest: ObservationManifest,
        digest: String,
        image: PresentedImage,
        limits: ObservationLimits,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "Retaining bulk reader failure: {}",
                    self.directory.display()
                );
            } else {
                let _ = fs::remove_dir_all(&self.directory);
            }
        }
    }
    fn artifact(root: &Path, extension: &str, bytes: &[u8]) -> ArtifactRef {
        let sha256 = crate::evidence::digest_bytes(bytes);
        let path = format!("blobs/{sha256}.{extension}");
        fs::write(root.join(&path), bytes).unwrap();
        ArtifactRef {
            path,
            sha256,
            byte_length: bytes.len() as u64,
        }
    }
    impl Fixture {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let directory = base.join(format!("fmodeller-bulk-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(directory.join("blobs")).unwrap();
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(&[255; 16], 2, 2, image::ExtendedColorType::Rgba8)
                .unwrap();
            let colour = artifact(&directory, "png", &png);
            let face_ids = artifact(
                &directory,
                "u32le",
                &[0_u32, 1, 2, 2]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect::<Vec<_>>(),
            );
            let depth_mm = artifact(
                &directory,
                "f32le",
                &[0_f32, 10., 20., 20.]
                    .into_iter()
                    .flat_map(f32::to_le_bytes)
                    .collect::<Vec<_>>(),
            );
            let normals_world = artifact(&directory, "f32le", &[0; 48]);
            let face_table = artifact(
                &directory,
                "faces",
                &[0_u64, 0, 7, 1, 0, 1]
                    .into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect::<Vec<_>>(),
            );
            let camera = Camera {
                eye_mm: [0., 0., 30.],
                target_mm: [0., 0., 0.],
                up: [0., 1., 0.],
                projection: Projection::Orthographic { width_mm: 2. },
                near_mm: 1.,
                far_mm: 100.,
                width: 2,
                height: 2,
                clip_planes: vec![],
            };
            let model = ModelBinding {
                document_id: "synthetic-storage-test".into(),
                revision: "r0001".into(),
                revision_sha256: "a".repeat(64),
            };
            let image = PresentedImage {
                path: directory.join(&colour.path),
                width: 2,
                height: 2,
                pixel_origin: "top_left".into(),
                image_to_render: IDENTITY_IMAGE,
            };
            let manifest = ObservationManifest {
                schema: SCHEMA.into(),
                model,
                implementation_sha256: "b".repeat(64),
                views: vec![ViewRecord {
                    id: "v".into(),
                    camera: camera.clone(),
                    pixel_origin: "top_left".into(),
                    image_to_render: IDENTITY_IMAGE,
                    colour,
                    face_ids,
                    depth_mm,
                    normals_world,
                    face_table,
                    face_count: 2,
                    render: json!({"scope":"literal storage fixture; no GPU claim", "mode":"neutral",
                        "camera":camera, "width":2, "height":2, "samples":1, "lod":false,
                        "depth_units":"positive_camera_forward_mm", "pixel_origin":"top_left"}),
                }],
                sections: vec![],
                comparisons: vec![],
            };
            let limits = ObservationLimits {
                max_output_bytes: 1 << 20,
                max_manifest_bytes: 16 << 10,
                max_views: 4,
                max_pixels: 4,
                max_faces: 2,
            };
            let mut f = Self {
                directory,
                manifest,
                digest: String::new(),
                image,
                limits,
            };
            f.save_manifest();
            f
        }
        fn save_manifest(&mut self) {
            let bytes = serde_json::to_vec(&self.manifest).unwrap();
            self.digest = crate::evidence::digest_bytes(&bytes);
            fs::write(self.directory.join("observation.json"), bytes).unwrap();
        }
        fn load(
            &self,
            max: u64,
            checkpoint: &mut dyn FnMut(u64) -> ModelResult<()>,
        ) -> ModelResult<VerifiedView> {
            read_bound_view(
                &self.directory,
                &self.digest,
                &self.manifest.model,
                "v",
                &self.image,
                &self.limits,
                max,
                checkpoint,
            )
        }
    }

    #[test]
    fn bulk_reopen_matches_literal_buffers_and_bound_samples() {
        let f = Fixture::new();
        let mut work = 0;
        let v = f
            .load(1 << 20, &mut |n| {
                work += n;
                Ok(())
            })
            .unwrap();
        assert_eq!(v.model, f.manifest.model);
        assert_eq!(v.mode, "neutral");
        assert_eq!(
            read_original_png(&v, &f.image, 1 << 20, &mut |_| Ok(())).unwrap(),
            fs::read(&f.image.path).unwrap()
        );
        assert_eq!(v.face_ids, [0, 1, 2, 2]);
        assert_eq!(v.depth_mm, [0., 10., 20., 20.]);
        assert_eq!(
            v.face_table,
            [
                FaceRef {
                    object: 0,
                    mesh: 0,
                    face: 7
                },
                FaceRef {
                    object: 1,
                    mesh: 0,
                    face: 1
                }
            ]
        );
        assert!(work > 0);
        for (i, id) in v.face_ids.iter().enumerate() {
            let p = [i as u32 % 2, i as u32 / 2];
            let one = read_sample(
                &f.directory,
                &f.digest,
                &v.model,
                "v",
                &f.image,
                p,
                &f.limits,
            )
            .unwrap();
            assert_eq!(
                one.saved.face,
                if *id == 0 {
                    None
                } else {
                    Some(v.face_table[*id as usize - 1])
                }
            );
            assert_eq!(
                one.saved.depth_mm,
                (*id != 0).then_some(f64::from(v.depth_mm[i]))
            );
        }
    }

    #[test]
    fn bulk_original_image_binding_and_every_artifact_are_verified() {
        let mut f = Fixture::new();
        let copy = f.directory.join("original.png");
        fs::copy(&f.image.path, &copy).unwrap();
        f.image.path = copy;
        f.load(1 << 20, &mut |_| Ok(())).unwrap();
        f.image.width = 1;
        assert_eq!(
            f.load(1 << 20, &mut |_| Ok(())).unwrap_err().code,
            "observation_conflict"
        );
        f.image.width = 2;
        for field in 0..5 {
            let a = f.manifest.views[0].artifacts()[field];
            let path = f.directory.join(&a.path);
            let mut raw = fs::read(&path).unwrap();
            let original = raw.clone();
            raw[0] ^= 1;
            fs::write(&path, raw).unwrap();
            assert_eq!(
                f.load(1 << 20, &mut |_| Ok(())).unwrap_err().code,
                "observation_conflict",
                "artifact {field}"
            );
            fs::write(&path, original).unwrap();
        }
        f.manifest.model.revision = "r0002".into();
        assert_eq!(
            f.load(1 << 20, &mut |_| Ok(())).unwrap_err().code,
            "observation_conflict"
        );
    }

    #[test]
    fn malformed_buffers_refuse_even_when_hashes_are_consistent() {
        for (ids, depths) in [
            ([0, 1, 3, 2], [0., 10., 20., 20.]),
            ([0, 1, 2, 2], [0., f32::NAN, 20., 20.]),
            ([0, 1, 2, 2], [3., 10., 20., 20.]),
            ([0, 1, 2, 2], [0., -1., 20., 20.]),
        ] {
            let mut f = Fixture::new();
            f.manifest.views[0].face_ids = artifact(
                &f.directory,
                "u32le",
                &ids.into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect::<Vec<_>>(),
            );
            f.manifest.views[0].depth_mm = artifact(
                &f.directory,
                "f32le",
                &depths
                    .into_iter()
                    .flat_map(f32::to_le_bytes)
                    .collect::<Vec<_>>(),
            );
            f.save_manifest();
            assert_eq!(
                f.load(1 << 20, &mut |_| Ok(())).unwrap_err().code,
                "invalid_observation"
            );
        }
    }

    #[test]
    fn bulk_byte_budget_and_mid_read_cancellation_never_return_partial_view() {
        let f = Fixture::new();
        assert_eq!(
            f.load(100, &mut |_| Ok(())).unwrap_err().code,
            "observation_budget_exceeded"
        );
        // A byte limit adequate for all tiny artifacts still cannot admit the
        // raw+typed working set and bounded reader scratch.
        assert_eq!(
            f.load(100_000, &mut |_| Ok(())).unwrap_err().code,
            "observation_budget_exceeded"
        );
        let manifest_bytes = fs::metadata(f.directory.join("observation.json"))
            .unwrap()
            .len();
        let mut work = 0;
        let error = f
            .load(1 << 20, &mut |n| {
                work += n;
                if work > manifest_bytes {
                    Err(ModelError::new(
                        "selection_cancelled",
                        "test cancellation",
                        130,
                    ))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        assert_eq!(error.exit_code, 130);
        assert_eq!(error.code, "selection_cancelled");
        f.load(1 << 20, &mut |_| Ok(())).unwrap();
    }
}
