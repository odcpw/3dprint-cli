//! Independent request-boundary tests for modeller::requests (root, unlinked): typo/schema
//! refusal, request-relative path binding, and all-or-nothing publication. Expectations come
//! from the request contract and common fixtures, not from the implementation.
//! CPU-only unless marked `model-render`. Scratch; root integrates.
#[path = "modeller_common/mod.rs"]
mod common;

use common::{petal_scene, single, tetra_mesh};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use threedp_rs::modeller::mesh::ModelResult;
use threedp_rs::modeller::observation::ModelBinding;
use threedp_rs::modeller::requests::{
    ObserveRequest, PickRequest, check_from_request, observe_from_request, read_request,
};
use threedp_rs::modeller::section_view::SectionViewLimits;

fn binding() -> ModelBinding {
    ModelBinding {
        document_id: "559db135-f97a-42c0-b0b0-7bfe816111d2".into(),
        revision: "r0001".into(),
        revision_sha256: "e4c9a9148c34110011b4442c07aabbd8a91772954a4fe4c52801aeb2adfa34bb".into(),
    }
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fm-requests-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(fs::canonicalize(&p).unwrap())
    }
    fn write(&self, name: &str, v: &Value) -> PathBuf {
        let p = self.0.join(name);
        fs::write(&p, serde_json::to_vec_pretty(v).unwrap()).unwrap();
        p
    }
    fn pending(&self) -> Vec<String> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("pending"))
            .collect()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn refused<T: std::fmt::Debug>(r: ModelResult<T>, code: &str, exit: i32) -> Option<String> {
    let e = r.expect_err("expected a typed refusal");
    assert_eq!(
        (e.code.as_str(), e.exit_code),
        (code, exit),
        "{}",
        e.message
    );
    e.field
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Apply `edit` to a clone of `base` (a JSON pointer target set to `value`).
fn with(base: &Value, pointer: &str, value: Value) -> Value {
    let mut v = base.clone();
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    let target = if parent.is_empty() {
        &mut v
    } else {
        v.pointer_mut(parent).expect(parent)
    };
    match target {
        Value::Object(m) => {
            m.insert(key.into(), value);
        }
        Value::Array(a) => a[key.parse::<usize>().unwrap()] = value,
        other => panic!("cannot edit {other}"),
    }
    v
}

fn observe_base() -> Value {
    json!({
        "schema": "3dp/model-observe-request/1",
        "sections": [{
            "id": "cut",
            "plane": [1.0, 0.0, 0.0, -5.0],
            "camera": {"type": "fit", "direction": [0.0, 0.0, -1.0], "up": [0.0, 1.0, 0.0], "width": 64, "height": 64}
        }]
    })
}

fn pick_base() -> Value {
    json!({
        "schema": "3dp/model-pick-request/1",
        "observation": "obs",
        "manifest_sha256": "a".repeat(64),
        "view": "top",
        "image": {"path": "x.png", "width": 10, "height": 10, "pixel_origin": "top_left",
                  "image_to_render": [[1, 0, 0], [0, 1, 0], [0, 0, 1]]},
        "pixel": [7, 7]
    })
}

// ================================================================= typos and schema

#[test]
fn observe_and_pick_request_typos_are_refused_not_ignored() {
    let s = Scratch::new();
    let ok = s.write("observe.json", &observe_base());
    read_request::<ObserveRequest>(&ok).expect("the base observe request is valid");
    let exact_camera = json!({"type": "exact", "camera": {
        "eye_mm": [5.0, 5.0, 20.0], "target_mm": [5.0, 5.0, 0.0], "up": [0.0, 1.0, 0.0],
        "projection": {"kind": "orthographic", "width_mm": 10.0},
        "near_mm": 1.0, "far_mm": 100.0, "width": 10, "height": 10, "clip_planes": []}});
    let with_exact = with(&observe_base(), "/sections/0/camera", exact_camera.clone());
    read_request::<ObserveRequest>(&s.write("exact.json", &with_exact))
        .expect("exact camera is valid");

    let observe_typos = [
        ("top-level", with(&observe_base(), "/section", json!([]))),
        (
            "section field",
            with(&observe_base(), "/sections/0/planes", json!([1, 0, 0, 0])),
        ),
        (
            "fit field",
            with(
                &observe_base(),
                "/sections/0/camera/padding_mmm",
                json!(1.0),
            ),
        ),
        (
            "camera type",
            with(&observe_base(), "/sections/0/camera/type", json!("fitt")),
        ),
        (
            "exact camera field",
            with(
                &with_exact,
                "/sections/0/camera/camera/eye",
                json!([0, 0, 1]),
            ),
        ),
        (
            "projection field",
            with(
                &with_exact,
                "/sections/0/camera/camera/projection/width",
                json!(10),
            ),
        ),
        (
            "observation limits",
            with(
                &observe_base(),
                "/observation_limits",
                json!({"max_view": 1}),
            ),
        ),
        (
            "spatial limits",
            with(
                &observe_base(),
                "/spatial_limits",
                json!({"max_triangle": 1}),
            ),
        ),
        (
            "section options",
            with(
                &observe_base(),
                "/sections/0/options",
                json!({"tolerance": 1.0}),
            ),
        ),
        (
            "view mode spelling",
            with(
                &observe_base(),
                "/views",
                json!([{"id": "v", "mode": "source_color",
                "camera": {"type": "fit", "direction": [0, 0, -1], "up": [0, 1, 0], "width": 8, "height": 8}}]),
            ),
        ),
    ];
    for (what, v) in observe_typos {
        let r = read_request::<ObserveRequest>(&s.write("typo.json", &v));
        refused(r.map(|_| ()), "invalid_model_request", 2)
            .unwrap_or_else(|| panic!("{what}: no field"));
    }

    read_request::<PickRequest>(&s.write("pick.json", &pick_base()))
        .expect("the base pick request is valid");
    let pick_typos = [
        ("top-level", with(&pick_base(), "/pixels", json!([0, 0]))),
        ("image field", with(&pick_base(), "/image/widht", json!(10))),
        (
            "pick options",
            with(&pick_base(), "/options", json!({"max_hit": 1})),
        ),
        (
            "observation limits",
            with(&pick_base(), "/observation_limits", json!({"max_pixel": 1})),
        ),
        (
            "spatial limits",
            with(&pick_base(), "/spatial_limits", json!({"leafsize": 1})),
        ),
    ];
    for (what, v) in pick_typos {
        let r = read_request::<PickRequest>(&s.write("typo.json", &v));
        assert!(r.is_err(), "{what}: accepted");
    }
    let mut missing = pick_base();
    missing.as_object_mut().unwrap().remove("view");
    assert!(read_request::<PickRequest>(&s.write("missing.json", &missing)).is_err());
}

#[test]
fn section_image_limit_typos_are_not_silently_ignored() {
    // Every other limit block in a request denies unknown fields; a misspelled image limit
    // silently falling back to its default is a binding error.
    assert!(serde_json::from_value::<SectionViewLimits>(json!({"max_pixel": 1})).is_err());
    let s = Scratch::new();
    let v = with(
        &observe_base(),
        "/sections/0/image_limits",
        json!({"max_pixel": 1}),
    );
    assert!(read_request::<ObserveRequest>(&s.write("typo.json", &v)).is_err());
}

#[test]
fn check_requests_bind_schema_scope_and_refuse_typos() {
    let s = Scratch::new();
    let asset = single(tetra_mesh("t"));
    let ok = s.write(
        "check.json",
        &json!({"schema": "3dp/model-check-request/1", "options": {"scope": "world"}}),
    );
    let report = check_from_request(&asset, &binding(), Some(&ok)).expect("check");
    assert_eq!(report["checks"]["scope"], "world");
    assert_eq!(report["model"], serde_json::to_value(binding()).unwrap());
    let default = check_from_request(&asset, &binding(), None).expect("default check");
    assert_eq!(default["checks"]["scope"], "per_object");

    let bad = [
        json!({"schema": "3dp/model-check-request/1", "options": {"scop": "world"}}),
        json!({"schema": "3dp/model-check-request/1", "options": {"scope": "World"}}),
        json!({"schema": "3dp/model-check-request/1", "options": {"limits": {"max_triangle": 1}}}),
        json!({"schema": "3dp/model-check-request/1", "options": {"intersections": {"scope": "all"}}}),
        json!({"schema": "3dp/model-check-request/1", "option": {}}),
        json!({"options": {}}),
    ];
    for v in bad {
        let r = check_from_request(&asset, &binding(), Some(&s.write("bad.json", &v)));
        refused(r, "invalid_model_request", 2);
    }
    let wrong = s.write("v2.json", &json!({"schema": "3dp/model-check-request/2"}));
    assert_eq!(
        refused(
            check_from_request(&asset, &binding(), Some(&wrong)),
            "invalid_model_request",
            2
        )
        .as_deref(),
        Some("schema")
    );

    // Request files themselves: a directory, a missing file, and an oversized file.
    let r = check_from_request(&asset, &binding(), Some(&s.0));
    refused(r, "invalid_model_request", 2);
    let r = check_from_request(&asset, &binding(), Some(&s.0.join("absent.json")));
    refused(r, "model_request_io", 2);
    let big = s.0.join("big.json");
    fs::write(&big, vec![b' '; 4 * 1024 * 1024 + 1]).unwrap();
    let e = check_from_request(&asset, &binding(), Some(&big)).expect_err("oversized request");
    assert!(
        ["invalid_model_request", "model_request_budget"].contains(&e.code.as_str()),
        "{}",
        e.code
    );
}

// ================================================================= sections-only publication (CPU)

fn observe(s: &Scratch, request: &Value, out: &str) -> ModelResult<Value> {
    let path = s.write(&format!("{out}.request.json"), request);
    observe_from_request(&petal_scene(), &binding(), &path, &s.0.join(out))
}

#[test]
fn sections_only_request_publishes_a_bound_manifest() {
    let s = Scratch::new();
    let result = observe(&s, &observe_base(), "obs").expect("sections-only observation");
    let dir = s.0.join("obs");
    let bytes = fs::read(dir.join("observation.json")).unwrap();
    assert_eq!(
        result["manifest_sha256"].as_str(),
        Some(sha(&bytes).as_str())
    );
    let m: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(m["model"], serde_json::to_value(binding()).unwrap());
    assert_eq!(m["views"].as_array().map(Vec::len), Some(0));
    let sections = m["sections"].as_array().expect("sections");
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0]["id"], "cut");
    assert!(s.pending().is_empty(), "{:?}", s.pending());
}

#[test]
fn any_failed_view_or_section_publishes_nothing() {
    let s = Scratch::new();
    // The second section's plane has a zero normal: it fails after the first was added.
    let mut two = observe_base();
    let mut second = two["sections"][0].clone();
    second["id"] = json!("broken");
    second["plane"] = json!([0.0, 0.0, 0.0, 1.0]);
    two["sections"].as_array_mut().unwrap().push(second);
    assert!(observe(&s, &two, "second-fails").is_err());
    assert!(
        !s.0.join("second-fails").exists(),
        "a partial observation was published"
    );

    // Request-level refusals before any work.
    let mut dup = observe_base();
    let copy = dup["sections"][0].clone();
    dup["sections"].as_array_mut().unwrap().push(copy);
    assert_eq!(
        refused(observe(&s, &dup, "dup"), "invalid_observation_request", 2).as_deref(),
        Some("id")
    );
    let empty = json!({"schema": "3dp/model-observe-request/1"});
    refused(
        observe(&s, &empty, "empty"),
        "invalid_observation_request",
        2,
    );
    let mut over = observe_base();
    over["observation_limits"] = json!({"max_views": 1});
    let mut other = over["sections"][0].clone();
    other["id"] = json!("cut2");
    over["sections"].as_array_mut().unwrap().push(other);
    refused(observe(&s, &over, "over"), "invalid_observation_request", 2);
    let mut starved = observe_base();
    starved["max_transformed_elements"] = json!(1);
    assert!(observe(&s, &starved, "starved").is_err());
    let wrong_schema = with(
        &observe_base(),
        "/schema",
        json!("3dp/model-observe-request/2"),
    );
    refused(
        observe(&s, &wrong_schema, "schema"),
        "invalid_model_request",
        2,
    );
    for name in ["dup", "empty", "over", "starved", "schema"] {
        assert!(!s.0.join(name).exists(), "{name} was published");
    }

    // An existing output is never replaced.
    fs::create_dir(s.0.join("taken")).unwrap();
    fs::write(s.0.join("taken/marker"), b"keep").unwrap();
    refused(
        observe(&s, &observe_base(), "taken"),
        "observation_conflict",
        5,
    );
    assert_eq!(fs::read(s.0.join("taken/marker")).unwrap(), b"keep");
    assert_eq!(fs::read_dir(s.0.join("taken")).unwrap().count(), 1);
    assert!(s.pending().is_empty(), "{:?}", s.pending());
}

// ================================================================= renderer-backed requests

#[cfg(feature = "model-render")]
mod render {
    use super::*;
    use common::petal_truth;
    use std::sync::Arc;
    use threedp_rs::modeller::camera::{Camera, Projection};
    use threedp_rs::modeller::mesh::IDENTITY;
    use threedp_rs::modeller::observation::{ObservationLimits, ObservationWriter};
    use threedp_rs::modeller::render::{
        BackendInfo, RenderLimits, RenderMode, RenderTimings, RenderedView,
    };
    use threedp_rs::modeller::requests::pick_from_request;
    use threedp_rs::modeller::spatial::FaceRef;

    fn petal_camera() -> Camera {
        Camera {
            eye_mm: [5.0, 5.0, 20.0],
            target_mm: [5.0, 5.0, 0.0],
            up: [0.0, 1.0, 0.0],
            projection: Projection::Orthographic { width_mm: 10.0 },
            near_mm: 1.0,
            far_mm: 100.0,
            width: 10,
            height: 10,
            clip_planes: vec![],
        }
    }

    /// Hand-derived buffers for the petal camera: IDs from petal_truth, seam pixels assigned
    /// to face 0 (the pick must still refuse to be confident there).
    fn petal_view() -> RenderedView {
        let mut ids = Vec::new();
        for row in 0..10 {
            for col in 0..10 {
                let (x, y) = (col as f64 + 0.5, 9.5 - row as f64);
                ids.push(match petal_truth(x, y) {
                    Ok(Some((0, face, _))) => face as u32 + 1,
                    Err(()) => 1,
                    other => panic!("unexpected truth {other:?} at ({x},{y})"),
                });
            }
        }
        RenderedView {
            width: 10,
            height: 10,
            rgba: vec![128; 400],
            face_ids: ids,
            face_table: Arc::from(vec![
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
            ]),
            depth_mm: vec![15.0; 100],
            normals_world: vec![[0.0, 0.0, 1.0]; 100],
            camera: petal_camera(),
            mode: RenderMode::Neutral,
            world_to_clip: IDENTITY,
            camera_origin_mm: [5.0, 5.0, 20.0],
            camera_forward: [0.0, 0.0, -1.0],
            geometry_origin_mm: [0.0; 3],
            position_error_estimate_mm: 0.0,
            backend: BackendInfo {
                name: "synthetic".into(),
                backend: "none".into(),
                device_type: "none".into(),
                driver: "none".into(),
                driver_info: "hand-built buffers; no GPU involved".into(),
                wgpu_version: "none".into(),
            },
            timings: RenderTimings::default(),
            approximations: vec!["synthetic test buffers".into()],
        }
    }

    #[test]
    fn render_limit_typos_are_not_silently_ignored() {
        assert!(serde_json::from_value::<RenderLimits>(json!({"max_pixel": 1})).is_err());
        let s = Scratch::new();
        let v = with(&observe_base(), "/render_limits", json!({"max_pixel": 1}));
        assert!(
            observe(&s, &v, "obs").is_err(),
            "a misspelled render limit was ignored"
        );
        assert!(!s.0.join("obs").exists());
    }

    /// Publish the synthetic petal view at root/obs; return (manifest sha, PNG path relative to root).
    fn publish(root: &Path) -> (String, String) {
        let mut w = ObservationWriter::new(
            &root.join("obs"),
            binding(),
            "a".repeat(64),
            ObservationLimits::default(),
        )
        .unwrap();
        w.add_view("top", &petal_view()).unwrap();
        let f = w.finish().unwrap();
        let png = PathBuf::from(f["views"][0]["image"].as_str().unwrap());
        let relative = png
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        (f["manifest_sha256"].as_str().unwrap().into(), relative)
    }

    fn request(sha: &str, png: &str, pixel: [u32; 2]) -> Value {
        json!({"schema": "3dp/model-pick-request/1", "observation": "obs", "manifest_sha256": sha, "view": "top",
            "image": {"path": png, "width": 10, "height": 10, "pixel_origin": "top_left",
                      "image_to_render": [[1, 0, 0], [0, 1, 0], [0, 0, 1]]},
            "pixel": pixel})
    }

    #[test]
    fn pick_request_resolves_paths_relative_to_the_request_and_binds_model_and_manifest() {
        let s = Scratch::new();
        let (sha, png) = publish(&s.0);
        let asset = petal_scene();

        // Pixel (7,7): world (7.5, 2.5) -> front petal face 0.
        let r = pick_from_request(
            &asset,
            &binding(),
            &s.write("pick.json", &request(&sha, &png, [7, 7])),
        )
        .unwrap();
        assert_eq!(r["result"]["status"], "unique", "{r:#}");
        assert_eq!(
            r["result"]["hit"]["face"],
            json!({"object": 0, "mesh": 0, "face": 0})
        );
        assert_eq!(r["manifest_sha256"].as_str(), Some(sha.as_str()));
        assert_eq!(
            PathBuf::from(r["observation"].as_str().unwrap()),
            s.0.join("obs")
        );
        // Seam pixel (4,5): the saved ID names face 0, but the pick must not be confident.
        let r = pick_from_request(
            &asset,
            &binding(),
            &s.write("seam.json", &request(&sha, &png, [4, 5])),
        );
        assert!(
            !matches!(&r, Ok(v) if v["result"]["status"] == "unique"),
            "{r:?}"
        );

        // The same relative paths from a request in a subdirectory resolve there, not to the cwd or root.
        fs::create_dir(s.0.join("sub")).unwrap();
        let nested = s.0.join("sub/pick.json");
        fs::write(
            &nested,
            serde_json::to_vec(&request(&sha, &png, [7, 7])).unwrap(),
        )
        .unwrap();
        assert!(pick_from_request(&asset, &binding(), &nested).is_err());

        // Model, manifest, image frame and pixel bindings.
        let other = ModelBinding {
            revision: "r0002".into(),
            ..binding()
        };
        refused(
            pick_from_request(
                &asset,
                &other,
                &s.write("m.json", &request(&sha, &png, [7, 7])),
            ),
            "observation_conflict",
            5,
        );
        let r = pick_from_request(
            &asset,
            &binding(),
            &s.write("h.json", &request(&"0".repeat(64), &png, [7, 7])),
        );
        refused(r, "observation_conflict", 5);
        // Only original images are supported now; crop/resize truth stays in crop-resize-cases.json.
        let scaled = with(
            &request(&sha, &png, [7, 7]),
            "/image/image_to_render",
            json!([[0.5, 0, 0], [0, 0.5, 0], [0, 0, 1]]),
        );
        refused(
            pick_from_request(&asset, &binding(), &s.write("t.json", &scaled)),
            "observation_conflict",
            5,
        );
        let outside = request(&sha, &png, [10, 0]);
        refused(
            pick_from_request(&asset, &binding(), &s.write("p.json", &outside)),
            "invalid_observation",
            2,
        );
    }

    #[test]
    fn a_second_view_failing_on_a_real_renderer_publishes_nothing() {
        // Requires an actual offscreen device. The first view renders; the second exceeds the
        // default 4,194,304-pixel budgets and fails after the first was recorded.
        let s = Scratch::new();
        let fit = |w: u32, h: u32| json!({"type": "fit", "direction": [0, 0, -1], "up": [0, 1, 0], "width": w, "height": h});
        let request = json!({"schema": "3dp/model-observe-request/1",
            "views": [{"id": "small", "camera": fit(16, 16)}, {"id": "huge", "camera": fit(4096, 2048)}]});
        assert!(observe(&s, &request, "obs").is_err());
        assert!(
            !s.0.join("obs").exists(),
            "a partial observation was published"
        );
        assert!(s.pending().is_empty(), "{:?}", s.pending());
        // Positive control on the same device: the first view alone publishes.
        let one = json!({"schema": "3dp/model-observe-request/1", "views": [{"id": "small", "camera": fit(16, 16)}]});
        let r = observe(&s, &one, "one").expect("single real view");
        assert_eq!(r["renderer"]["used"], true);
    }
}
