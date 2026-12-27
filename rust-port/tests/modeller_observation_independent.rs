//! Independent saved-observation boundary tests for modeller::observation (root, unlinked).
//! Synthetic artifact tests: a hand-built RenderedView (no GPU) is published through the real
//! ObservationWriter and read back through read_sample. Every expected sample comes from the
//! literal arrays below. Geometry classification remains pick's job after read_sample.
//! Scratch; root integrates. Requires `--features model-render` (add_view is gated).
#![cfg(feature = "model-render")]

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use threedp_rs::modeller::camera::{Camera, Projection};
use threedp_rs::modeller::mesh::{IDENTITY, ModelResult};
use threedp_rs::modeller::observation::{
    BoundSample, ModelBinding, ObservationLimits, ObservationWriter, PresentedImage, read_sample,
};
use threedp_rs::modeller::render::{BackendInfo, RenderMode, RenderTimings, RenderedView};
use threedp_rs::modeller::spatial::FaceRef;

const W: u32 = 4;
const H: u32 = 2;
/// face_table[id - 1] = (object, mesh, face)
const TABLE: [(usize, usize, usize); 3] = [(0, 0, 0), (0, 0, 1), (2, 0, 1)];
/// Row-major from the top-left: row 0 = 1 2 0 3, row 1 = 2 1 0 0.
const IDS: [u32; 8] = [1, 2, 0, 3, 2, 1, 0, 0];
const DEPTH: [f32; 8] = [15.0, 15.0, 0.0, 20.0, 15.0, 15.0, 0.0, 0.0];
const IDENTITY_IMAGE: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn impl_sha() -> String {
    "a".repeat(64)
}

fn binding() -> ModelBinding {
    ModelBinding {
        document_id: "559db135-f97a-42c0-b0b0-7bfe816111d2".into(),
        revision: "r0001".into(),
        revision_sha256: "e4c9a9148c34110011b4442c07aabbd8a91772954a4fe4c52801aeb2adfa34bb".into(),
    }
}

fn camera(width: u32, height: u32) -> Camera {
    Camera {
        eye_mm: [2.0, 1.0, 20.0],
        target_mm: [2.0, 1.0, 0.0],
        up: [0.0, 1.0, 0.0],
        projection: Projection::Orthographic { width_mm: 4.0 },
        near_mm: 1.0,
        far_mm: 100.0,
        width,
        height,
        clip_planes: vec![],
    }
}

fn synthetic(
    width: u32,
    height: u32,
    table: Vec<FaceRef>,
    ids: Vec<u32>,
    depth: Vec<f32>,
) -> RenderedView {
    let n = (width * height) as usize;
    let rgba = (0..n)
        .flat_map(|i| {
            [
                (i * 30) as u8,
                255 - (i * 30) as u8,
                7,
                if ids.get(i) == Some(&0) { 0 } else { 255 },
            ]
        })
        .collect();
    let normals = ids
        .iter()
        .map(|&i| if i == 0 { [0.0; 3] } else { [0.0, 0.0, 1.0] })
        .collect();
    RenderedView {
        width,
        height,
        rgba,
        face_ids: ids,
        face_table: Arc::from(table),
        depth_mm: depth,
        normals_world: normals,
        camera: camera(width, height),
        mode: RenderMode::Neutral,
        world_to_clip: IDENTITY,
        camera_origin_mm: [2.0, 1.0, 20.0],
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

fn table() -> Vec<FaceRef> {
    TABLE
        .iter()
        .map(|&(object, mesh, face)| FaceRef { object, mesh, face })
        .collect()
}

fn view() -> RenderedView {
    synthetic(W, H, table(), IDS.to_vec(), DEPTH.to_vec())
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fm-observation-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(fs::canonicalize(&p).unwrap())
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

struct Published {
    dir: PathBuf,
    sha: String,
    png: PathBuf,
    finish: Value,
}

fn publish(root: &Path, name: &str) -> Published {
    let dir = root.join(name);
    let mut w = ObservationWriter::new(&dir, binding(), impl_sha(), ObservationLimits::default())
        .expect("writer");
    w.add_view("top", &view()).expect("add_view");
    let finish = w.finish().expect("finish");
    Published {
        dir,
        sha: finish["manifest_sha256"]
            .as_str()
            .expect("manifest_sha256")
            .to_string(),
        png: PathBuf::from(
            finish["views"][0]["image"]
                .as_str()
                .expect("views[0].image"),
        ),
        finish,
    }
}

fn presented(path: &Path) -> PresentedImage {
    PresentedImage {
        path: path.to_path_buf(),
        width: W,
        height: H,
        pixel_origin: "top_left".into(),
        image_to_render: IDENTITY_IMAGE,
    }
}

fn read(p: &Published, image: &PresentedImage, pixel: [u32; 2]) -> ModelResult<BoundSample> {
    read_sample(
        &p.dir,
        &p.sha,
        &binding(),
        "top",
        image,
        pixel,
        &ObservationLimits::default(),
    )
}

fn manifest(p: &Published) -> Value {
    serde_json::from_slice(&fs::read(p.dir.join("observation.json")).unwrap()).unwrap()
}

/// Rewrite the manifest and return its new digest (a different, self-consistent observation).
fn rewrite_manifest(p: &Published, edit: impl FnOnce(&mut Value)) -> String {
    let mut m = manifest(p);
    edit(&mut m);
    let bytes = serde_json::to_vec_pretty(&m).unwrap();
    fs::write(p.dir.join("observation.json"), &bytes).unwrap();
    sha(&bytes)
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

const CONFLICT: (&str, i32) = ("observation_conflict", 5);
const INVALID: (&str, i32) = ("invalid_observation", 2);
const BUDGET: (&str, i32) = ("observation_budget_exceeded", 1);

fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(tree(&path));
        } else {
            out.push((
                path.to_string_lossy().into_owned(),
                fs::read(&path).unwrap(),
            ));
        }
    }
    out.sort();
    out
}

// ================================================================= positive

#[test]
fn published_artifacts_encode_the_exact_buffers_and_every_pixel_reads_back() {
    let s = Scratch::new();
    let p = publish(&s.0, "obs");
    assert!(
        s.pending().is_empty(),
        "staging left behind: {:?}",
        s.pending()
    );

    // Manifest digest is the file's digest; the report binds model, image and frame.
    let manifest_bytes = fs::read(p.dir.join("observation.json")).unwrap();
    assert_eq!(p.sha, sha(&manifest_bytes));
    assert_eq!(p.finish["model"], serde_json::to_value(binding()).unwrap());
    let v = &p.finish["views"][0];
    assert_eq!(
        (v["id"].as_str(), v["width"].as_u64(), v["height"].as_u64()),
        (Some("top"), Some(4), Some(2))
    );
    assert_eq!(
        v["image_sha256"].as_str(),
        Some(sha(&fs::read(&p.png).unwrap()).as_str())
    );
    assert_eq!(v["pixel_origin"], "top_left");
    assert_eq!(p.finish["geometry_checks"], "unchecked");

    // Artifact encodings, independently decoded.
    let m = manifest(&p);
    let rec = &m["views"][0];
    let blob = |k: &str| {
        let path = rec[k]["path"].as_str().unwrap();
        let bytes = fs::read(p.dir.join(path)).unwrap();
        assert_eq!(rec[k]["sha256"].as_str(), Some(sha(&bytes).as_str()), "{k}");
        assert_eq!(
            rec[k]["byte_length"].as_u64(),
            Some(bytes.len() as u64),
            "{k}"
        );
        assert!(
            path.starts_with(&format!("blobs/{}.", sha(&bytes))),
            "{k}: {path}"
        );
        bytes
    };
    assert_eq!(
        blob("face_ids"),
        IDS.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>()
    );
    assert_eq!(
        blob("depth_mm"),
        DEPTH
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>()
    );
    let faces: Vec<u8> = TABLE
        .iter()
        .flat_map(|&(o, m, f)| [o as u64, m as u64, f as u64])
        .flat_map(u64::to_le_bytes)
        .collect();
    assert_eq!(blob("face_table"), faces);
    assert_eq!(rec["face_count"].as_u64(), Some(3));
    let normals: Vec<u8> = IDS
        .iter()
        .flat_map(|&i| if i == 0 { [0.0f32; 3] } else { [0.0, 0.0, 1.0] })
        .flat_map(f32::to_le_bytes)
        .collect();
    assert_eq!(blob("normals_world"), normals);
    let png = blob("colour");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(
        (&png[16..20], &png[20..24]),
        (&4u32.to_be_bytes()[..], &2u32.to_be_bytes()[..])
    );

    // The published directory holds exactly the manifest and the referenced blobs.
    let referenced: BTreeSet<String> = [
        "colour",
        "face_ids",
        "depth_mm",
        "normals_world",
        "face_table",
    ]
    .iter()
    .map(|k| {
        rec[k]["path"]
            .as_str()
            .unwrap()
            .trim_start_matches("blobs/")
            .to_string()
    })
    .collect();
    let present: BTreeSet<String> = fs::read_dir(p.dir.join("blobs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into())
        .collect();
    assert_eq!(present, referenced);

    // Every pixel reads back exactly what was rendered.
    for (i, (&id, &d)) in IDS.iter().zip(&DEPTH).enumerate() {
        let pixel = [i as u32 % W, i as u32 / W];
        let got = read(&p, &presented(&p.png), pixel).expect("bound sample");
        let face = got.saved.face.map(|f| (f.object, f.mesh, f.face));
        if id == 0 {
            assert_eq!((face, got.saved.depth_mm), (None, None), "pixel {pixel:?}");
        } else {
            assert_eq!(face, Some(TABLE[id as usize - 1]), "pixel {pixel:?}");
            assert_eq!(got.saved.depth_mm, Some(d as f64), "pixel {pixel:?}");
        }
        assert_eq!(got.camera, camera(W, H));
        assert_eq!(got.implementation_sha256, impl_sha());
    }

    // A byte-identical copy of the original image elsewhere is the same presented image.
    let copy = s.0.join("presented-copy.png");
    fs::copy(&p.png, &copy).unwrap();
    let got = read(&p, &presented(&copy), [3, 0]).unwrap();
    assert_eq!(
        got.saved.face.map(|f| (f.object, f.mesh, f.face)),
        Some((2, 0, 1))
    );
    assert_eq!(got.saved.depth_mm, Some(20.0));
}

// ================================================================= model / manifest binding

#[test]
fn another_revision_document_or_revision_digest_is_a_conflict() {
    let s = Scratch::new();
    let p = publish(&s.0, "obs");
    let image = presented(&p.png);
    let other = [
        ModelBinding {
            revision: "r0002".into(),
            ..binding()
        },
        ModelBinding {
            document_id: "00000000-0000-4000-8000-000000000000".into(),
            ..binding()
        },
        ModelBinding {
            revision_sha256: "0".repeat(64),
            ..binding()
        },
    ];
    for b in other {
        let r = read_sample(
            &p.dir,
            &p.sha,
            &b,
            "top",
            &image,
            [0, 0],
            &ObservationLimits::default(),
        );
        assert_eq!(
            refused(r, CONFLICT.0, CONFLICT.1).as_deref(),
            Some("revision"),
            "{b:?}"
        );
    }
    let malformed = ModelBinding {
        revision: "r1".into(),
        ..binding()
    };
    let r = read_sample(
        &p.dir,
        &p.sha,
        &malformed,
        "top",
        &image,
        [0, 0],
        &ObservationLimits::default(),
    );
    refused(r, INVALID.0, INVALID.1);
}

#[test]
fn manifest_digest_and_manifest_bytes_are_bound() {
    let s = Scratch::new();
    let p = publish(&s.0, "obs");
    let image = presented(&p.png);
    let lim = ObservationLimits::default();
    let r = read_sample(
        &p.dir,
        &"0".repeat(64),
        &binding(),
        "top",
        &image,
        [0, 0],
        &lim,
    );
    assert_eq!(
        refused(r, CONFLICT.0, CONFLICT.1).as_deref(),
        Some("manifest_sha256")
    );
    let r = read_sample(
        &p.dir,
        "not-a-digest",
        &binding(),
        "top",
        &image,
        [0, 0],
        &lim,
    );
    refused(r, INVALID.0, INVALID.1);
    // One appended byte, original digest.
    let mut bytes = fs::read(p.dir.join("observation.json")).unwrap();
    bytes.push(b'\n');
    fs::write(p.dir.join("observation.json"), bytes).unwrap();
    refused(read(&p, &image, [0, 0]), CONFLICT.0, CONFLICT.1);
}

#[test]
fn self_consistent_but_invalid_manifests_are_still_refused() {
    let s = Scratch::new();
    let cases: Vec<(&str, Box<dyn Fn(&mut Value)>)> = vec![
        (
            "duplicate view",
            Box::new(|m: &mut Value| {
                let v = m["views"][0].clone();
                m["views"].as_array_mut().unwrap().push(v);
            }),
        ),
        (
            "non-identity transform",
            Box::new(|m: &mut Value| m["views"][0]["image_to_render"][0][0] = 2.0.into()),
        ),
        (
            "bottom-left origin",
            Box::new(|m: &mut Value| m["views"][0]["pixel_origin"] = "bottom_left".into()),
        ),
        (
            "face_count disagrees with table bytes",
            Box::new(|m: &mut Value| m["views"][0]["face_count"] = 4.into()),
        ),
        (
            "artifact path not content-addressed",
            Box::new(|m: &mut Value| {
                m["views"][0]["depth_mm"]["path"] = "blobs/depth.f32le".into()
            }),
        ),
        (
            "unknown field",
            Box::new(|m: &mut Value| m["extra"] = true.into()),
        ),
        (
            "other schema",
            Box::new(|m: &mut Value| m["schema"] = "3dp/model-observation/2".into()),
        ),
        (
            "camera/image disagree",
            Box::new(|m: &mut Value| m["views"][0]["camera"]["width"] = 5.into()),
        ),
    ];
    for (i, (what, edit)) in cases.into_iter().enumerate() {
        let mut p = publish(&s.0, &format!("obs-{i}"));
        p.sha = rewrite_manifest(&p, edit);
        let r = read(&p, &presented(&p.png), [0, 0]);
        assert!(r.is_err(), "{what}: accepted");
        let e = r.unwrap_err();
        assert!(
            [INVALID, CONFLICT, BUDGET].contains(&(e.code.as_str(), e.exit_code)),
            "{what}: unrelated refusal {} {}",
            e.code,
            e.message
        );
    }
}

#[test]
fn saved_id_depth_and_face_table_inconsistencies_are_refused_on_read() {
    // Rewrite one pixel of an artifact with a valid content address, as a forged observation.
    fn forge(p: &mut Published, kind: &str, ext: &str, index: usize, value: [u8; 4]) {
        let m = manifest(p);
        let old = p.dir.join(m["views"][0][kind]["path"].as_str().unwrap());
        let mut bytes = fs::read(old).unwrap();
        bytes[index * 4..index * 4 + 4].copy_from_slice(&value);
        let digest = sha(&bytes);
        let path = format!("blobs/{digest}.{ext}");
        fs::write(p.dir.join(&path), &bytes).unwrap();
        p.sha = rewrite_manifest(p, |m| {
            m["views"][0][kind]["path"] = path.clone().into();
            m["views"][0][kind]["sha256"] = digest.clone().into();
        });
    }
    let s = Scratch::new();
    // Pixel (0,0): id 4 beyond the 3-entry table.
    let mut p = publish(&s.0, "a");
    forge(&mut p, "face_ids", "u32le", 0, 4u32.to_le_bytes());
    assert_eq!(
        refused(read(&p, &presented(&p.png), [0, 0]), INVALID.0, INVALID.1).as_deref(),
        Some("buffers")
    );
    // Background pixel (2,0) with depth 5.
    let mut p = publish(&s.0, "b");
    forge(&mut p, "depth_mm", "f32le", 2, 5.0f32.to_le_bytes());
    assert_eq!(
        refused(read(&p, &presented(&p.png), [2, 0]), INVALID.0, INVALID.1).as_deref(),
        Some("buffers")
    );
    // Face pixel (0,0) with depth 0, and with NaN depth.
    for (name, d) in [("c", 0.0f32), ("d", f32::NAN), ("e", -1.0)] {
        let mut p = publish(&s.0, name);
        forge(&mut p, "depth_mm", "f32le", 0, d.to_le_bytes());
        refused(read(&p, &presented(&p.png), [0, 0]), INVALID.0, INVALID.1);
    }
}

// ================================================================= artifacts

#[test]
fn any_changed_artifact_is_refused_even_for_background_pixels() {
    let s = Scratch::new();
    for (i, kind) in [
        "colour",
        "face_ids",
        "depth_mm",
        "normals_world",
        "face_table",
    ]
    .iter()
    .enumerate()
    {
        let p = publish(&s.0, &format!("obs-{i}"));
        let path = p
            .dir
            .join(manifest(&p)["views"][0][kind]["path"].as_str().unwrap());
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        fs::write(&path, &bytes).unwrap();
        for pixel in [[0, 0], [2, 0]] {
            let r = read(&p, &presented(&p.png), pixel);
            refused(r, CONFLICT.0, CONFLICT.1);
        }
    }
    // Truncation is a changed artifact too.
    let p = publish(&s.0, "truncated");
    let path = p.dir.join(
        manifest(&p)["views"][0]["face_ids"]["path"]
            .as_str()
            .unwrap(),
    );
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() - 4]).unwrap();
    refused(read(&p, &presented(&p.png), [0, 0]), CONFLICT.0, CONFLICT.1);
}

// ================================================================= presented image

#[test]
fn resized_reoriented_transformed_or_substituted_images_are_refused() {
    let s = Scratch::new();
    let p = publish(&s.0, "obs");
    let base = presented(&p.png);
    let bad = [
        PresentedImage {
            width: 2,
            ..base.clone()
        },
        PresentedImage {
            height: 1,
            ..base.clone()
        },
        PresentedImage {
            pixel_origin: "bottom_left".into(),
            ..base.clone()
        },
        PresentedImage {
            image_to_render: [[0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 1.0]],
            ..base.clone()
        },
        PresentedImage {
            image_to_render: [[1.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            ..base.clone()
        },
    ];
    for image in &bad {
        assert_eq!(
            refused(read(&p, image, [0, 0]), CONFLICT.0, CONFLICT.1).as_deref(),
            Some("image"),
            "{image:?}"
        );
    }
    // A genuinely resized PNG claimed at the original size, and a same-size re-encode.
    let resized = s.0.join("resized.png");
    image::RgbaImage::from_raw(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255])
        .unwrap()
        .save(&resized)
        .unwrap();
    refused(
        read(&p, &presented(&resized), [0, 0]),
        CONFLICT.0,
        CONFLICT.1,
    );
    let reencoded = s.0.join("reencoded.png");
    image::RgbaImage::from_raw(W, H, view().rgba)
        .unwrap()
        .save(&reencoded)
        .unwrap();
    if fs::read(&reencoded).unwrap() != fs::read(&p.png).unwrap() {
        refused(
            read(&p, &presented(&reencoded), [0, 0]),
            CONFLICT.0,
            CONFLICT.1,
        );
    }
    // A symlink to the original is not a regular presented file.
    #[cfg(unix)]
    {
        let link = s.0.join("link.png");
        std::os::unix::fs::symlink(&p.png, &link).unwrap();
        assert!(read(&p, &presented(&link), [0, 0]).is_err());
    }
    // Pixels outside the original image.
    for pixel in [[W, 0], [0, H], [u32::MAX, 0]] {
        assert_eq!(
            refused(read(&p, &base, pixel), INVALID.0, INVALID.1).as_deref(),
            Some("pixel")
        );
    }
    // Unknown view.
    let r = read_sample(
        &p.dir,
        &p.sha,
        &binding(),
        "side",
        &base,
        [0, 0],
        &ObservationLimits::default(),
    );
    refused(r, INVALID.0, INVALID.1);
}

// ================================================================= writer boundaries

#[test]
fn malformed_rendered_buffers_are_refused_before_any_view_is_recorded() {
    let s = Scratch::new();
    let dest = s.0.join("obs");
    let mut w =
        ObservationWriter::new(&dest, binding(), impl_sha(), ObservationLimits::default()).unwrap();
    let with = |f: &dyn Fn(&mut RenderedView)| {
        let mut v = view();
        f(&mut v);
        v
    };
    let cases: Vec<(&str, RenderedView)> = vec![
        ("id beyond face table", with(&|v| v.face_ids[0] = 4)),
        ("background with depth", with(&|v| v.depth_mm[2] = 1.0)),
        ("face with zero depth", with(&|v| v.depth_mm[0] = 0.0)),
        ("face with negative depth", with(&|v| v.depth_mm[0] = -1.0)),
        ("NaN depth", with(&|v| v.depth_mm[0] = f32::NAN)),
        ("infinite depth", with(&|v| v.depth_mm[0] = f32::INFINITY)),
        ("NaN normal", with(&|v| v.normals_world[0][1] = f32::NAN)),
        (
            "short id buffer",
            with(&|v| {
                v.face_ids.pop();
            }),
        ),
        (
            "short rgba",
            with(&|v| {
                v.rgba.pop();
            }),
        ),
        ("long depth", with(&|v| v.depth_mm.push(0.0))),
        (
            "short normals",
            with(&|v| {
                v.normals_world.pop();
            }),
        ),
        ("camera/image size disagree", with(&|v| v.camera.width = 5)),
        (
            "invalid camera basis",
            with(&|v| v.camera.up = [0.0, 0.0, 1.0]),
        ),
    ];
    // A fresh writer per case: after any failure the writer is poisoned, so reusing one would
    // let every later case pass on the poison rather than on its own validation.
    let fresh = |name: &str| {
        ObservationWriter::new(
            &s.0.join(name),
            binding(),
            impl_sha(),
            ObservationLimits::default(),
        )
        .unwrap()
    };
    for (i, (what, v)) in cases.iter().enumerate() {
        let mut one = fresh(&format!("case-{i}"));
        let e = one.add_view("top", v).expect_err(what);
        assert_ne!(
            e.message, "Observation already contains a failed operation.",
            "{what}"
        );
        refused(one.finish(), INVALID.0, INVALID.1);
    }
    let long = "x".repeat(65);
    for (i, id) in ["", "has space", "../x", long.as_str()]
        .into_iter()
        .enumerate()
    {
        let mut one = fresh(&format!("id-{i}"));
        refused(one.add_view(id, &view()), INVALID.0, INVALID.1);
    }
    // Poisoned: after a failure even a valid view is refused, and finish publishes nothing.
    refused(w.add_view("top", &cases[0].1), INVALID.0, INVALID.1);
    refused(w.add_view("ok", &view()), INVALID.0, INVALID.1);
    refused(w.finish(), INVALID.0, INVALID.1);
    assert!(!dest.exists());
    for i in 0..cases.len() {
        assert!(!s.0.join(format!("case-{i}")).exists());
    }
    assert!(s.pending().is_empty(), "{:?}", s.pending());
}

#[test]
fn duplicate_views_and_existing_destinations_are_refused_without_replacement() {
    let s = Scratch::new();
    let dest = s.0.join("dup");
    let mut w =
        ObservationWriter::new(&dest, binding(), impl_sha(), ObservationLimits::default()).unwrap();
    w.add_view("top", &view()).unwrap();
    assert_eq!(
        refused(w.add_view("top", &view()), INVALID.0, INVALID.1).as_deref(),
        Some("view")
    );
    drop(w);
    assert!(!dest.exists() && s.pending().is_empty());

    // Existing observation: new() refuses and nothing changes.
    let p = publish(&s.0, "obs");
    let before = tree(&p.dir);
    let r = ObservationWriter::new(&p.dir, binding(), impl_sha(), ObservationLimits::default());
    refused(r.map(|_| ()), CONFLICT.0, CONFLICT.1);
    assert_eq!(tree(&p.dir), before);

    // Destination appears between new() and finish(): refused, the newcomer is untouched.
    let raced = s.0.join("raced");
    let mut w = ObservationWriter::new(&raced, binding(), impl_sha(), ObservationLimits::default())
        .unwrap();
    w.add_view("top", &view()).unwrap();
    fs::create_dir(&raced).unwrap();
    fs::write(raced.join("marker"), b"someone else").unwrap();
    refused(w.finish(), CONFLICT.0, CONFLICT.1);
    assert_eq!(fs::read(raced.join("marker")).unwrap(), b"someone else");
    assert_eq!(fs::read_dir(&raced).unwrap().count(), 1);
    assert!(s.pending().is_empty(), "{:?}", s.pending());
}

#[test]
fn exhausted_budgets_publish_nothing_and_leave_no_staging() {
    let s = Scratch::new();
    let limited = |l: ObservationLimits, name: &str| {
        ObservationWriter::new(&s.0.join(name), binding(), impl_sha(), l).expect("writer")
    };
    let mut w = limited(
        ObservationLimits {
            max_output_bytes: 64,
            ..Default::default()
        },
        "bytes",
    );
    refused(w.add_view("top", &view()), BUDGET.0, BUDGET.1);
    drop(w);
    let mut w = limited(
        ObservationLimits {
            max_views: 1,
            ..Default::default()
        },
        "views",
    );
    w.add_view("a", &view()).unwrap();
    refused(w.add_view("b", &view()), BUDGET.0, BUDGET.1);
    drop(w);
    let mut w = limited(
        ObservationLimits {
            max_pixels: 7,
            ..Default::default()
        },
        "pixels",
    );
    refused(w.add_view("top", &view()), BUDGET.0, BUDGET.1);
    drop(w);
    let mut w = limited(
        ObservationLimits {
            max_faces: 2,
            ..Default::default()
        },
        "faces",
    );
    refused(w.add_view("top", &view()), BUDGET.0, BUDGET.1);
    drop(w);
    let mut w = limited(
        ObservationLimits {
            max_manifest_bytes: 16,
            ..Default::default()
        },
        "manifest",
    );
    w.add_view("top", &view()).unwrap();
    refused(w.finish(), BUDGET.0, BUDGET.1);
    for name in ["bytes", "views", "pixels", "faces", "manifest"] {
        assert!(!s.0.join(name).exists(), "{name} was published");
    }
    assert!(s.pending().is_empty(), "{:?}", s.pending());
    for l in [
        ObservationLimits {
            max_output_bytes: 0,
            ..Default::default()
        },
        ObservationLimits {
            max_views: 0,
            ..Default::default()
        },
        ObservationLimits {
            max_manifest_bytes: 0,
            ..Default::default()
        },
    ] {
        let r = ObservationWriter::new(&s.0.join("zero"), binding(), impl_sha(), l);
        refused(r.map(|_| ()), INVALID.0, INVALID.1);
    }
    let r = ObservationWriter::new(
        &s.0.join("impl"),
        binding(),
        "short".into(),
        ObservationLimits::default(),
    );
    refused(r.map(|_| ()), INVALID.0, INVALID.1);

    // Read-side budgets refuse rather than truncate.
    let p = publish(&s.0, "obs");
    for l in [
        ObservationLimits {
            max_pixels: 7,
            ..Default::default()
        },
        ObservationLimits {
            max_faces: 2,
            ..Default::default()
        },
        ObservationLimits {
            max_manifest_bytes: 16,
            ..Default::default()
        },
        ObservationLimits {
            max_output_bytes: 16,
            ..Default::default()
        },
    ] {
        let r = read_sample(
            &p.dir,
            &p.sha,
            &binding(),
            "top",
            &presented(&p.png),
            [0, 0],
            &l,
        );
        refused(r, BUDGET.0, BUDGET.1);
    }
}

#[test]
fn a_view_that_fails_mid_write_leaves_no_unreferenced_or_pending_blob_in_a_later_publication() {
    // "small" fits; "big" (64×64 background) writes its PNG, then its 16 KiB ID buffer
    // exceeds the remaining budget. Either the writer refuses to finish after the failure,
    // or the published directory contains only what its manifest references.
    let s = Scratch::new();
    let dest = s.0.join("obs");
    let limits = ObservationLimits {
        max_output_bytes: 8192,
        ..Default::default()
    };
    let mut w = ObservationWriter::new(&dest, binding(), impl_sha(), limits).unwrap();
    w.add_view("small", &view()).unwrap();
    let mut big = synthetic(64, 64, vec![], vec![0; 4096], vec![0.0; 4096]);
    // Uniform background: its PNG stays tiny, so the failure lands on the 16 KiB ID buffer
    // and finish() still fits the budget, exposing any leftover blob.
    big.rgba = vec![0; 64 * 64 * 4];
    refused(w.add_view("big", &big), BUDGET.0, BUDGET.1);
    match w.finish() {
        Err(_) => assert!(!dest.exists()),
        Ok(_) => {
            let m: Value =
                serde_json::from_slice(&fs::read(dest.join("observation.json")).unwrap()).unwrap();
            let referenced: BTreeSet<String> = m["views"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|v| {
                    [
                        "colour",
                        "face_ids",
                        "depth_mm",
                        "normals_world",
                        "face_table",
                    ]
                    .map(|k| {
                        v[k]["path"]
                            .as_str()
                            .unwrap()
                            .trim_start_matches("blobs/")
                            .to_string()
                    })
                })
                .collect();
            let present: BTreeSet<String> = fs::read_dir(dest.join("blobs"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into())
                .collect();
            assert_eq!(
                present, referenced,
                "unreferenced or pending blobs were published"
            );
        }
    }
    assert!(s.pending().is_empty(), "{:?}", s.pending());
}
