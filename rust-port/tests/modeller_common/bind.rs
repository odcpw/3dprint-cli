//! Strict readers for the FM04 aggregate report (wave2-opus1-api.md) and the Sol1
//! RenderedView (wave2-sol1-api.md). A missing section or field panics: absence can
//! never satisfy an adverse expectation.
#![allow(dead_code)]

use serde_json::Value;
use threedp_rs::modeller::check::{CheckOptions, ShellScope, check_asset};
use threedp_rs::modeller::mesh::ModelAsset;

/// Run the aggregate check; any ModelError is a test failure (budgets must be reports).
pub fn check_with(asset: &ModelAsset, configure: impl FnOnce(&mut CheckOptions)) -> Value {
    let mut options = CheckOptions::default();
    configure(&mut options);
    let report = check_asset(asset, &options)
        .unwrap_or_else(|e| panic!("check_asset refused: {} {}", e.code, e.message));
    serde_json::to_value(&report).expect("CheckReport serializes")
}

pub fn check_scoped(asset: &ModelAsset, scope: ShellScope) -> Value {
    check_with(asset, |o| o.scope = scope)
}

fn lower(v: &Value, what: &str) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("{what} missing or not a string: {v}"))
        .to_ascii_lowercase()
}

/// The one section named `name` (CheckName snake_case).
pub fn section<'a>(report: &'a Value, name: &str) -> &'a Value {
    let checks = report["checks"]
        .as_array()
        .unwrap_or_else(|| panic!("report has no checks array: {report}"));
    let found: Vec<&Value> = checks
        .iter()
        .filter(|c| c["check"].as_str() == Some(name))
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected exactly one {name} section: {report}"
    );
    found[0]
}

/// "completed" | "failed" | "unchecked".
pub fn status(report: &Value, name: &str) -> String {
    lower(&section(report, name)["status"], &format!("{name}.status"))
}

pub fn count(report: &Value, name: &str, field: &str) -> u64 {
    section(report, name)[field]
        .as_u64()
        .unwrap_or_else(|| panic!("{name}.{field} missing: {report}"))
}

pub fn reason(report: &Value, name: &str) -> String {
    section(report, name)["reason"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// Completed over its whole declared coverage with no findings or inconclusive items.
pub fn section_clear(report: &Value, name: &str) -> bool {
    status(report, name) == "completed"
        && count(report, name, "findings") == 0
        && count(report, name, "inconclusive") == 0
        && count(report, name, "covered") == count(report, name, "total")
}

/// (object, face) of every FaceRef in a section's located examples.
pub fn faces(report: &Value, name: &str) -> Vec<(u64, u64)> {
    let examples = section(report, name)["examples"]
        .as_array()
        .unwrap_or_else(|| panic!("{name}.examples missing: {report}"));
    let mut out: Vec<(u64, u64)> = examples
        .iter()
        .flat_map(|e| {
            e["faces"]
                .as_array()
                .unwrap_or_else(|| panic!("finding without faces: {e}"))
                .iter()
        })
        .map(|f| {
            (
                f["object"].as_u64().expect("FaceRef.object"),
                f["face"].as_u64().expect("FaceRef.face"),
            )
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// verdict "clear", all_clear true, and every published section completed over full coverage.
pub fn all_clear(report: &Value) -> bool {
    let flag = report["all_clear"]
        .as_bool()
        .unwrap_or_else(|| panic!("all_clear missing: {report}"));
    let verdict = lower(&report["verdict"], "verdict");
    let sections_clear = CHECK_NAMES.iter().all(|c| section_clear(report, c));
    // The flag, the verdict and the sections must agree; a disagreement is itself a defect.
    assert_eq!(
        flag,
        verdict == "clear",
        "all_clear/verdict disagree: {report}"
    );
    assert_eq!(
        flag, sections_clear,
        "all_clear/sections disagree: {report}"
    );
    flag
}

pub const CHECK_NAMES: [&str; 8] = [
    "degenerate_faces",
    "duplicate_faces",
    "boundary_edges",
    "nonmanifold_edges",
    "nonmanifold_vertices",
    "winding_coherence",
    "shell_orientation",
    "intersections",
];

/// Shell records sorted by nesting depth: (closed, orientation, nesting_depth, signed volume).
pub fn shells(report: &Value) -> Vec<(bool, String, u64, f64)> {
    let mut s: Vec<(bool, String, u64, f64)> = report["shells"]
        .as_array()
        .unwrap_or_else(|| panic!("shells missing: {report}"))
        .iter()
        .map(|r| {
            (
                r["closed"].as_bool().expect("ShellRecord.closed"),
                lower(&r["orientation"], "ShellRecord.orientation"),
                r["nesting_depth"]
                    .as_u64()
                    .expect("ShellRecord.nesting_depth"),
                r["signed_volume_mm3"]
                    .as_f64()
                    .expect("ShellRecord.signed_volume_mm3"),
            )
        })
        .collect();
    s.sort_by(|a, b| a.2.cmp(&b.2).then(a.3.total_cmp(&b.3)));
    s
}

#[cfg(feature = "model-render")]
pub mod render {
    //! Bound to wave2-sol1-api.md: face_ids 0 = background else face_table[id-1];
    //! depth_mm 0 = background. IDs and depth are decoded independently so that an
    //! inconsistent buffer (ID without depth, depth on background) fails the tests.
    use threedp_rs::modeller::camera::Camera;
    use threedp_rs::modeller::mesh::ModelAsset;
    use threedp_rs::modeller::render::{RenderLimits, RenderMode, Renderer};

    pub struct View {
        pub width: u32,
        pub height: u32,
        /// (object, mesh, face) per pixel, row-major from the top-left; None is background.
        pub ids: Vec<Option<(usize, usize, usize)>>,
        /// Camera-forward millimetres; None is background.
        pub depth: Vec<Option<f32>>,
        pub backend: String,
    }

    pub fn render(asset: &ModelAsset, camera: &Camera) -> View {
        let mut renderer = Renderer::new(&RenderLimits::default()).expect(
            "model-render enabled: an actual offscreen device is required; this is not a skip",
        );
        let scene = renderer.prepare(asset).expect("prepare");
        let out = renderer
            .render(&scene, camera, RenderMode::Neutral)
            .expect("render");
        let pixels = (out.width * out.height) as usize;
        assert_eq!(out.face_ids.len(), pixels, "face_ids length");
        assert_eq!(out.depth_mm.len(), pixels, "depth_mm length");
        assert_eq!(out.rgba.len(), 4 * pixels, "rgba length");
        let ids = out
            .face_ids
            .iter()
            .map(|&id| {
                (id != 0).then(|| {
                    let f = out.face_table.get(id as usize - 1).unwrap_or_else(|| {
                        panic!(
                            "face id {id} outside face_table of {}",
                            out.face_table.len()
                        )
                    });
                    (f.object, f.mesh, f.face)
                })
            })
            .collect();
        let depth = out
            .depth_mm
            .iter()
            .map(|&d| {
                assert!(
                    d.is_finite() && d >= 0.0,
                    "depth {d} is not a camera-forward distance"
                );
                (d != 0.0).then_some(d)
            })
            .collect();
        assert!(!out.backend.backend.is_empty() && !out.backend.name.is_empty());
        View {
            width: out.width,
            height: out.height,
            ids,
            depth,
            backend: format!("{} ({})", out.backend.backend, out.backend.name),
        }
    }
}
