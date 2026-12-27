//! Attach as a selection_requests unit-test module after root copies the scratch code.
//! Synthetic pixels exercise actual observation/document/selection filesystem paths;
//! they are not GPU evidence.
#![cfg(feature = "model-render")]

use super::*;
use crate::modeller::camera::{Camera, Projection};
use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
use crate::modeller::observation::ObservationWriter;
use crate::modeller::render::{BackendInfo, RenderMode, RenderTimings, RenderedView};
use crate::modeller::spatial::FaceRef;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-selection-request-tests"));
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let path = root.join(format!("request-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn document(&self) -> PathBuf {
        self.0.join("document")
    }
    fn request(&self) -> PathBuf {
        self.0.join("selection.json")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn asset() -> ModelAsset {
    ModelAsset {
        meshes: vec![Mesh {
            id: "triangle".into(),
            positions: vec![[-4., -4., 0.], [4., -4., 0.], [0., 4., 0.]],
            triangles: vec![[0, 1, 2]],
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None],
        }],
        objects: vec![ModelObject {
            id: "front".into(),
            name: "front".into(),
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
fn binary_stl() -> Vec<u8> {
    let mut source = vec![0_u8; 84];
    source[80..84].copy_from_slice(&1_u32.to_le_bytes());
    for p in [[0_f32, 0., 1.], [-4., -4., 0.], [4., -4., 0.], [0., 4., 0.]] {
        for coordinate in p {
            source.extend_from_slice(&coordinate.to_le_bytes());
        }
    }
    source.extend_from_slice(&0_u16.to_le_bytes());
    assert_eq!(source.len(), 134);
    source
}
fn published_document(scratch: &Scratch) -> ModelBinding {
    let status = store::create_document(
        &scratch.document(),
        Path::new("fixture.stl"),
        &binary_stl(),
        "stl",
        &asset(),
    )
    .unwrap();
    ModelBinding::from_status(&status).unwrap()
}
fn saved_view(table: Vec<FaceRef>) -> RenderedView {
    let camera = Camera {
        eye_mm: [0., 0., 10.],
        target_mm: [0., 0., 0.],
        up: [0., 1., 0.],
        projection: Projection::Orthographic { width_mm: 8. },
        near_mm: 1.,
        far_mm: 20.,
        width: 8,
        height: 8,
        clip_planes: vec![],
    };
    let mut rgba = vec![0_u8; 8 * 8 * 4];
    rgba[36 * 4..36 * 4 + 4].copy_from_slice(&[120, 100, 80, 255]);
    let mut face_ids = vec![0_u32; 64];
    face_ids[36] = 1;
    let mut depth_mm = vec![0_f32; 64];
    depth_mm[36] = 10.;
    let mut normals_world = vec![[0_f32; 3]; 64];
    normals_world[36] = [0., 0., 1.];
    RenderedView {
        width: 8,
        height: 8,
        rgba,
        face_ids,
        face_table: Arc::from(table),
        depth_mm,
        normals_world,
        camera,
        mode: RenderMode::Neutral,
        world_to_clip: IDENTITY,
        camera_origin_mm: [0., 0., 10.],
        camera_forward: [0., 0., -1.],
        geometry_origin_mm: [0.; 3],
        position_error_estimate_mm: 0.,
        backend: BackendInfo {
            name: "synthetic CPU fixture".into(),
            backend: "test".into(),
            device_type: "test".into(),
            driver: "test".into(),
            driver_info: "test".into(),
            wgpu_version: "test".into(),
        },
        timings: RenderTimings::default(),
        approximations: vec![],
    }
}
fn publish_view(scratch: &Scratch, model: &ModelBinding, table: Vec<FaceRef>) -> HighlightRequest {
    let destination = scratch.0.join("observation");
    let mut writer = ObservationWriter::new(
        &destination,
        model.clone(),
        "b".repeat(64),
        ObservationLimits::default(),
    )
    .unwrap();
    writer.add_view("front", &saved_view(table)).unwrap();
    let result = writer.finish().unwrap();
    let image_path = PathBuf::from(result["views"][0]["image"].as_str().unwrap());
    HighlightRequest {
        observation: PathBuf::from("observation"),
        manifest_sha256: result["manifest_sha256"].as_str().unwrap().into(),
        view: "front".into(),
        image: PresentedImage {
            path: image_path.strip_prefix(&scratch.0).unwrap().to_path_buf(),
            width: 8,
            height: 8,
            pixel_origin: "top_left".into(),
            image_to_render: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        },
        observation_limits: ObservationLimits::default(),
        max_input_bytes: 256 * 1024 * 1024,
        limits: observation::HighlightLimits::default(),
    }
}
fn write_request(scratch: &Scratch, model: &ModelBinding, highlight: HighlightRequest) {
    let request = SelectionRequest {
        schema: "3dp/model-selection-request/1".into(),
        model: model.clone(),
        query: select::Query::All,
        options: select::SelectOptions::default(),
        store_limits: select_store::SelectionStoreLimits::default(),
        bindings: BTreeMap::new(),
        highlight: Some(highlight),
        max_elapsed_ms: 60_000,
    };
    fs::write(scratch.request(), serde_json::to_vec(&request).unwrap()).unwrap();
}
fn front() -> FaceRef {
    FaceRef {
        object: 0,
        mesh: 0,
        face: 0,
    }
}

#[test]
fn direct_highlight_rejects_unreferenced_invalid_face_table_before_any_selection_record() {
    let scratch = Scratch::new();
    let model = published_document(&scratch);
    let highlight = publish_view(
        &scratch,
        &model,
        vec![
            front(),
            FaceRef {
                object: 99,
                mesh: 0,
                face: 0,
            },
        ],
    );
    write_request(&scratch, &model, highlight);
    let error = select_from_request(
        &scratch.document(),
        Some(&model.revision),
        &scratch.request(),
        &ImportLimits::default(),
    )
    .unwrap_err();
    assert_eq!(error.code, "selection_conflict");
    assert_eq!(error.field.as_deref(), Some("face_table"));
    assert!(error.message.contains("entry 1"));
    assert!(!scratch.document().join("selections").exists());
}

#[test]
fn valid_highlight_publishes_one_bound_record_after_per_reader_budget_refusal() {
    let scratch = Scratch::new();
    let model = published_document(&scratch);
    let mut highlight = publish_view(&scratch, &model, vec![front()]);
    highlight.max_input_bytes = 1;
    write_request(&scratch, &model, highlight.clone());
    let error = select_from_request(
        &scratch.document(),
        None,
        &scratch.request(),
        &ImportLimits::default(),
    )
    .unwrap_err();
    assert_eq!(error.code, "observation_budget_exceeded");
    assert!(!scratch.document().join("selections").exists());

    highlight.max_input_bytes = 256 * 1024 * 1024;
    write_request(&scratch, &model, highlight);
    let result = select_from_request(
        &scratch.document(),
        None,
        &scratch.request(),
        &ImportLimits::default(),
    )
    .unwrap();
    let reference: select_store::SelectionRef =
        serde_json::from_value(result["selection"].clone()).unwrap();
    assert_eq!(reference.model, model);
    let (_, record) = select_store::resolve_handle(
        &scratch.document(),
        &reference.id,
        &select_store::SelectionStoreLimits::default(),
    )
    .unwrap();
    assert_eq!(record.membership_sha256, reference.membership_sha256);
    let picture = record.highlight.unwrap();
    let image_path = scratch.document().join(&picture.image.path);
    let png = fs::read(&image_path).unwrap();
    assert_eq!(crate::evidence::digest_bytes(&png), picture.image.sha256);
    assert_eq!(
        result["highlight"]["sha256"].as_str(),
        Some(picture.image.sha256.as_str())
    );
    assert_eq!(result["highlight"]["path"].as_str(), image_path.to_str());
    let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!(decoded.get_pixel(4, 68).0, [201, 40, 152, 255]);
    assert_eq!(decoded.get_pixel(0, 64).0, [0, 0, 0, 0]);
    let page = select_store::page_selection(
        &scratch.document(),
        &reference,
        0,
        8,
        &select_store::SelectionStoreLimits::default(),
    )
    .unwrap();
    assert_eq!(page.faces, vec![front()]);
    assert_eq!(
        fs::read_dir(scratch.document().join("selections"))
            .unwrap()
            .count(),
        1
    );
}
