//! Literal synthetic buffers exercise real filesystem publication and verification.
//! These are storage/comparison tests, not claimed GPU or model observations.
use super::*;
use crate::modeller::camera::Projection;
use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
use crate::modeller::render::{BackendInfo, RenderMode, RenderTimings, RenderedView};
use std::sync::Arc;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-comparison-tests"));
        let path = root.join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retaining comparison failure: {}", self.0.display());
        } else {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
fn model(revision: &str) -> ModelBinding {
    ModelBinding {
        document_id: "comparison-test-model".into(),
        revision: revision.into(),
        revision_sha256: if revision == "r0001" { "a" } else { "c" }.repeat(64),
    }
}
fn camera() -> Camera {
    Camera {
        eye_mm: [0., 0., 30.],
        target_mm: [0., 0., 0.],
        up: [0., 1., 0.],
        projection: Projection::Orthographic { width_mm: 4. },
        near_mm: 0.1,
        far_mm: 100.,
        width: 4,
        height: 2,
        clip_planes: vec![],
    }
}
fn view(after: bool) -> RenderedView {
    let ids = if after {
        vec![1, 1, 0, 1, 0, 1, 0, 1]
    } else {
        vec![1, 1, 1, 0, 0, 1, 0, 1]
    };
    let depths = if after {
        vec![12., 15., 0., 9., 0., 8., 0., 8.]
    } else {
        vec![10., 20., 3., 0., 0., 8., 0., 5.]
    };
    RenderedView {
        width: 4,
        height: 2,
        rgba: vec![255; 32],
        face_ids: ids,
        face_table: Arc::from(vec![FaceRef {
            object: 0,
            mesh: 0,
            face: 0,
        }]),
        depth_mm: depths,
        normals_world: vec![[0., 0., 1.]; 8],
        camera: camera(),
        mode: RenderMode::Neutral,
        world_to_clip: IDENTITY,
        camera_origin_mm: [0., 0., 30.],
        camera_forward: [0., 0., -1.],
        geometry_origin_mm: [0.; 3],
        position_error_estimate_mm: 0.,
        backend: BackendInfo {
            name: "synthetic fixture".into(),
            backend: "none".into(),
            device_type: "none".into(),
            driver: "none".into(),
            driver_info: "literal arrays; no GPU".into(),
            wgpu_version: "none".into(),
        },
        timings: RenderTimings::default(),
        approximations: vec!["synthetic storage test".into()],
    }
}
fn writer(path: &Path, revision: &str) -> ObservationWriter {
    ObservationWriter::new(
        path,
        model(revision),
        "b".repeat(64),
        ObservationLimits::default(),
    )
    .unwrap()
}
fn before(root: &Path) -> ComparisonRequest {
    let directory = root.join("before");
    let mut writer = writer(&directory, "r0001");
    writer.add_view("original", &view(false)).unwrap();
    let result = writer.finish().unwrap();
    ComparisonRequest {
        id: "change".into(),
        before: BoundObservationView {
            observation: directory,
            manifest_sha256: result["manifest_sha256"].as_str().unwrap().into(),
            model: model("r0001"),
            view: "original".into(),
        },
        after_view: "current".into(),
        display_range_mm: 1.,
    }
}
fn manifest(request: &ComparisonRequest) -> ObservationManifest {
    serde_json::from_slice(&fs::read(request.before.observation.join("observation.json")).unwrap())
        .unwrap()
}
fn rewrite(request: &mut ComparisonRequest, update: impl FnOnce(&mut ObservationManifest)) {
    let mut value = manifest(request);
    update(&mut value);
    let bytes = serde_json::to_vec(&value).unwrap();
    fs::write(request.before.observation.join("observation.json"), &bytes).unwrap();
    request.before.manifest_sha256 = crate::evidence::digest_bytes(&bytes);
}
fn tree(path: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(tree(&path));
        } else {
            out.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    out.sort();
    out
}
fn staged(root: &Path) -> ObservationWriter {
    let mut out = writer(&root.join("after"), "r0002");
    out.add_view("current", &view(true)).unwrap();
    out
}
fn abandoned(writer: ObservationWriter, code: &str) {
    let output = writer.destination.clone();
    let stage = writer.stage.clone();
    let error = writer.finish().unwrap_err();
    assert_eq!(error.code, code, "{error:?}");
    assert!(!output.exists());
    assert!(!stage.exists());
}

#[test]
fn actual_storage_signed_delta_masks_labels_bindings_and_saved_pick_reopen() {
    let scratch = Scratch::new();
    let request = before(&scratch.0);
    let original = tree(&request.before.observation);
    let mut writer = staged(&scratch.0);
    let prior_written = writer.written;
    writer.add_comparison(&request).unwrap();
    assert!(writer.written > prior_written);
    let result = writer.finish().unwrap();
    let output = scratch.0.join("after");
    let m = read_manifest(
        &output,
        result["manifest_sha256"].as_str().unwrap(),
        &model("r0002"),
        &ObservationLimits::default(),
    )
    .unwrap();
    let comparison = &m.comparisons[0];
    assert_eq!(comparison.before.model, model("r0001"));
    assert_eq!(comparison.after_model, model("r0002"));
    assert_eq!(
        comparison.before.manifest_sha256,
        request.before.manifest_sha256
    );
    assert_eq!(comparison.after_view, "current");
    assert_eq!(comparison.camera, camera());
    let delta = fs::read(output.join(&comparison.delta_mm.path)).unwrap();
    let expected: Vec<u8> = [2_f32, -5., 0., 0., 0., 0., 0., 3.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    assert_eq!(delta, expected); // Raw magnitudes exceed display range and must not be clamped.
    assert_eq!(
        fs::read(output.join(&comparison.visibility.path)).unwrap(),
        vec![1, 1, 2, 3, 0, 1, 0, 1]
    );
    for artifact in [
        &comparison.delta_mm,
        &comparison.visibility,
        &comparison.image,
    ] {
        let bytes = fs::read(output.join(&artifact.path)).unwrap();
        assert_eq!(artifact.byte_length, bytes.len() as u64);
        assert_eq!(artifact.sha256, crate::evidence::digest_bytes(&bytes));
    }
    let png = image::load_from_memory(&fs::read(output.join(&comparison.image.path)).unwrap())
        .unwrap()
        .into_rgba8();
    assert_eq!(png.dimensions(), (512, 66));
    assert_eq!(png.get_pixel(0, 64).0, [255, 0, 0, 255]);
    assert_eq!(png.get_pixel(1, 64).0, [0, 0, 255, 255]);
    assert_eq!(png.get_pixel(2, 64).0, [255, 255, 0, 255]);
    assert_eq!(png.get_pixel(3, 64).0, [255, 0, 255, 255]);
    assert_eq!(png.get_pixel(0, 65).0, [0, 0, 0, 255]);
    assert_eq!(png.get_pixel(1, 65).0, [255, 255, 255, 255]);
    assert_eq!(png.get_pixel(6, 3).0, [255, 255, 255, 255]); // Actual first C glyph, not only JSON labels.
    assert!(
        comparison.metadata["scope"]
            .as_str()
            .unwrap()
            .contains("not displacement")
    );
    assert_eq!(
        result["comparisons"][0]["image_sha256"],
        comparison.image.sha256
    );
    let v = &m.views[0];
    let sample = read_sample(
        &output,
        result["manifest_sha256"].as_str().unwrap(),
        &model("r0002"),
        "current",
        &PresentedImage {
            path: output.join(&v.colour.path),
            width: 4,
            height: 2,
            pixel_origin: "top_left".into(),
            image_to_render: IDENTITY_IMAGE,
        },
        [0, 0],
        &ObservationLimits::default(),
    )
    .unwrap();
    assert_eq!(sample.saved.depth_mm, Some(12.));
    assert_eq!(tree(&request.before.observation), original);
    let published = tree(&output);
    assert_eq!(
        ObservationWriter::new(
            &output,
            model("r0002"),
            "b".repeat(64),
            ObservationLimits::default()
        )
        .unwrap_err()
        .code,
        "observation_conflict"
    );
    assert_eq!(tree(&output), published);
}

#[test]
fn mismatch_and_invalid_range_poison_the_entire_writer() {
    for case in [
        "camera",
        "resolution",
        "clip",
        "mode",
        "missing",
        "duplicate",
        "zero",
        "negative",
        "nan",
        "infinite",
        "binding",
        "digest",
    ] {
        let scratch = Scratch::new();
        let mut request = before(&scratch.0);
        let original = tree(&request.before.observation);
        let mut after = view(true);
        match case {
            "camera" => after.camera.eye_mm[0] = 1.,
            "resolution" => {
                after.camera.width = 2;
                after.camera.height = 4;
                after.width = 2;
                after.height = 4;
            }
            "clip" => after.camera.clip_planes.push([1., 0., 0., 0.]),
            "mode" => after.mode = RenderMode::SourceColour,
            "missing" => request.after_view = "absent".into(),
            "duplicate" => request.id = "current".into(),
            "zero" => request.display_range_mm = 0.,
            "negative" => request.display_range_mm = -1.,
            "nan" => request.display_range_mm = f64::NAN,
            "infinite" => request.display_range_mm = f64::INFINITY,
            "binding" => request.before.model.revision = "r0002".into(),
            "digest" => request.before.manifest_sha256 = "c".repeat(64),
            _ => unreachable!(),
        }
        let mut writer = writer(&scratch.0.join("after"), "r0002");
        writer.add_view("current", &after).unwrap();
        let error = writer.add_comparison(&request).unwrap_err();
        assert_eq!(
            error.code,
            if matches!(case, "binding" | "digest") {
                "observation_conflict"
            } else {
                "invalid_observation"
            },
            "{case}: {error:?}"
        );
        assert!(error.field.is_some());
        assert!(writer.add_view("later", &view(true)).is_err());
        abandoned(writer, "invalid_observation");
        assert_eq!(tree(&request.before.observation), original);
    }
}

#[test]
fn malformed_missing_or_corrupt_bound_input_cannot_publish() {
    for case in [
        "corrupt",
        "missing",
        "traversal",
        "length",
        "nan",
        "false_background",
        "face",
        "unknown_mode",
    ] {
        let scratch = Scratch::new();
        let mut request = before(&scratch.0);
        let m = manifest(&request);
        let path = request.before.observation.join(&m.views[0].depth_mm.path);
        let expected = match case {
            "corrupt" => {
                let mut bytes = fs::read(&path).unwrap();
                bytes[0] ^= 1;
                fs::write(&path, bytes).unwrap();
                "observation_conflict"
            }
            "missing" => {
                fs::remove_file(&path).unwrap();
                "observation_io"
            }
            "traversal" => {
                rewrite(&mut request, |m| {
                    m.views[0].depth_mm.path = "../outside.f32le".into()
                });
                "invalid_observation"
            }
            "length" => {
                rewrite(&mut request, |m| m.views[0].depth_mm.byte_length += 4);
                "invalid_observation"
            }
            "unknown_mode" => {
                rewrite(&mut request, |m| m.views[0].render["mode"] = json!("blend"));
                "invalid_observation"
            }
            _ => {
                let is_id = case == "face";
                let artifact = if is_id {
                    &m.views[0].face_ids
                } else {
                    &m.views[0].depth_mm
                };
                let mut bytes = fs::read(request.before.observation.join(&artifact.path)).unwrap();
                bytes[..4].copy_from_slice(&if is_id {
                    2u32.to_le_bytes()
                } else if case == "nan" {
                    f32::NAN.to_le_bytes()
                } else {
                    0f32.to_le_bytes()
                });
                let digest = crate::evidence::digest_bytes(&bytes);
                let relative = format!("blobs/{digest}.{}", if is_id { "u32le" } else { "f32le" });
                fs::write(request.before.observation.join(&relative), &bytes).unwrap();
                rewrite(&mut request, |m| {
                    let a = if is_id {
                        &mut m.views[0].face_ids
                    } else {
                        &mut m.views[0].depth_mm
                    };
                    a.path = relative;
                    a.sha256 = digest;
                });
                "invalid_observation"
            }
        };
        let mut writer = staged(&scratch.0);
        assert_eq!(
            writer.add_comparison(&request).unwrap_err().code,
            expected,
            "{case}"
        );
        abandoned(writer, "invalid_observation");
    }
}

#[test]
fn changed_input_after_computation_is_detected_before_publication() {
    for part in 0..7 {
        let scratch = Scratch::new();
        let request = before(&scratch.0);
        let mut writer = staged(&scratch.0);
        writer.add_comparison(&request).unwrap();
        let m = manifest(&request);
        let path = if part < 5 {
            request
                .before
                .observation
                .join(&m.views[0].artifacts()[part].path)
        } else if part == 5 {
            request.before.observation.join("observation.json")
        } else {
            writer.stage.join(&writer.manifest.views[0].depth_mm.path)
        };
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 1;
        fs::write(path, bytes).unwrap();
        abandoned(writer, "observation_conflict");
    }
}

#[test]
fn comparisons_obey_count_pixel_read_working_and_final_output_budgets() {
    for case in ["count", "pixels", "working", "read"] {
        let scratch = Scratch::new();
        let mut request = before(&scratch.0);
        let mut writer = staged(&scratch.0);
        match case {
            "count" => writer.limits.max_views = 1,
            "pixels" => writer.limits.max_pixels = 8,
            "working" => writer.limits.max_output_bytes = 200_000,
            "read" => {
                // A real larger table, hashed and referenced consistently. No allocation proportional to it in comparison.
                let bytes = vec![0u8; 24 * 12_000];
                let sha = crate::evidence::digest_bytes(&bytes);
                let path = format!("blobs/{sha}.faces");
                fs::write(request.before.observation.join(&path), &bytes).unwrap();
                rewrite(&mut request, |m| {
                    m.views[0].face_count = 12_000;
                    m.views[0].face_table = ArtifactRef {
                        path,
                        sha256: sha,
                        byte_length: bytes.len() as u64,
                    };
                });
                let before_bytes: u64 = manifest(&request).views[0]
                    .artifacts()
                    .iter()
                    .map(|a| a.byte_length)
                    .sum();
                let after_bytes: u64 = writer.manifest.views[0]
                    .artifacts()
                    .iter()
                    .map(|a| a.byte_length)
                    .sum();
                // Admit each view and the 266,408-byte working set, then fail
                // only the combined selected-input read budget.
                writer.limits.max_output_bytes = before_bytes + after_bytes / 2;
                assert!(writer.limits.max_output_bytes > 266_408);
                assert!(before_bytes <= writer.limits.max_output_bytes);
                assert!(after_bytes <= writer.limits.max_output_bytes);
                assert!(before_bytes + after_bytes > writer.limits.max_output_bytes);
            }
            _ => unreachable!(),
        }
        let error = writer.add_comparison(&request).unwrap_err();
        assert_eq!(error.code, "observation_budget_exceeded", "{case}");
        if case == "read" {
            assert!(
                error
                    .message
                    .contains("Combined comparison input artifacts"),
                "{error:?}"
            );
        }
        if case == "working" {
            assert!(error.message.contains("working buffers"), "{error:?}");
        }
        abandoned(writer, "invalid_observation");
    }
    let scratch = Scratch::new();
    let request = before(&scratch.0);
    let mut writer = staged(&scratch.0);
    writer.limits.max_views = 2;
    writer.add_comparison(&request).unwrap();
    let actual_artifact_bytes: u64 = fs::read_dir(writer.stage.join("blobs"))
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    assert_eq!(writer.written, actual_artifact_bytes);
    writer.limits.max_output_bytes = actual_artifact_bytes + 1;
    abandoned(writer, "observation_budget_exceeded");
}

#[test]
fn legacy_manifest_and_requests_default_to_no_comparisons_and_typos_refuse() {
    let scratch = Scratch::new();
    let request = before(&scratch.0);
    let mut value = serde_json::to_value(manifest(&request)).unwrap();
    value.as_object_mut().unwrap().remove("comparisons");
    assert!(
        serde_json::from_value::<ObservationManifest>(value)
            .unwrap()
            .comparisons
            .is_empty()
    );
    let old = json!({"schema":"3dp/model-observe-request/1","views":[],"sections":[]});
    assert!(
        serde_json::from_value::<crate::modeller::requests::ObserveRequest>(old.clone())
            .unwrap()
            .comparisons
            .is_empty()
    );
    let mut value = old;
    value["comparisons"] = json!([request]);
    serde_json::from_value::<crate::modeller::requests::ObserveRequest>(value.clone()).unwrap();
    value["comparisons"][0]["display_range_mmm"] = json!(1);
    assert!(serde_json::from_value::<crate::modeller::requests::ObserveRequest>(value).is_err());
}

#[test]
fn actual_observe_request_renders_compares_relative_input_and_abandons_failed_comparison() {
    // Actual renderer integration, deliberately not skipped when an adapter is unavailable.
    let scratch = Scratch::new();
    let mesh = Mesh {
        id: "plane".into(),
        positions: vec![[-10., -10., 0.], [10., -10., 0.], [0., 10., 0.]],
        triangles: vec![[0, 1, 2]],
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
        face_materials: vec![None],
    };
    let mut asset = ModelAsset {
        meshes: vec![mesh],
        objects: vec![ModelObject {
            id: "plane".into(),
            name: "plane".into(),
            mesh: 0,
            transform: IDENTITY,
        }],
        materials: vec![],
        textures: vec![],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: vec![],
    };
    let mut camera = camera();
    camera.width = 16;
    camera.height = 16;
    let base = json!({"schema":"3dp/model-observe-request/1","views":[{"id":"v","camera":{"type":"exact","camera":camera}}]});
    let path = scratch.0.join("request.json");
    fs::write(&path, serde_json::to_vec(&base).unwrap()).unwrap();
    let before = crate::modeller::requests::observe_from_request(
        &asset,
        &model("r0001"),
        &path,
        &scratch.0.join("before"),
    )
    .unwrap();
    asset.objects[0].transform[2][3] = -2.;
    let mut next = base;
    next["comparisons"] = json!([{"id":"difference","before":{"observation":"before","manifest_sha256":before["manifest_sha256"],"model":model("r0001"),"view":"v"},"after_view":"v","display_range_mm":1.}]);
    fs::write(&path, serde_json::to_vec(&next).unwrap()).unwrap();
    let output = scratch.0.join("after");
    let result =
        crate::modeller::requests::observe_from_request(&asset, &model("r0002"), &path, &output)
            .unwrap();
    let manifest: ObservationManifest =
        serde_json::from_slice(&fs::read(output.join("observation.json")).unwrap()).unwrap();
    let comparison = &manifest.comparisons[0];
    let raw = fs::read(output.join(&comparison.delta_mm.path)).unwrap();
    let mask = fs::read(output.join(&comparison.visibility.path)).unwrap();
    let centre = 8 * 16 + 8;
    assert_eq!(mask[centre], 1);
    assert!(
        (f32::from_le_bytes(raw[centre * 4..centre * 4 + 4].try_into().unwrap()) - 2.).abs()
            <= 0.001
    );
    assert_eq!(result["comparisons"].as_array().unwrap().len(), 1);
    next["comparisons"][0]["before"]["manifest_sha256"] = json!("d".repeat(64));
    fs::write(&path, serde_json::to_vec(&next).unwrap()).unwrap();
    let refused = scratch.0.join("refused");
    assert_eq!(
        crate::modeller::requests::observe_from_request(&asset, &model("r0002"), &path, &refused)
            .unwrap_err()
            .code,
        "observation_conflict"
    );
    assert!(!refused.exists());
    assert!(fs::read_dir(&scratch.0).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".pending")
    }));
}

#[test]
fn renderer_initialization_refusal_names_the_real_external_image_route() {
    // max_elapsed_ms=0 fails before adapter acquisition, so the hint is tested without a GPU.
    let scratch = Scratch::new();
    let asset = ModelAsset {
        meshes: vec![Mesh {
            id: "plane".into(),
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            triangles: vec![[0, 1, 2]],
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None],
        }],
        objects: vec![ModelObject {
            id: "plane".into(),
            name: "plane".into(),
            mesh: 0,
            transform: IDENTITY,
        }],
        materials: vec![],
        textures: vec![],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: vec![],
    };
    let request = json!({"schema":"3dp/model-observe-request/1","views":[{"id":"v","camera":{"type":"exact","camera":camera()}}],
        "render_limits":{"max_elapsed_ms":0}});
    let path = scratch.0.join("request.json");
    fs::write(&path, serde_json::to_vec(&request).unwrap()).unwrap();
    let output = scratch.0.join("unavailable");
    let error =
        crate::modeller::requests::observe_from_request(&asset, &model("r0001"), &path, &output)
            .unwrap_err();
    assert_eq!(error.code, "invalid_render_limits");
    for detail in [
        "scene init --source SOURCE --height-mm HEIGHT --job NEW_SCENE",
        "scene render NEW_SCENE --views VIEWS_JSON",
        "docs/BLENDER_SCENE.md",
        "not native observation/pick artifacts",
    ] {
        assert!(
            error.hint.contains(detail),
            "missing {detail}: {}",
            error.hint
        );
    }
    assert!(!output.exists());
}
