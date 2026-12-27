//! `3dp model feedback` against REAL offline QIDI Studio slices of real checked exports.
//!
//! The planted part is generated here from literal geometry, imported, named and exported
//! through the modeller CLI, then sliced with the existing `3dp slice --route qidi` route.
//! Expected locations are the literal design coordinates below; nothing is read back from
//! the implementation to form an expectation. QIDI Studio must be available (the machine
//! profile's engine); without it the tests fail unless FMODELLER_ALLOW_NO_QIDI=1 is set,
//! in which case they say so and stop.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_threedp-rs");
/// Q2 outer-wall line width in the repository's figurine process (also read by feedback
/// from the slice itself); the acceptance tolerance for XY locations.
const LINE_WIDTH: f64 = 0.42;
const LAYER: f64 = 0.16;

// ------------------------------------------------------------------ geometry (literal design)
//
// Body: an XZ outline extruded over y in [0,10]: a 20 mm block with a 60-degree
// (from vertical) ledge underside from (x 20, z 3.54) to (x 26, z 7), a post at x 0..4,
// an arm at z 18..20 over x 0..16 and a nub hanging from the arm at x 12..14 down to z 13.
const BODY: [[f64; 2]; 14] = [
    [0.0, 0.0],
    [20.0, 0.0],
    [20.0, 3.54],
    [26.0, 7.0],
    [26.0, 8.0],
    [4.0, 8.0],
    [4.0, 18.0],
    [12.0, 18.0],
    [12.0, 13.0],
    [14.0, 13.0],
    [14.0, 18.0],
    [16.0, 18.0],
    [16.0, 20.0],
    [0.0, 20.0],
];
// Pin: a free-standing 0.8 x 0.8 mm column x 30..30.8, y 4.6..5.4, z 0..8 under a 3 x 3 x 0.8
// mm cap (x 28.9..31.9, y 3.5..6.5, z 8..8.8). Wall: 0.6 mm plate x -10.6..-10, y 0..10, z 0..6.
// Fin: 0.3 mm plate x -14.3..-14, y 0..10, z 0..6 (below what QIDI's classic walls print).

type Tri = [[f64; 3]; 3];

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn tri(out: &mut Vec<Tri>, a: [f64; 3], b: [f64; 3], c: [f64; 3], normal: [f64; 3]) {
    let n = cross(sub(b, a), sub(c, a));
    let d = n[0] * normal[0] + n[1] * normal[1] + n[2] * normal[2];
    out.push(if d < 0.0 { [a, c, b] } else { [a, b, c] });
}
fn quad(out: &mut Vec<Tri>, q: [[f64; 3]; 4], normal: [f64; 3]) {
    tri(out, q[0], q[1], q[2], normal);
    tri(out, q[0], q[2], q[3], normal);
}

/// Boundary quads of occupied cells of a rectilinear grid: a closed, conforming surface.
fn voxels(out: &mut Vec<Tri>, xs: &[f64], ys: &[f64], zs: &[f64], occ: impl Fn(usize, usize, usize) -> bool) {
    let (nx, ny, nz) = (xs.len() - 1, ys.len() - 1, zs.len() - 1);
    let o = |i: i64, j: i64, k: i64| {
        i >= 0 && j >= 0 && k >= 0 && (i as usize) < nx && (j as usize) < ny && (k as usize) < nz
            && occ(i as usize, j as usize, k as usize)
    };
    for i in 0..nx as i64 {
        for j in 0..ny as i64 {
            for k in 0..nz as i64 {
                if !o(i, j, k) {
                    continue;
                }
                let (x0, x1) = (xs[i as usize], xs[i as usize + 1]);
                let (y0, y1) = (ys[j as usize], ys[j as usize + 1]);
                let (z0, z1) = (zs[k as usize], zs[k as usize + 1]);
                if !o(i - 1, j, k) {
                    quad(out, [[x0, y0, z0], [x0, y1, z0], [x0, y1, z1], [x0, y0, z1]], [-1.0, 0.0, 0.0]);
                }
                if !o(i + 1, j, k) {
                    quad(out, [[x1, y0, z0], [x1, y1, z0], [x1, y1, z1], [x1, y0, z1]], [1.0, 0.0, 0.0]);
                }
                if !o(i, j - 1, k) {
                    quad(out, [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]], [0.0, -1.0, 0.0]);
                }
                if !o(i, j + 1, k) {
                    quad(out, [[x0, y1, z0], [x1, y1, z0], [x1, y1, z1], [x0, y1, z1]], [0.0, 1.0, 0.0]);
                }
                if !o(i, j, k - 1) {
                    quad(out, [[x0, y0, z0], [x1, y0, z0], [x1, y1, z0], [x0, y1, z0]], [0.0, 0.0, -1.0]);
                }
                if !o(i, j, k + 1) {
                    quad(out, [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]], [0.0, 0.0, 1.0]);
                }
            }
        }
    }
}

/// Ear clipping of a counter-clockwise simple polygon without collinear vertices.
fn ear_clip(p: &[[f64; 2]]) -> Vec<[usize; 3]> {
    let orient = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    let mut idx: Vec<usize> = (0..p.len()).collect();
    let mut out = Vec::new();
    while idx.len() > 3 {
        let n = idx.len();
        let ear = (0..n)
            .find(|&e| {
                let (i0, i1, i2) = (idx[(e + n - 1) % n], idx[e], idx[(e + 1) % n]);
                orient(p[i0], p[i1], p[i2]) > 0.0
                    && !idx.iter().filter(|&&j| j != i0 && j != i1 && j != i2).any(|&j| {
                        orient(p[i0], p[i1], p[j]) > 0.0 && orient(p[i1], p[i2], p[j]) > 0.0 && orient(p[i2], p[i0], p[j]) > 0.0
                    })
            })
            .expect("simple polygon has an ear");
        out.push([idx[(ear + n - 1) % n], idx[ear], idx[(ear + 1) % n]]);
        idx.remove(ear);
    }
    out.push([idx[0], idx[1], idx[2]]);
    out
}

/// XZ outline extruded along y, with y subdivisions on the side faces only.
fn prism(out: &mut Vec<Tri>, p: &[[f64; 2]], ys: &[f64]) {
    let (y0, y1) = (ys[0], *ys.last().unwrap());
    for [a, b, c] in ear_clip(p) {
        let at = |i: usize, y: f64| [p[i][0], y, p[i][1]];
        tri(out, at(a, y0), at(b, y0), at(c, y0), [0.0, -1.0, 0.0]);
        tri(out, at(a, y1), at(b, y1), at(c, y1), [0.0, 1.0, 0.0]);
    }
    for i in 0..p.len() {
        let (a, b) = (p[i], p[(i + 1) % p.len()]);
        let normal = [b[1] - a[1], 0.0, -(b[0] - a[0])];
        for k in 0..ys.len() - 1 {
            quad(out, [[a[0], ys[k], a[1]], [b[0], ys[k], b[1]], [b[0], ys[k + 1], b[1]], [a[0], ys[k + 1], a[1]]], normal);
        }
    }
}

fn steps(a: f64, b: f64, n: usize) -> Vec<f64> {
    (0..=n).map(|i| a + (b - a) * i as f64 / n as f64).collect()
}

fn planted(shift: [f64; 3]) -> Vec<Tri> {
    let mut t = Vec::new();
    prism(&mut t, &BODY, &steps(0.0, 10.0, 10));
    let mut zs = steps(0.0, 8.0, 8);
    zs.push(8.8);
    voxels(&mut t, &[28.9, 30.0, 30.8, 31.9], &[3.5, 4.6, 5.4, 6.5], &zs, |i, j, k| k == 8 || (i == 1 && j == 1));
    voxels(&mut t, &[-10.6, -10.0], &steps(0.0, 10.0, 10), &steps(0.0, 6.0, 6), |_, _, _| true);
    voxels(&mut t, &[-14.3, -14.0], &steps(0.0, 10.0, 10), &steps(0.0, 6.0, 6), |_, _, _| true);
    t.iter().map(|tr| tr.map(|v| [v[0] + shift[0], v[1] + shift[1], v[2] + shift[2]])).collect()
}

fn block() -> Vec<Tri> {
    let mut t = Vec::new();
    let g = steps(0.0, 20.0, 4);
    voxels(&mut t, &g, &g, &steps(0.0, 10.0, 4), |_, _, _| true);
    t
}

fn write_stl(path: &Path, tris: &[Tri]) {
    let mut bytes = vec![0u8; 80];
    bytes.extend_from_slice(&(tris.len() as u32).to_le_bytes());
    for t in tris {
        bytes.extend_from_slice(&[0u8; 12]);
        for v in t {
            for c in v {
                bytes.extend_from_slice(&(*c as f32).to_le_bytes());
            }
        }
        bytes.extend_from_slice(&[0, 0]);
    }
    fs::write(path, bytes).unwrap();
}

// ------------------------------------------------------------------ CLI plumbing

fn root() -> PathBuf {
    let base = std::env::var_os("FMODELLER_TEST_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-feedback-tests"));
    fs::create_dir_all(&base).unwrap();
    let path = base.join(format!("run-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&path).unwrap();
    fs::canonicalize(path).unwrap()
}

fn run(args: &[&str]) -> (i32, Value) {
    let out = Command::new(BIN).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let value: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {text}\nstderr: {}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(value["schema"], "3dp/1");
    (out.status.code().unwrap_or(-1), value)
}

fn ok(args: &[&str]) -> Value {
    let (code, v) = run(args);
    assert_eq!(code, 0, "{args:?} -> {v}");
    v
}

fn write_json(dir: &Path, name: &str, v: &Value) -> String {
    let p = dir.join(name);
    fs::write(&p, serde_json::to_vec(v).unwrap()).unwrap();
    p.to_str().unwrap().to_owned()
}

struct Named {
    name: &'static str,
    kind: Option<&'static str>,
    lo: [f64; 3],
    hi: [f64; 3],
}

/// Import an STL, declare features by exact bounds selections, publish a checked STL export.
fn model(dir: &Path, stl: &Path, named: &[Named]) -> (PathBuf, PathBuf) {
    fs::create_dir_all(dir).unwrap();
    let doc = dir.join("doc");
    ok(&["model", "import", "--source", stl.to_str().unwrap(), "--stl-unit-mm", "1", "--document", doc.to_str().unwrap()]);
    let status = ok(&["model", "status", "--document", doc.to_str().unwrap()]);
    let d = &status["document"];
    let mut binding = json!({"document_id": d["document_id"], "revision": d["revision"], "revision_sha256": d["revision_sha256"]});
    for f in named {
        let sel = write_json(dir, &format!("sel-{}.json", f.name), &json!({
            "schema":"3dp/model-selection-request/1", "model": binding,
            "query":{"kind":"bounds","frame":"world","lo_mm":f.lo,"hi_mm":f.hi,"rule":"all_corners"}}));
        let s = ok(&["model", "select", "--document", doc.to_str().unwrap(), "--request", &sel]);
        assert!(s["report"]["faces"].as_u64().unwrap() > 0, "{} selects faces", f.name);
        let mut decl = json!({"name": f.name, "selections": [s["selection"]["id"]], "protect": false, "description": f.name});
        if let Some(k) = f.kind {
            decl["kind"] = json!(k);
        }
        let feat = write_json(dir, &format!("feat-{}.json", f.name), &json!({
            "schema":"3dp/model-feature-request/1", "expected_parent": binding, "declaration": decl}));
        binding = ok(&["model", "feature", "--document", doc.to_str().unwrap(), "--request", &feat])["model"].clone();
    }
    let req = write_json(dir, "export.json", &json!({"schema":"3dp/model-export-request/1","model":binding,
        "format":"stl","attribute_loss":"allow_reported","max_stl_position_error_mm":0.0}));
    let e = ok(&["model", "export", "--document", doc.to_str().unwrap(), "--request", &req]);
    assert_eq!(e["source_checks"], "clear");
    assert_eq!(e["reopened_checks"], "clear");
    let mesh = doc.join("exports/e0001/model.stl");
    assert!(mesh.is_file());
    (doc, mesh)
}

fn repo_profile(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../profiles/qidi-q2").join(name)
}

/// A process variant written beside the test, derived from the repository's figurine process.
fn process_variant(dir: &Path, name: &str, key: &str, value: &str) -> String {
    let mut p: Value = serde_json::from_slice(&fs::read(repo_profile("process-0.16-figurine.json")).unwrap()).unwrap();
    p[key] = json!(value);
    write_json(dir, name, &p)
}

/// Offline QIDI slice through the existing route. None when QIDI is unavailable and allowed.
fn slice(project: &Path, mesh: &Path, label: &str, process: &str) -> Option<PathBuf> {
    let started = std::time::Instant::now();
    let (code, v) = run(&["slice", "--project", project.to_str().unwrap(), "--model", mesh.to_str().unwrap(),
        "--label", label, "--route", "qidi", "--process", process, "--filaments", "filament-pla-white.json"]);
    if code == 3 && std::env::var_os("FMODELLER_ALLOW_NO_QIDI").is_some() {
        eprintln!("QIDI Studio unavailable; live feedback test not run: {}", v["error"]);
        return None;
    }
    assert_eq!(code, 0, "QIDI slice failed: {v}");
    eprintln!("QIDI slice {label}: {:.1} s", started.elapsed().as_secs_f64());
    let attempt = project.join("print").join(v["attempt"].as_str().unwrap());
    assert!(attempt.join("plate_1.gcode").is_file());
    Some(attempt)
}

fn feedback(doc: &Path, attempt: &Path, output: &Path, extra: &[&str]) -> (i32, Value) {
    let mut args = vec!["model", "feedback", "--document", doc.to_str().unwrap(), "--export", "e0001",
        "--slice", attempt.to_str().unwrap(), "--output", output.to_str().unwrap()];
    args.extend_from_slice(extra);
    run(&args)
}

struct Planted {
    dir: PathBuf,
    doc: PathBuf,
    mesh: PathBuf,
    supported: PathBuf,
    unsupported: PathBuf,
}

fn planted_fixture() -> Option<&'static Planted> {
    static FIXTURE: OnceLock<Option<Planted>> = OnceLock::new();
    FIXTURE
        .get_or_init(|| {
            let dir = root();
            let stl = dir.join("planted.stl");
            write_stl(&stl, &planted([0.0; 3]));
            let (doc, mesh) = model(&dir, &stl, &[
                Named { name: "ledge", kind: None, lo: [19.99, -0.01, 3.53], hi: [26.01, 10.01, 7.01] },
                Named { name: "nub", kind: None, lo: [11.99, -0.01, 12.99], hi: [14.01, 10.01, 18.01] },
                Named { name: "pin", kind: Some("fragile"), lo: [28.8, 3.4, -0.01], hi: [32.0, 6.6, 8.81] },
                Named { name: "thin-wall", kind: None, lo: [-10.7, -0.1, -0.01], hi: [-9.9, 10.1, 6.01] },
                Named { name: "fin", kind: None, lo: [-14.4, -0.1, -0.01], hi: [-13.9, 10.1, 6.01] },
            ]);
            let project = dir.join("project");
            fs::create_dir(&project).unwrap();
            // Supports on: the repository's figurine process, unchanged.
            let supported = slice(&project, &mesh, "planted-supports", "process-0.16-figurine.json")?;
            let off = process_variant(&dir, "process-no-support.json", "enable_support", "0");
            let unsupported = slice(&project, &mesh, "planted-no-support", &off)?;
            Some(Planted { dir, doc, mesh, supported, unsupported })
        })
        .as_ref()
}

// ------------------------------------------------------------------ assertions

fn findings<'a>(fb: &'a Value, kind: &str) -> Vec<&'a Value> {
    fb["findings"].as_array().unwrap().iter().filter(|f| f["kind"] == kind).collect()
}
fn share(f: &Value, name: &str) -> f64 {
    f["features"].as_array().unwrap().iter().find(|s| s["name"] == name).map_or(0.0, |s| s["share"].as_f64().unwrap())
}
fn model_xy(f: &Value) -> [f64; 2] {
    let p = &f["model"]["point_mm"];
    [p[0].as_f64().unwrap(), p[1].as_f64().unwrap()]
}
fn near(a: [f64; 2], b: [f64; 2], tol: f64) -> bool {
    (a[0] - b[0]).hypot(a[1] - b[1]) <= tol
}
fn read_feedback(output: &Path) -> Value {
    serde_json::from_slice(&fs::read(output.join("feedback.json")).unwrap()).unwrap()
}
fn summary<'a>(fb: &'a Value, name: &str) -> &'a Value {
    fb["feature_summary"].as_array().unwrap().iter().find(|r| r["name"] == name).unwrap()
}

#[test]
fn planted_items_are_located_and_named_on_a_real_supported_qidi_slice() {
    let Some(p) = planted_fixture() else { return };
    let out = p.dir.join("feedback-supported");
    let (code, reply) = feedback(&p.doc, &p.supported, &out, &[]);
    assert_eq!(code, 0, "{reply}");
    assert_eq!(reply["status"], "mapped");
    assert_eq!(reply["placement"]["proof"]["pass"], true);
    let fb = read_feedback(&out);
    assert_eq!(fb["coverage"]["complete"], true);
    assert_eq!(fb["coverage"]["layers_examined"], fb["coverage"]["layers_in_slice"]);
    // The five feature names were proven against their source selections before mapping.
    let proof = &fb["bindings"]["export"]["feature_map"]["source_proof"];
    assert_eq!(proof["selections_proven"], 5, "{proof}");
    assert!(proof["faces_compared"].as_u64().unwrap() > 0, "{proof}");

    // Overhang: the 60-degree ledge underside, lowest point z 3.54, centroid (23, 5).
    let ledge: Vec<_> = findings(&fb, "overhang").into_iter().filter(|f| share(f, "ledge") >= 0.9).collect();
    assert_eq!(ledge.len(), 1, "{ledge:?}");
    let l = ledge[0];
    assert!((l["z_mm"].as_f64().unwrap() - 3.54).abs() <= LAYER, "{l}");
    assert!(near(model_xy(l), [23.0, 5.0], LINE_WIDTH), "{l}");
    let angle = l["measured"]["max_from_vertical_deg"].as_f64().unwrap();
    assert!((angle - 60.0).abs() < 0.5, "{angle}");
    assert_eq!(l["fragile"], false);

    // Support contact under the fragile pin's cap (z 8), flagged fragile, on the pin.
    let pin_contacts: Vec<_> = findings(&fb, "support_contact").into_iter().filter(|f| share(f, "pin") > 0.0).collect();
    let cap = pin_contacts
        .iter()
        .find(|f| f["measured"]["contact"].as_array().unwrap().contains(&json!("under_model")))
        .unwrap_or_else(|| panic!("no support under the pin cap: {pin_contacts:?}"));
    assert_eq!(cap["fragile"], true);
    let zr = &cap["measured"]["z_range_mm"];
    assert!(zr[0].as_f64().unwrap() <= 8.0 + LAYER && zr[1].as_f64().unwrap() >= 8.0 - LAYER, "{cap}");
    let [x, y] = model_xy(cap);
    assert!((28.9 - LINE_WIDTH..=31.9 + LINE_WIDTH).contains(&x) && (3.5 - LINE_WIDTH..=6.5 + LINE_WIDTH).contains(&y), "{cap}");
    assert!(summary(&fb, "pin")["fragile_support_contacts"].as_u64().unwrap() >= 1);

    // Thin walls: the 0.6 mm plate and the 0.8 mm pin, both below 2 x 0.42 mm.
    let wall: Vec<_> = findings(&fb, "thin_wall").into_iter().filter(|f| share(f, "thin-wall") >= 0.9).collect();
    assert_eq!(wall.len(), 1, "{wall:?}");
    let w = wall[0];
    assert!((w["measured"]["min_thickness_mm"].as_f64().unwrap() - 0.6).abs() < 0.01, "{w}");
    let [x, y] = model_xy(w);
    assert!((-10.6 - LINE_WIDTH..=-10.0 + LINE_WIDTH).contains(&x) && (0.0..=10.0).contains(&y), "{w}");
    let pin_thin: Vec<_> = findings(&fb, "thin_wall").into_iter().filter(|f| share(f, "pin") >= 0.9).collect();
    assert_eq!(pin_thin.len(), 1);
    assert_eq!(pin_thin[0]["fragile"], true);
    assert!((pin_thin[0]["measured"]["min_thickness_mm"].as_f64().unwrap() - 0.8).abs() < 0.01);
    // G-code cross-check, as QIDI Studio 2.07.02.60 slices these walls with detect_thin_wall
    // off: the 0.6 mm plate gets beads over its section; the 0.3 mm fin gets none at all.
    assert_eq!(w["evidence"]["detail"]["gcode"]["status"], "present", "{w}");
    let fin: Vec<_> = findings(&fb, "thin_wall").into_iter().filter(|f| share(f, "fin") >= 0.9).collect();
    assert_eq!(fin.len(), 1, "{fin:?}");
    assert!((fin[0]["measured"]["min_thickness_mm"].as_f64().unwrap() - 0.3).abs() < 0.01);
    assert_eq!(fin[0]["evidence"]["detail"]["gcode"]["status"], "absent", "{}", fin[0]);
    assert_eq!(fin[0]["evidence"]["detail"]["gcode"]["min_coverage"], 0.0);
    // The dropped fin leaves mesh beyond the beads; the placement proof still holds.
    assert!(fb["placement"]["proof"]["extent"]["mesh_beyond_beads_mm"].as_f64().unwrap() > 3.0);

    // Supported here: the nub is held by support, so it is a contact, not a floating island.
    assert_eq!(findings(&fb, "floating_island").len(), 0);
    assert!(findings(&fb, "support_contact").iter().any(|f| share(f, "nub") > 0.5));

    // Planted negative: the free-standing wall is untouched by supports.
    assert_eq!(summary(&fb, "thin-wall")["counts"]["support_contact"], 0);
    assert_eq!(summary(&fb, "thin-wall")["counts"]["floating_island"], 0);
    assert_eq!(summary(&fb, "fin")["counts"]["support_contact"], 0);
    assert_eq!(summary(&fb, "ledge")["counts"]["support_contact"], 0, "the 60-degree ledge is above QIDI's 25-degree threshold");
}

#[test]
fn a_region_starting_in_mid_air_is_a_floating_island_when_nothing_supports_it() {
    let Some(p) = planted_fixture() else { return };
    let out = p.dir.join("feedback-unsupported");
    let (code, reply) = feedback(&p.doc, &p.unsupported, &out, &[]);
    assert_eq!(code, 0, "{reply}");
    let fb = read_feedback(&out);
    let islands = findings(&fb, "floating_island");
    assert_eq!(islands.len(), 1, "{islands:?}");
    let i = islands[0];
    // The nub's bottom is z 13: its first printed layer tops out within one layer above.
    let z = i["z_mm"].as_f64().unwrap();
    assert!(z > 13.0 && z <= 13.0 + LAYER + 1e-6, "{i}");
    assert!(near(model_xy(i), [13.0, 5.0], LINE_WIDTH), "{i}");
    assert!(share(i, "nub") >= 0.9, "{i}");
    assert!((i["measured"]["area_mm2"].as_f64().unwrap() - 20.0).abs() < 1.5, "{i}");
    assert_eq!(findings(&fb, "support_contact").len(), 0, "supports were disabled");
}

#[test]
fn a_plain_block_reports_no_overhang_island_or_support() {
    let dir = root();
    let stl = dir.join("block.stl");
    write_stl(&stl, &block());
    let (doc, mesh) = model(&dir, &stl, &[Named { name: "top", kind: None, lo: [-0.1, -0.1, 9.99], hi: [20.1, 20.1, 10.01] }]);
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let Some(attempt) = slice(&project, &mesh, "block", "process-0.16-figurine.json") else { return };
    let out = dir.join("feedback");
    let (code, reply) = feedback(&doc, &attempt, &out, &[]);
    assert_eq!(code, 0, "{reply}");
    let fb = read_feedback(&out);
    for kind in ["overhang", "floating_island", "support_contact", "thin_wall"] {
        assert_eq!(fb["counts"][kind]["found"], 0, "{kind}: {}", fb["counts"]);
    }
    assert_eq!(fb["placement"]["proof"]["pass"], true);
}

#[test]
fn foreign_changed_or_moved_slices_are_refused() {
    let Some(p) = planted_fixture() else { return };
    // A slice of a different export: the input hashes disagree (exit 5).
    let dir = p.dir.join("negatives");
    fs::create_dir_all(&dir).unwrap();
    let other = dir.join("other.stl");
    write_stl(&other, &block());
    let (odoc, omesh) = model(&dir.join("other"), &other, &[]);
    let project = dir.join("project");
    fs::create_dir_all(&project).unwrap();
    let Some(block_attempt) = slice(&project, &omesh, "other", "process-0.16-figurine.json") else { return };
    let (code, v) = feedback(&p.doc, &block_attempt, &dir.join("fb-foreign"), &[]);
    assert_eq!(code, 5, "{v}");
    assert_eq!(v["error"]["code"], "feedback_input_mismatch");
    assert!(!dir.join("fb-foreign").exists());
    assert_eq!(feedback(&odoc, &block_attempt, &dir.join("fb-own"), &[]).0, 0, "the block's own slice maps");

    // A changed G-code in an otherwise intact attempt (exit 5).
    let changed = dir.join("changed-attempt");
    copy_dir(&p.supported, &changed);
    let mut g = fs::read(changed.join("plate_1.gcode")).unwrap();
    g.extend_from_slice(b"; appended\n");
    fs::write(changed.join("plate_1.gcode"), g).unwrap();
    let (code, v) = feedback(&p.doc, &changed, &dir.join("fb-changed"), &[]);
    assert_eq!(code, 5, "{v}");

    // The same part moved 3 mm in x and -2 mm in y before slicing, with a record that claims
    // the export's hash: every hash in the attempt agrees, only the geometry does not.
    let moved = dir.join("moved.stl");
    write_stl(&moved, &planted([3.0, -2.0, 0.0]));
    let Some(real) = slice(&project, &moved, "moved", "process-0.16-figurine.json") else { return };
    let forged = dir.join("forged-attempt");
    copy_dir(&real, &forged);
    let export_sha = sha256(&fs::read(&p.mesh).unwrap());
    let mut summary: Value = serde_json::from_slice(&fs::read(forged.join("summary.json")).unwrap()).unwrap();
    summary["source_model"]["sha256"] = json!(export_sha);
    let summary_bytes = serde_json::to_vec_pretty(&summary).unwrap();
    fs::write(forged.join("summary.json"), &summary_bytes).unwrap();
    let mut record: Value = serde_json::from_slice(&fs::read(forged.join("slice-record.json")).unwrap()).unwrap();
    record["model"]["sha256"] = json!(export_sha);
    record["summary"]["sha256"] = json!(sha256(&summary_bytes));
    fs::write(forged.join("slice-record.json"), serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    let out = dir.join("fb-moved");
    let (code, v) = feedback(&p.doc, &forged, &out, &[]);
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["error"]["code"], "feedback_placement_disagrees");
    let median = v["placement"]["proof"]["residual_mm"]["median"].as_f64().unwrap();
    assert!(median > 1.0, "a 3.6 mm move must show as a large residual: {median}");
    assert!(!out.exists(), "a refused mapping writes nothing");
    // The unforged moved slice is refused by hash, not mapped.
    assert_eq!(feedback(&p.doc, &real, &dir.join("fb-moved-real"), &[]).0, 5);
}

#[test]
fn unknown_fragile_name_and_existing_output_are_refused() {
    let Some(p) = planted_fixture() else { return };
    let out = p.dir.join("fb-args");
    let (code, v) = feedback(&p.doc, &p.supported, &out, &["--fragile", "no-such-feature"]);
    assert_eq!(code, 2, "{v}");
    assert!(!out.exists());
    fs::create_dir(&out).unwrap();
    let (code, v) = feedback(&p.doc, &p.supported, &out, &[]);
    assert_eq!(code, 5, "{v}");
    assert_eq!(v["error"]["code"], "feedback_output_exists");
    // --fragile marks a feature fragile for this run: the ledge's overhang becomes fragile.
    let out2 = p.dir.join("fb-fragile-ledge");
    let (code, v) = feedback(&p.doc, &p.supported, &out2, &["--fragile", "ledge"]);
    assert_eq!(code, 0, "{v}");
    let fb = read_feedback(&out2);
    let ledge = findings(&fb, "overhang").into_iter().find(|f| share(f, "ledge") >= 0.9).unwrap();
    assert_eq!(ledge["fragile"], true);
}

fn sha256(bytes: &[u8]) -> String {
    threedp_rs::evidence::digest_bytes(bytes)
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn a_budget_stop_is_reported_incomplete_never_clean() {
    let Some(p) = planted_fixture() else { return };
    // The floating nub starts at layer 81; stop reading after 30 layers.
    let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../profiles/thresholds-default.toml")).unwrap();
    assert!(text.contains("\nmax_layers = 4000\n"));
    let policy = p.dir.join("policy-30-layers.toml");
    fs::write(&policy, text.replace("\nmax_layers = 4000\n", "\nmax_layers = 30\n")).unwrap();
    let out = p.dir.join("fb-budget");
    let (code, v) = feedback(&p.doc, &p.unsupported, &out, &["--policy", policy.to_str().unwrap()]);
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["error"]["code"], "feedback_incomplete");
    assert!(!v["recovery"].as_array().unwrap().is_empty());
    let fb = read_feedback(&out);
    assert_eq!(fb["coverage"]["complete"], false);
    assert_eq!(fb["coverage"]["layers_examined"], 30);
    assert!(fb["coverage"]["layers_in_slice"].as_u64().unwrap() > 81);
    assert_eq!(fb["coverage"]["last_examined"]["layer"], 29);
    assert!(fb["coverage"]["incomplete_reasons"][0].as_str().unwrap().contains("max_layers 30"));
    // The unexamined island is absent from the list, and the result says so instead of clean.
    assert_eq!(fb["counts"]["floating_island"]["found"], 0);
}

#[test]
fn feedback_json_is_deterministic() {
    let Some(p) = planted_fixture() else { return };
    let (a, b) = (p.dir.join("fb-det-a"), p.dir.join("fb-det-b"));
    assert_eq!(feedback(&p.doc, &p.supported, &a, &[]).0, 0);
    assert_eq!(feedback(&p.doc, &p.supported, &b, &[]).0, 0);
    assert_eq!(fs::read(a.join("feedback.json")).unwrap(), fs::read(b.join("feedback.json")).unwrap());
}
