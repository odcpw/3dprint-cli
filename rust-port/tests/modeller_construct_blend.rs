//! FM07 remainder through the real CLI: attached bases with holes and recesses (native Exact
//! Boolean in the bounded worker) and the local join blend (real Blender through the declared
//! adapter, re-verified natively). No mock engine: the blend tests fail when the machine profile
//! does not resolve Blender, and the construct tests need the compiled fmodeller-worker.
//!
//! Every geometric claim below is re-derived from the persisted revision blobs, independently
//! of the effect report: signed volume, exact face rows, vertex positions and ray crossings.
use serde_json::{Value, json};
use std::collections::HashSet;
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-construct-blend"));
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("f7-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("worker")).unwrap();
        Self(fs::canonicalize(root).unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn write(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        path
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn run(s: &Scratch, args: &[&str]) -> (i32, Value, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1790467200")
        .env("FMODELLER_WORKER_BIN", env!("CARGO_BIN_EXE_fmodeller-worker"))
        .env("FMODELLER_WORKER_SCRATCH", s.path("worker"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!("{e}: stdout={} stderr={stderr}", String::from_utf8_lossy(&output.stdout))
    });
    assert_eq!(body["schema"], "3dp/1", "{body} {stderr}");
    assert!(body.get("errors").is_none());
    let code = output.status.code().expect("CLI exits normally");
    if code != 0 {
        assert!(body["error"].is_object(), "{body}");
        assert!(body["recovery"].as_array().is_some_and(|r| !r.is_empty()), "{body}");
    }
    (code, body, stderr)
}
fn ok(result: (i32, Value, String)) -> Value {
    let (code, body, stderr) = result;
    assert_eq!(code, 0, "{body} {stderr}");
    assert_eq!(body["ok"], true);
    body
}
fn refused(result: (i32, Value, String), exit: i32, code: &str) -> Value {
    let (actual, body, stderr) = result;
    assert_eq!((actual, body["error"]["code"].as_str()), (exit, Some(code)), "{body} {stderr}");
    assert_eq!(body["ok"], false);
    body
}

const CHECKS: [&str; 8] = [
    "degenerate_faces", "duplicate_faces", "boundary_edges", "nonmanifold_edges",
    "nonmanifold_vertices", "winding_coherence", "shell_orientation", "intersections",
];

struct Doc<'a> {
    s: &'a Scratch,
    path: PathBuf,
}
impl<'a> Doc<'a> {
    fn import(s: &'a Scratch, source: &Path) -> Self {
        let path = s.path("doc");
        let mut args = vec!["model", "import", "--source", source.to_str().unwrap(), "--document", path.to_str().unwrap()];
        if source.extension().is_some_and(|e| e == "stl") {
            args.extend(["--stl-unit-mm", "1"]);
        }
        ok(run(s, &args));
        Self { s, path }
    }
    fn d(&self) -> &str {
        self.path.to_str().unwrap()
    }
    fn head(&self) -> Value {
        let status = ok(run(self.s, &["model", "status", "--document", self.d()]));
        let d = &status["document"];
        json!({"document_id":d["document_id"],"revision":d["revision"],"revision_sha256":d["revision_sha256"]})
    }
    fn select(&self, name: &str, query: Value) -> Value {
        let model = self.head();
        let request = self.s.write(name, &json!({"schema":"3dp/model-selection-request/1","model":model,"query":query}));
        ok(run(self.s, &["model", "select", "--document", self.d(), "--request", request.to_str().unwrap()]))["selection"].clone()
    }
    fn object(&self, name: &str, object: usize) -> Value {
        self.select(name, json!({"kind":"objects","objects":[object]}))
    }
    fn protect(&self, name: &str, lo: [f64; 3], hi: [f64; 3]) {
        let selection = self.select(&format!("{name}-select.json"), json!({"kind":"bounds","frame":"world","lo_mm":lo,"hi_mm":hi,"rule":"all_corners"}));
        let request = self.s.write(&format!("{name}.json"), &json!({"schema":"3dp/model-feature-request/1","expected_parent":self.head(),
            "declaration":{"name":name,"selections":[selection["id"]],"protect":true,"kind":"protected_detail",
                "constraints":[{"id":"keep-exact","purpose":"Keep these faces exactly unchanged through base and blend edits",
                    "class":"hard_geometry","stage":"design",
                    "criterion":{"kind":"qualitative","criterion":"Protected rows and corners remain exact"},
                    "evidence_method":"Exact face rows of the reopened revision","qualification":null,
                    "origin":{"kind":"declaration","conversation":"modeller-construct-blend-test"}}]}}));
        ok(run(self.s, &["model", "feature", "--document", self.d(), "--request", request.to_str().unwrap()]));
    }
    fn edit_request(&self, id: &str, selection: &Value, edit: Value) -> PathBuf {
        self.ordered_request(id, selection, edit, &CHECKS)
    }
    /// The first failing check in `checks` order is the one a refusal names.
    fn ordered_request(&self, id: &str, selection: &Value, edit: Value, checks: &[&str]) -> PathBuf {
        self.s.write(&format!("{id}.json"), &json!({"schema":"3dp/model-edit-request/1","request_id":id,
            "expected_parent":self.head(),
            "operations":[{"id":"op","selection":{"kind":"stored","selection":selection},"edit":edit}],
            "require":{"checks":checks,"options":{"scope":"world","intersections":{"scope":"all_objects"}}}}))
    }
    fn edit(&self, request: &Path) -> (i32, Value, String) {
        run(self.s, &["model", "edit", "--document", self.d(), "--request", request.to_str().unwrap()])
    }
    fn undo(&self, id: &str) -> Value {
        let request = self.s.write(&format!("{id}.json"), &json!({"schema":"3dp/model-undo-request/1","request_id":id,"expected_parent":self.head()}));
        ok(run(self.s, &["model", "undo", "--document", self.d(), "--request", request.to_str().unwrap()]))
    }
    fn export_stl(&self, name: &str) -> Value {
        let request = self.s.write(name, &json!({"schema":"3dp/model-export-request/1","model":self.head(),
            "format":"stl","attribute_loss":"allow_reported","max_stl_position_error_mm":0.0001}));
        ok(run(self.s, &["model", "export", "--document", self.d(), "--request", request.to_str().unwrap()]))
    }
    fn record(&self, revision: &str) -> Value {
        serde_json::from_slice(&fs::read(self.path.join("revisions").join(revision).join("record.json")).unwrap()).unwrap()
    }
    /// The exact f64 positions and u32 rows of one stored mesh.
    fn mesh(&self, revision: &str, mesh: usize) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
        let record = self.record(revision);
        let read = |kind: &str| fs::read(self.path.join(record["meshes"][mesh][kind]["path"].as_str().unwrap())).unwrap();
        let positions = read("positions")
            .chunks_exact(24)
            .map(|c| [0, 1, 2].map(|a| f64::from_le_bytes(c[a * 8..a * 8 + 8].try_into().unwrap())))
            .collect();
        let triangles = read("triangles")
            .chunks_exact(12)
            .map(|c| [0, 1, 2].map(|k| u32::from_le_bytes(c[k * 4..k * 4 + 4].try_into().unwrap())))
            .collect();
        (positions, triangles)
    }
    fn attempts(&self) -> usize {
        fs::read_dir(self.path.join("adapter-attempts")).map(|d| d.count()).unwrap_or(0)
    }
}

fn revision(reply: &Value) -> String {
    reply["model"]["revision"].as_str().unwrap().to_owned()
}

fn volume((p, t): &(Vec<[f64; 3]>, Vec<[u32; 3]>)) -> f64 {
    t.iter()
        .map(|row| {
            let [a, b, c] = row.map(|i| p[i as usize]);
            a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0]) + a[2] * (b[0] * c[1] - b[1] * c[0])
        })
        .sum::<f64>()
        / 6.0
}

/// Heights at which a vertical line through (x, y) crosses the surface, sorted.
fn crossings((p, t): &(Vec<[f64; 3]>, Vec<[u32; 3]>), x: f64, y: f64) -> Vec<f64> {
    let mut out = Vec::new();
    for row in t {
        let [a, b, c] = row.map(|i| p[i as usize]);
        let d = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if d == 0.0 {
            continue;
        }
        let w1 = ((x - a[0]) * (c[1] - a[1]) - (y - a[1]) * (c[0] - a[0])) / d;
        let w2 = ((b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0])) / d;
        if w1 > 0.0 && w2 > 0.0 && w1 + w2 < 1.0 {
            out.push(a[2] + w1 * (b[2] - a[2]) + w2 * (c[2] - a[2]));
        }
    }
    out.sort_by(|a, b| a.partial_cmp(b).unwrap());
    out
}

fn bits(p: [f64; 3]) -> [u64; 3] {
    p.map(|v| (v + 0.0).to_bits())
}
fn face_keys((p, t): &(Vec<[f64; 3]>, Vec<[u32; 3]>)) -> Vec<[[u64; 3]; 3]> {
    t.iter()
        .map(|row| {
            let k = row.map(|i| bits(p[i as usize]));
            // Rotation-normalized, orientation kept.
            let s = (0..3).min_by_key(|&s| k[s]).unwrap();
            [k[s], k[(s + 1) % 3], k[(s + 2) % 3]]
        })
        .collect()
}

/// Binary STL of closed triangles in millimetres.
fn stl(path: &Path, tris: &[[[f64; 3]; 3]]) {
    let mut bytes = vec![0u8; 80];
    bytes.extend_from_slice(&(tris.len() as u32).to_le_bytes());
    for t in tris {
        bytes.extend_from_slice(&[0u8; 12]);
        for v in t {
            for a in v {
                bytes.extend_from_slice(&(*a as f32).to_le_bytes());
            }
        }
        bytes.extend_from_slice(&[0, 0]);
    }
    fs::write(path, bytes).unwrap();
}
/// A closed polygonal post with `layers` rings of wall between z0 and z1.
fn cylinder(r: f64, z0: f64, z1: f64, n: usize, layers: usize, c: [f64; 2]) -> Vec<[[f64; 3]; 3]> {
    let ring: Vec<[f64; 2]> = (0..n)
        .map(|i| {
            let a = 2.0 * PI * i as f64 / n as f64;
            [c[0] + r * a.cos(), c[1] + r * a.sin()]
        })
        .collect();
    let z = |k: usize| z0 + (z1 - z0) * k as f64 / layers as f64;
    let mut out = Vec::new();
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        for k in 0..layers {
            let (lo, hi) = (z(k), z(k + 1));
            out.push([[a[0], a[1], lo], [b[0], b[1], lo], [b[0], b[1], hi]]);
            out.push([[a[0], a[1], lo], [b[0], b[1], hi], [a[0], a[1], hi]]);
        }
        out.push([[c[0], c[1], z0], [b[0], b[1], z0], [a[0], a[1], z0]]);
        out.push([[c[0], c[1], z1], [a[0], a[1], z1], [b[0], b[1], z1]]);
    }
    out
}
fn cuboid(lo: [f64; 3], hi: [f64; 3]) -> Vec<[[f64; 3]; 3]> {
    let v = |i: usize| [if i & 1 == 0 { lo[0] } else { hi[0] }, if i & 2 == 0 { lo[1] } else { hi[1] }, if i & 4 == 0 { lo[2] } else { hi[2] }];
    [[0, 2, 1], [1, 2, 3], [4, 5, 6], [5, 7, 6], [0, 1, 4], [1, 5, 4], [2, 6, 3], [3, 6, 7], [0, 4, 2], [2, 4, 6], [1, 3, 5], [3, 7, 5]]
        .iter()
        .map(|f: &[usize; 3]| f.map(v))
        .collect()
}

/// A GLB with one node per closed triangle soup, positions given in model millimetres (Z up).
/// Import converts metres/Y-up once: model (X, Y, Z) = (1000 x, -1000 z, 1000 y).
fn glb(path: &Path, objects: &[Vec<[[f64; 3]; 3]>]) {
    let mut bin: Vec<u8> = Vec::new();
    let (mut views, mut accessors, mut meshes, mut nodes) = (vec![], vec![], vec![], vec![]);
    for (i, tris) in objects.iter().enumerate() {
        let points: Vec<[f32; 3]> = tris
            .iter()
            .flat_map(|t| t.iter().map(|p| [(p[0] / 1000.0) as f32, (p[2] / 1000.0) as f32, (-p[1] / 1000.0) as f32]))
            .collect();
        let offset = bin.len();
        for p in &points {
            for a in p {
                bin.extend_from_slice(&a.to_le_bytes());
            }
        }
        let lo: Vec<f32> = (0..3).map(|a| points.iter().map(|p| p[a]).fold(f32::INFINITY, f32::min)).collect();
        let hi: Vec<f32> = (0..3).map(|a| points.iter().map(|p| p[a]).fold(f32::NEG_INFINITY, f32::max)).collect();
        views.push(json!({"buffer":0,"byteOffset":offset,"byteLength":points.len()*12}));
        accessors.push(json!({"bufferView":views.len()-1,"componentType":5126,"count":points.len(),"type":"VEC3","min":lo,"max":hi}));
        meshes.push(json!({"primitives":[{"attributes":{"POSITION":accessors.len()-1}}]}));
        nodes.push(json!({"name":format!("object-{i}"),"mesh":i}));
    }
    let doc = json!({"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":(0..objects.len()).collect::<Vec<_>>()}],
        "nodes":nodes,"meshes":meshes,"buffers":[{"byteLength":bin.len()}],"bufferViews":views,"accessors":accessors});
    let mut j = serde_json::to_vec(&doc).unwrap();
    while j.len() % 4 != 0 {
        j.push(b' ');
    }
    let total = 12 + 8 + j.len() + 8 + bin.len();
    let mut out = Vec::new();
    for w in [0x4654_6C67_u32, 2, total as u32, j.len() as u32, 0x4E4F_534A] {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out.extend_from_slice(&j);
    for w in [bin.len() as u32, 0x004E_4942] {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out.extend_from_slice(&bin);
    fs::write(path, out).unwrap();
}

fn circumscribed_area(d: f64, n: usize) -> f64 {
    n as f64 * (d / 2.0).powi(2) * (PI / n as f64).tan()
}

fn holed_base(z_min: f64, holes: Value, min_wall: f64) -> Value {
    json!({"kind":"construct","parameters":{"operation":"union","primitive":{"id":"base",
        "shape":{"kind":"polygon_prism","outline_uv":[[0,0],[1,0],[1,1],[0,1]],"holes":holes,"min_wall_mm":min_wall},
        "center_xy_mm":[0.0,0.0],"z_min_mm":z_min,"width_mm":30.0,"depth_mm":20.0,"height_mm":4.0,"material":null}}})
}

#[test]
fn outline_with_two_holes_and_a_magnet_recess_attaches_with_analytic_volume() {
    let s = Scratch::new();
    let source = s.path("block.stl");
    stl(&source, &cuboid([-5.0, -5.0, 3.0], [5.0, 5.0, 9.0]));
    let doc = Doc::import(&s, &source);
    let parent = doc.head();
    let parent_mesh = doc.mesh(parent["revision"].as_str().unwrap(), 0);
    let holes = json!([
        {"id":"bolt","shape":{"kind":"circle","center_xy_mm":[10.0,0.0],"diameter_mm":4.0,"segments":32}},
        {"id":"slot","shape":{"kind":"polygon","outline_xy_mm":[[-13.0,-3.0],[-9.0,-3.0],[-9.0,3.0],[-13.0,3.0]]}},
        {"id":"magnet","shape":{"kind":"circle","center_xy_mm":[0.0,0.0],"diameter_mm":6.0,"segments":48},"depth_mm":2.0,"open_at":"bottom"}
    ]);
    let request = doc.edit_request("holed-base", &doc.object("all.json", 0), holed_base(0.0, holes, 1.0));
    let reply = ok(doc.edit(&request));
    let child = revision(&reply);
    let effects = &reply["edit"]["effects"];
    assert_eq!(effects["checks"]["all_clear"], true, "{effects}");
    assert_eq!(effects["operations"][0]["report"]["engine"], "Exact");
    let record = doc.record(&child);
    assert_eq!(record["lineage"]["methods"], json!(["exact_boolean"]));
    let mesh = doc.mesh(&child, 0);
    // Base 30x20x4 less two through holes (4 mm) and a 2 mm recess, plus the block above z=4.
    let analytic = 30.0 * 20.0 * 4.0 - circumscribed_area(4.0, 32) * 4.0 - 4.0 * 6.0 * 4.0
        - circumscribed_area(6.0, 48) * 2.0
        + 10.0 * 10.0 * 5.0;
    let measured = volume(&mesh);
    assert!((measured - analytic).abs() < 1e-9 * analytic, "{measured} vs {analytic}");
    eprintln!("holed base: reopened volume {measured:.9} mm3, analytic {analytic:.9} mm3");
    assert!((volume(&parent_mesh) - 600.0).abs() < 1e-9);
    // Occupancy: both holes are open top to bottom; the recess is empty to its 2 mm ceiling,
    // then material continues through the block to its top.
    assert!(crossings(&mesh, 10.0, 0.1).is_empty(), "bolt hole is not clear");
    assert!(crossings(&mesh, -11.0, 0.1).is_empty(), "slot is not clear");
    let magnet = crossings(&mesh, 0.1, 0.2);
    assert_eq!(magnet.len(), 2, "{magnet:?}");
    assert!((magnet[0] - 2.0).abs() < 1e-12 && (magnet[1] - 9.0).abs() < 1e-12, "{magnet:?}");
    let solid = crossings(&mesh, 7.0, 7.0);
    assert!(solid.len() == 2 && solid[0] == 0.0 && solid[1] == 4.0, "{solid:?}");
    // Identical replay returns the recorded revision; undo restores the parent geometry.
    let replay = ok(doc.edit(&request));
    assert_eq!(revision(&replay), child);
    let export = doc.export_stl("export.json");
    assert_eq!(export["ok"], true);
    doc.undo("undo-base");
    let restored = doc.mesh(doc.head()["revision"].as_str().unwrap(), 0);
    assert_eq!(face_keys(&restored), face_keys(&parent_mesh));
}

#[test]
fn holes_breaking_the_declared_wall_refuse_without_publication() {
    let s = Scratch::new();
    let source = s.path("block.stl");
    stl(&source, &cuboid([-5.0, -5.0, 3.0], [5.0, 5.0, 9.0]));
    let doc = Doc::import(&s, &source);
    let parent = doc.head();
    let all = doc.object("all.json", 0);
    let circle = |x: f64, d: f64| json!({"kind":"circle","center_xy_mm":[x,0.0],"diameter_mm":d,"segments":32});
    // 15 - 12.8 - 1.5/cos(pi/32) = 0.696 mm of wall to the outline at x = 15.
    for (id, holes, field) in [
        ("near-edge", json!([{"id":"m","shape":circle(12.8, 3.0)}]), "parameters.primitive.shape.holes[0].shape"),
        ("thin-roof", json!([{"id":"m","shape":circle(10.0, 3.0),"depth_mm":3.5,"open_at":"bottom"}]), "parameters.primitive.shape.holes[0].depth_mm"),
        // 11.7 - 0.5009 - (9 + 1.5036) = 0.695 mm between the two holes.
        ("close-pair", json!([{"id":"a","shape":circle(9.0, 3.0)},{"id":"b","shape":circle(11.7, 1.0)}]), "parameters.primitive.shape.holes"),
    ] {
        let body = refused(doc.edit(&doc.edit_request(id, &all, holed_base(0.0, holes, 1.0))), 1, "edit_construct_hole_wall_below_minimum");
        assert!(body["error"]["field"].as_str().unwrap().ends_with(field.trim_start_matches("parameters.primitive.")), "{body}");
        assert_eq!(doc.head(), parent, "{id} moved the head");
    }
    // Control: 1.096 mm of wall passes with the same min_wall_mm.
    ok(doc.edit(&doc.edit_request("wall-ok", &all, holed_base(0.0, json!([{"id":"m","shape":circle(12.4, 3.0)}]), 1.0))));
}

/// Cylinder R=5 mm (128 segments, wall rings every 1.5 mm, none at the base top) from z=3 to
/// 12 on a 30x20x4 base with a bottom magnet recess.
fn blended_fixture(s: &Scratch) -> Doc<'_> {
    let source = s.path("post.stl");
    stl(&source, &cylinder(5.0, 3.0, 12.0, 128, 6, [0.0, 0.0]));
    let doc = Doc::import(s, &source);
    let holes = json!([{"id":"magnet","shape":{"kind":"circle","center_xy_mm":[0.0,0.0],"diameter_mm":6.0,"segments":48},"depth_mm":2.0,"open_at":"bottom"}]);
    ok(doc.edit(&doc.edit_request("base", &doc.object("all0.json", 0), holed_base(0.0, holes, 1.0))));
    doc
}
fn blend(radius: f64, band: f64, top: f64) -> Value {
    json!({"kind":"blend","parameters":{"radius_mm":radius,"band_width_mm":band,"base_top_z_mm":top}})
}
/// Distance from a point to the join: the 128-gon of radius 5 at z = 4.
fn to_join(p: [f64; 3]) -> f64 {
    let ring: Vec<[f64; 2]> = (0..128).map(|i| { let a = 2.0 * PI * i as f64 / 128.0; [5.0 * a.cos(), 5.0 * a.sin()] }).collect();
    let mut best = f64::INFINITY;
    for i in 0..128 {
        let (a, b) = (ring[i], ring[(i + 1) % 128]);
        let d = [b[0] - a[0], b[1] - a[1]];
        let t = (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / (d[0] * d[0] + d[1] * d[1])).clamp(0.0, 1.0);
        let q = [a[0] + d[0] * t, a[1] + d[1] * t];
        best = best.min(((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - 4.0).powi(2)).sqrt());
    }
    best
}

#[test]
fn join_blend_has_its_radius_changes_only_the_band_and_replays() {
    let s = Scratch::new();
    let doc = blended_fixture(&s);
    // Protect the upper post (faces entirely at z >= 7.5): outside the 2.5 mm band.
    doc.protect("upper-post", [-6.0, -6.0, 7.4], [6.0, 6.0, 13.0]);
    let parent = doc.head();
    let parent_mesh = doc.mesh(parent["revision"].as_str().unwrap(), 0);
    let request = doc.edit_request("blend-1", &doc.object("all1.json", 0), blend(1.0, 2.5, 4.0));
    let reply = ok(doc.edit(&request));
    let child = revision(&reply);
    let op = &reply["edit"]["effects"]["operations"][0];
    assert_eq!(reply["edit"]["effects"]["checks"]["all_clear"], true);
    assert_eq!(op["blender"]["backend"]["kind"], "blender_adapter");
    assert_eq!(op["blender"]["backend"]["native"], false);
    assert_eq!(op["blend"]["backend"]["native"], false);
    assert_eq!(reply["edit"]["effects"]["features"]["unresolved"], 0, "{}", reply["edit"]["effects"]["features"]);
    let record = doc.record(&child);
    assert_eq!(record["lineage"]["methods"], json!(["blender_adapter"]));
    let mesh = doc.mesh(&child, 0);

    // Only the band changed: every parent face with no corner within 2.5 mm of the join is
    // present byte for byte; the parent faces that vanished are exactly the reported band.
    let child_keys: HashSet<_> = face_keys(&mesh).into_iter().collect();
    let parent_keys = face_keys(&parent_mesh);
    let (mut band, mut missing) = (0u64, 0u64);
    for (f, key) in parent_keys.iter().enumerate() {
        let near = parent_mesh.1[f].iter().any(|&v| to_join(parent_mesh.0[v as usize]) <= 2.5);
        band += near as u64;
        if !child_keys.contains(key) {
            assert!(near, "face {f} outside the band changed");
            missing += 1;
        }
    }
    assert_eq!(band, op["blend"]["band"]["band_faces"].as_u64().unwrap());
    // Band faces beyond the fillet's reach come back exact and are recognised as retained.
    assert!(missing > 0 && missing < band, "{missing} of {band}");
    assert_eq!(op["blender"]["mapping"]["retained_faces"].as_u64().unwrap(), band - missing);
    // The protected upper post is exact.
    let upper = parent_keys
        .iter()
        .enumerate()
        .filter(|(f, _)| parent_mesh.1[*f].iter().all(|&v| parent_mesh.0[v as usize][2] >= 7.4))
        .count();
    assert_eq!(upper, 128 * 2 * 3 + 128);
    for (f, key) in parent_keys.iter().enumerate() {
        if parent_mesh.1[f].iter().all(|&v| parent_mesh.0[v as usize][2] >= 7.4) {
            assert!(child_keys.contains(key));
        }
    }

    // The radius, measured on the surface: fillet vertices lie on the torus of tube radius 1 mm
    // around the circle rho = 6, z = 5 (ball resting on the base top and touching the post).
    let mut on_arc = 0;
    let mut worst = 0.0_f64;
    for p in &mesh.0 {
        let rho = p[0].hypot(p[1]);
        if p[2] > 4.05 && p[2] < 4.95 && rho > 5.05 && rho < 5.95 {
            let d = (rho - 6.0).hypot(p[2] - 5.0);
            worst = worst.max((d - 1.0).abs());
            on_arc += 1;
        }
    }
    assert!(on_arc > 200, "{on_arc}");
    // float32 exchange, polygonal post (apothem 4.9992 mm) and bisection: 5 um.
    assert!(worst < 5e-3, "worst radial deviation {worst}");
    // Volume: the closing by a ball adds r^2(1 - pi/4) rotated about the axis at the centroid
    // radius R + r(10 - 3 pi)/(12 - 3 pi) (Pappus); chords of the polygonal arc add at most the
    // circular segments of a sqrt(2) * max_edge chord on every arc step.
    let added = volume(&mesh) - volume(&parent_mesh);
    let area = 1.0 - PI / 4.0;
    let analytic = 2.0 * PI * (5.0 + (10.0 - 3.0 * PI) / (12.0 - 3.0 * PI)) * area;
    let theta = 2f64.sqrt() * 0.25;
    let chord_bound = (PI / 2.0 / theta).ceil() * (theta - theta.sin()) / 2.0 * 2.0 * PI * 6.0;
    assert!(added > analytic * 0.995 && added < analytic + chord_bound, "added {added}, analytic {analytic}, bound {chord_bound}");
    assert!((op["blend"]["added_volume_mm3"].as_f64().unwrap() - added).abs() < 1e-6 * added);
    eprintln!("blend: band {band} faces, {missing} changed, {on_arc} arc vertices, worst |d-r| {worst:.3e} mm, added {added:.4} mm3, analytic {analytic:.4}, chord bound {chord_bound:.4}");

    // Identical replay, checked export, undo.
    assert_eq!(revision(&ok(doc.edit(&request))), child);
    assert_eq!(doc.export_stl("export.json")["ok"], true);
    doc.undo("undo-blend");
    let restored = doc.mesh(doc.head()["revision"].as_str().unwrap(), 0);
    assert_eq!(face_keys(&restored), parent_keys);
}

#[test]
fn blend_band_reaching_a_protected_feature_refuses_before_blender_starts() {
    let s = Scratch::new();
    let doc = blended_fixture(&s);
    // The wall ring from z = 6 to 7.5 starts 2 mm above the join: inside a 2.5 mm band.
    doc.protect("post-from-6mm", [-6.0, -6.0, 5.9], [6.0, 6.0, 13.0]);
    let parent = doc.head();
    let body = refused(doc.edit(&doc.edit_request("blend-protected", &doc.object("all1.json", 0), blend(1.0, 2.5, 4.0))), 2, "edit_blend_band_protected");
    assert!(body["error"]["message"].as_str().unwrap().contains("Blender was not started"), "{body}");
    assert_eq!(doc.attempts(), 0, "an adapter attempt was created");
    assert_eq!(doc.head(), parent);
    // A 1.5 mm band stays below that ring (its corners are 2 mm away) and runs.
    ok(doc.edit(&doc.edit_request("blend-narrow", &doc.object("all2.json", 0), blend(0.5, 1.5, 4.0))));
}

#[test]
fn a_blend_needs_an_attached_join_and_a_detached_base_is_no_union() {
    let s = Scratch::new();
    let source = s.path("post.stl");
    stl(&source, &cylinder(5.0, 3.0, 12.0, 64, 6, [0.0, 0.0]));
    let doc = Doc::import(&s, &source);
    let parent = doc.head();
    let all = doc.object("all.json", 0);
    // No base: nothing lies on z = 4 facing up.
    refused(doc.edit(&doc.edit_request("no-base", &all, blend(1.0, 2.5, 4.0))), 1, "edit_blend_no_join");
    // A base 4 mm below the post is detached: the union refuses as two solids.
    let detached = json!({"kind":"construct","parameters":{"operation":"union","primitive":{"id":"base",
        "shape":{"kind":"polygon_prism","outline_uv":[[0,0],[1,0],[1,1],[0,1]]},
        "center_xy_mm":[0.0,0.0],"z_min_mm":-3.0,"width_mm":30.0,"depth_mm":20.0,"height_mm":2.0,"material":null}}});
    refused(doc.edit(&doc.edit_request("gap", &all, detached)), 1, "edit_construct_detached");
    assert_eq!(doc.head(), parent);
    let s2 = Scratch::new();
    let attached = blended_fixture(&s2);
    let all = attached.object("all1.json", 0);
    // The wrong plane has no join; a band no wider than the radius cannot hold the fillet.
    refused(attached.edit(&attached.edit_request("wrong-top", &all, blend(1.0, 2.5, 3.5))), 1, "edit_blend_no_join");
    refused(attached.edit(&attached.edit_request("band-too-narrow", &all, blend(1.0, 1.0, 4.0))), 2, "edit_blend_invalid");
    assert_eq!(attached.attempts(), 0);
}

#[test]
fn a_blend_result_that_fails_native_reverification_is_refused() {
    // Object 0: the post. Object 1: a separate 0.2 mm cube floating in the join corner,
    // 0.1 mm above the base top and 0.4 mm off the post. The fillet fills that corner, so the
    // adapter's result intersects object 1 and the all-object FM04 check must refuse it.
    let s = Scratch::new();
    let source = s.path("two.glb");
    glb(&source, &[cylinder(5.0, 3.0, 12.0, 128, 6, [0.0, 0.0]), cuboid([5.4, -0.1, 4.1], [5.6, 0.1, 4.3])]);
    let doc = Doc::import(&s, &source);
    let mut base = holed_base(0.0, json!([]), 1.0);
    base["parameters"]["primitive"]["shape"] = json!({"kind":"polygon_prism","outline_uv":[[0,0],[1,0],[1,1],[0,1]]});
    ok(doc.edit(&doc.edit_request("base", &doc.object("object0.json", 0), base)));
    let parent = doc.head();
    let mut first = CHECKS.to_vec();
    first.rotate_right(1); // intersections first
    assert_eq!(first[0], "intersections");
    let request = doc.ordered_request("blend-collides", &doc.object("object0b.json", 0), blend(1.0, 2.5, 4.0), &first);
    let body = refused(doc.edit(&request), 1, "edit_postcondition_failed");
    // Refused for the collision, not for any other finding.
    assert!(body["error"]["message"].as_str().unwrap().starts_with("Required Intersections"), "{body}");
    assert_eq!(doc.head(), parent);
    // The attempt ran Blender and records the refusal; nothing was published.
    let attempts: Vec<_> = fs::read_dir(doc.path.join("adapter-attempts")).unwrap().flatten().collect();
    assert_eq!(attempts.len(), 1);
    let outcome: Value = serde_json::from_slice(&fs::read(attempts[0].path().join("outcome.json")).unwrap()).unwrap();
    assert_eq!(outcome["outcome"]["status"], "refused", "{outcome}");
    assert_eq!(outcome["outcome"]["published"], false);
}

#[test]
fn capabilities_declare_the_blend_as_non_native_and_holes_with_their_wall_gate() {
    let s = Scratch::new();
    let caps = ok(run(&s, &["capabilities", "--json"]));
    let edits = &caps["native_model"]["edit_requests"];
    assert!(edits["operations"].as_array().unwrap().contains(&json!("blend")));
    assert_eq!(edits["blend"]["backend"]["native"], false);
    assert_eq!(edits["blend"]["backend"]["script"], "adapter_join_fillet");
    let holes = edits["construct"]["polygon_prism"]["holes"].as_str().unwrap();
    assert!(holes.contains("min_wall_mm") && holes.contains("edit_construct_hole_wall_below_minimum"));
    let script = caps["native_model"]["blender_adapter"]["scripts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "adapter_join_fillet")
        .cloned()
        .expect("the fillet script is pinned");
    assert_eq!(script["native"], false);
    assert_eq!(script["modes"], json!(["window"]));
}
