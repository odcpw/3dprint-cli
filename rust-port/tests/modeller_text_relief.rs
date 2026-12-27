//! FM12 exact attached text through the real CLI and real Blender (declared adapter).
//!
//! No mock engine: the tests fail when the machine profile does not resolve Blender or when the
//! system font below is absent. Every geometric claim is re-derived here from the persisted
//! revision blobs and from the exact footprint file the adapter received, independently of the
//! effect report: shoelace area, signed volume, glyph-top area and exact face rows.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FONT: &str = "/usr/share/fonts/liberation/LiberationSans-Bold.ttf";

struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-text"));
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("f12-{tag}-{}", uuid::Uuid::new_v4()));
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

type MeshData = (Vec<[f64; 3]>, Vec<[u32; 3]>);

struct Doc<'a> {
    s: &'a Scratch,
    path: PathBuf,
}
impl<'a> Doc<'a> {
    fn import(s: &'a Scratch, source: &Path) -> Self {
        let path = s.path("doc");
        ok(run(s, &["model", "import", "--source", source.to_str().unwrap(), "--document", path.to_str().unwrap(), "--stl-unit-mm", "1"]));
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
    fn protect(&self, name: &str, lo: [f64; 3], hi: [f64; 3]) {
        let selection = self.select(&format!("{name}-select.json"), json!({"kind":"bounds","frame":"world","lo_mm":lo,"hi_mm":hi,"rule":"all_corners"}));
        let request = self.s.write(&format!("{name}.json"), &json!({"schema":"3dp/model-feature-request/1","expected_parent":self.head(),
            "declaration":{"name":name,"selections":[selection["id"]],"protect":true,"kind":"appearance",
                "constraints":[{"id":"keep-exact","purpose":"Keep these faces exactly unchanged through text edits",
                    "class":"hard_geometry","stage":"design",
                    "criterion":{"kind":"qualitative","criterion":"Protected rows remain exact"},
                    "evidence_method":"Exact face rows of the reopened revision","qualification":null,
                    "origin":{"kind":"declaration","conversation":"modeller-text-relief-test"}}]}}));
        ok(run(self.s, &["model", "feature", "--document", self.d(), "--request", request.to_str().unwrap()]));
    }
    fn text(&self, id: &str, parameters: Value) -> (i32, Value, String) {
        let all = self.select(&format!("{id}-all.json"), json!({"kind":"all"}));
        let request = self.s.write(&format!("{id}.json"), &json!({"schema":"3dp/model-edit-request/1","request_id":id,
            "expected_parent":self.head(),
            "operations":[{"id":"op","selection":{"kind":"stored","selection":all},"edit":{"kind":"text","parameters":parameters}}],
            "require":{"checks":CHECKS,"options":{"scope":"world","intersections":{"scope":"all_objects"}}}}));
        run(self.s, &["model", "edit", "--document", self.d(), "--request", request.to_str().unwrap()])
    }
    fn record(&self, revision: &str) -> Value {
        serde_json::from_slice(&fs::read(self.path.join("revisions").join(revision).join("record.json")).unwrap()).unwrap()
    }
    fn mesh(&self, revision: &str) -> MeshData {
        let record = self.record(revision);
        let read = |kind: &str| fs::read(self.path.join(record["meshes"][0][kind]["path"].as_str().unwrap())).unwrap();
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

fn volume((p, t): &MeshData) -> f64 {
    t.iter()
        .map(|row| {
            let [a, b, c] = row.map(|i| p[i as usize]);
            a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0]) + a[2] * (b[0] * c[1] - b[1] * c[0])
        })
        .sum::<f64>()
        / 6.0
}

/// Area of faces lying on z = `z` (within `tol`) whose normal points along `sign` z.
fn plane_area((p, t): &MeshData, z: f64, tol: f64, sign: f64) -> f64 {
    t.iter()
        .map(|row| {
            let [a, b, c] = row.map(|i| p[i as usize]);
            if [a, b, c].iter().any(|q| (q[2] - z).abs() > tol) {
                return 0.0;
            }
            let nz = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            if nz * sign > 0.0 { nz.abs() / 2.0 } else { 0.0 }
        })
        .sum()
}

fn face_keys((p, t): &MeshData, faces: impl Iterator<Item = usize>) -> Vec<[[u64; 3]; 3]> {
    let mut out: Vec<[[u64; 3]; 3]> = faces
        .map(|f| {
            let k = t[f].map(|i| p[i as usize].map(|v| (v + 0.0).to_bits()));
            let s = (0..3).min_by_key(|&s| k[s]).unwrap();
            [k[s], k[(s + 1) % 3], k[(s + 2) % 3]]
        })
        .collect();
    out.sort_unstable();
    out
}

/// Shoelace area of the footprint file the adapter received (signed sum: holes subtract).
fn footprint_area(doc: &Doc, effect: &Value) -> f64 {
    let attempt = effect["blender"]["attempt"].as_str().unwrap();
    let file: Value = serde_json::from_slice(&fs::read(doc.path.join(attempt).join("in/footprint.json")).unwrap()).unwrap();
    file["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| {
            let pts: Vec<[f64; 2]> = path.as_array().unwrap().iter().map(|q| [q[0].as_f64().unwrap(), q[1].as_f64().unwrap()]).collect();
            let n = pts.len();
            (0..n).map(|i| pts[i][0] * pts[(i + 1) % n][1] - pts[(i + 1) % n][0] * pts[i][1]).sum::<f64>() / 2.0
        })
        .sum()
}

/// Binary STL of a closed 40 x 20 x 5 mm plate whose top and bottom are 1 mm grids.
fn plate(path: &Path) {
    let (nx, ny, w, d, h) = (40usize, 20usize, 40.0f64, 20.0f64, 5.0f64);
    let at = |i: usize, j: usize, z: f64| [-w / 2.0 + i as f64 * w / nx as f64, -d / 2.0 + j as f64 * d / ny as f64, z];
    let mut tris: Vec<[[f64; 3]; 3]> = Vec::new();
    for i in 0..nx {
        for j in 0..ny {
            let (a, b, c, e) = (at(i, j, h), at(i + 1, j, h), at(i + 1, j + 1, h), at(i, j + 1, h));
            tris.push([a, b, c]);
            tris.push([a, c, e]);
            let (a, b, c, e) = (at(i, j, 0.0), at(i + 1, j, 0.0), at(i + 1, j + 1, 0.0), at(i, j + 1, 0.0));
            tris.push([a, c, b]);
            tris.push([a, e, c]);
        }
    }
    // Boundary ring, counter-clockwise seen from above; walls face outward.
    let mut ring = Vec::new();
    ring.extend((0..nx).map(|i| (i, 0)));
    ring.extend((0..ny).map(|j| (nx, j)));
    ring.extend((0..nx).map(|i| (nx - i, ny)));
    ring.extend((0..ny).map(|j| (0, ny - j)));
    for k in 0..ring.len() {
        let (p, q) = (ring[k], ring[(k + 1) % ring.len()]);
        let (a0, b0, a1, b1) = (at(p.0, p.1, 0.0), at(q.0, q.1, 0.0), at(p.0, p.1, h), at(q.0, q.1, h));
        tris.push([a0, b0, b1]);
        tris.push([a0, b1, a1]);
    }
    let mut bytes = vec![0u8; 80];
    bytes.extend_from_slice(&(tris.len() as u32).to_le_bytes());
    for t in &tris {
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

fn sha256(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(fs::read(path).unwrap_or_else(|e| panic!("system font {}: {e}", path.display())))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn font() -> Value {
    json!({"path":FONT,"sha256":sha256(Path::new(FONT))})
}

fn emboss(text: &str, cap: f64, anchor: [f64; 3]) -> Value {
    json!({"text":text,"font":font(),"mode":"emboss","cap_height_mm":cap,"depth_mm":0.6,
        "placement":{"anchor_mm":anchor,"normal":[0,0,1],"up":[0,1,0]},"min_stroke_mm":0.42})
}

#[test]
fn flat_plate_text_matches_native_polygon_area_and_keeps_protected_faces_exact() {
    let s = Scratch::new("plate");
    let source = s.path("plate.stl");
    plate(&source);
    let doc = Doc::import(&s, &source);
    // A protected strip of the top grid to the right of the lettering.
    doc.protect("keep", [13.9, -10.1, 4.9], [20.1, 10.1, 5.1]);
    let before_rev = doc.head()["revision"].as_str().unwrap().to_owned();
    let before = doc.mesh(&before_rev);
    let protected_before: Vec<usize> = (0..before.1.len())
        .filter(|&f| before.1[f].iter().all(|&v| before.0[v as usize][0] >= 14.0 - 1e-9 && before.0[v as usize][2] == 5.0))
        .collect();
    assert_eq!(protected_before.len(), 6 * 20 * 2);

    // Emboss: positive and analytic.
    let reply = ok(doc.text("emboss-fm12", emboss("FM12", 5.0, [-6.0, 0.0, 5.0])));
    let effect = &reply["edit"]["effects"]["operations"][0];
    let text = &effect["text"];
    assert_eq!(effect["blender"]["backend"]["native"], false);
    assert_eq!(text["backend"]["kind"], "blender_adapter");
    assert_eq!(text["plan"]["text"], "FM12");
    assert_eq!(text["plan"]["font"]["sha256"], font()["sha256"]);
    let area = footprint_area(&doc, effect);
    let plan_area = text["plan"]["footprint_area_mm2"].as_f64().unwrap();
    assert!((area - plan_area).abs() <= 1e-9 * area, "{area} vs {plan_area}");
    // The footprint is the union of the glyphs laid out without overlap: it equals the sum of
    // the native glyph areas (font units) times the scale squared, to flattening tolerance.
    let scale = text["plan"]["scale_mm_per_unit"].as_f64().unwrap();
    let glyph_sum: f64 = text["plan"]["glyphs"].as_array().unwrap().iter().map(|g| g["area_units2"].as_f64().unwrap()).sum::<f64>() * scale * scale;
    assert!((glyph_sum - area).abs() <= 2e-3 * area, "glyph sum {glyph_sum} vs footprint {area}");
    for g in text["glyph_cross_check"].as_array().unwrap() {
        assert!(g["relative_difference"].as_f64().unwrap() <= 0.002, "{g}");
    }
    let after_rev = revision(&reply);
    let after = doc.mesh(&after_rev);
    let dv = volume(&after) - volume(&before);
    assert!((dv - area * 0.6).abs() <= 1e-5 * area * 0.6, "volume change {dv} vs {}", area * 0.6);
    let top = plane_area(&after, 5.6, 1e-4, 1.0);
    assert!((top - area).abs() <= 1e-4 * area, "glyph tops {top} vs footprint {area}");
    // Untouched plate top remains at z = 5 with the footprint removed from it.
    let plate_top = plane_area(&after, 5.0, 0.0, 1.0);
    assert!((plate_top - (800.0 - area)).abs() <= 1e-4 * 800.0, "{plate_top}");
    // Protected strip byte-identical.
    let protected_after: Vec<usize> = (0..after.1.len())
        .filter(|&f| after.1[f].iter().all(|&v| after.0[v as usize][0] >= 14.0 - 1e-9 && after.0[v as usize][2] == 5.0))
        .collect();
    assert_eq!(face_keys(&before, protected_before.iter().copied()), face_keys(&after, protected_after.iter().copied()));
    assert_eq!(text["shells_after"], 1);

    // Engrave on the underside: the volume falls by the footprint area times the depth.
    let reply = ok(doc.text(
        "engrave-12",
        json!({"text":"12","font":font(),"mode":"engrave","cap_height_mm":5.0,"depth_mm":0.8,
            "placement":{"anchor_mm":[0.0,0.0,0.0],"normal":[0,0,-1],"up":[0,1,0]},"min_stroke_mm":0.42}),
    ));
    let effect = &reply["edit"]["effects"]["operations"][0];
    let area = footprint_area(&doc, effect);
    let engraved = doc.mesh(&revision(&reply));
    let dv = volume(&engraved) - volume(&after);
    assert!((dv + area * 0.8).abs() <= 1e-5 * area * 0.8, "engrave volume change {dv} vs {}", -area * 0.8);
    // Groove floors face down (out of the groove) at z = 0.8.
    let floor = plane_area(&engraved, 0.8, 1e-4, -1.0);
    assert!((floor - area).abs() <= 1e-4 * area, "groove floor {floor} vs footprint {area}");
    assert_eq!(effect["text"]["plan"]["attachment"]["min_remaining_wall_mm"].as_f64().unwrap(), 5.0 - 0.8);
}

#[test]
fn printability_protection_font_and_attachment_refusals_happen_before_blender() {
    let s = Scratch::new("refuse");
    let source = s.path("plate.stl");
    plate(&source);
    let doc = Doc::import(&s, &source);
    doc.protect("keep", [13.9, -10.1, 4.9], [20.1, 10.1, 5.1]);
    let head = doc.head();

    // Text too small for the Q2 line width: the measured stroke width is named.
    let body = refused(doc.text("small", emboss("FM12", 1.0, [-6.0, 0.0, 5.0])), 1, "edit_text_stroke_too_thin");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("Measured stroke width 0.1") && message.contains("0.420 mm"), "{message}");
    // Letters pushed together: four I stems (1.05 mm wide, 0.97 mm apart at 5 mm cap height)
    // with -0.72 mm spacing leave 0.25 mm gaps along their full height.
    let mut tight = emboss("IIII", 5.0, [-6.0, 0.0, 5.0]);
    tight["letter_spacing_mm"] = json!(-0.72);
    let body = refused(doc.text("tight", tight), 1, "edit_text_gap_too_narrow");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("Measured gap between strokes 0.25"), "{message}");
    // Engraving deeper than the 5 mm plate allows with a 0.87 mm floor.
    let mut deep = emboss("FM12", 5.0, [-6.0, 0.0, 5.0]);
    deep["mode"] = json!("engrave");
    deep["depth_mm"] = json!(4.5);
    let body = refused(doc.text("deep", deep), 1, "edit_text_wall_too_thin");
    assert!(body["error"]["message"].as_str().unwrap().contains("leaves 0.500 mm"), "{body}");
    // Across the protected strip.
    let body = refused(doc.text("across", emboss("FM12", 5.0, [12.0, 0.0, 5.0])), 2, "edit_text_protected");
    assert!(body["error"]["message"].as_str().unwrap().contains("\"keep\""), "{body}");
    // A font whose bytes changed since its hash was declared.
    let changed = s.path("changed.ttf");
    let mut bytes = fs::read(FONT).unwrap();
    bytes.push(0);
    fs::write(&changed, bytes).unwrap();
    let mut wrong = emboss("FM12", 5.0, [-6.0, 0.0, 5.0]);
    wrong["font"]["path"] = json!(changed);
    refused(doc.text("font", wrong), 5, "edit_text_font_changed");
    // Floating 1 mm above the plate.
    let body = refused(doc.text("float", emboss("FM12", 5.0, [-6.0, 0.0, 6.0])), 1, "edit_text_not_attached");
    assert!(body["error"]["message"].as_str().unwrap().contains("largest gap 1.000 mm"), "{body}");
    // Off the edge of the plate.
    refused(doc.text("edge", emboss("FM12", 5.0, [-18.0, 0.0, 5.0])), 1, "edit_text_not_attached");

    assert_eq!(doc.attempts(), 0, "no refusal above may start Blender");
    assert_eq!(doc.head(), head, "nothing was published");
    // Contrast: the same request placed on the plate is accepted.
    ok(doc.text("placed", emboss("FM12", 5.0, [-6.0, 0.0, 5.0])));
    assert_eq!(doc.attempts(), 1);
}

#[test]
fn prepare_plans_an_ordinary_text_step_after_the_base() {
    let s = Scratch::new("prepare");
    let source = s.path("plate.stl");
    plate(&source);
    let doc = Doc::import(&s, &source);
    let request = |text: Value| {
        json!({"schema":"3dp/model-prepare-request/1","request_id":"text-plan","expected_parent":doc.head(),
            "target_height_mm":5.0,"min_wall":{"mm":0.9},"base":{"kind":"none"},"thicken":{"skip":true},
            "slice":{"process":"process-0.16-figurine.json","filaments":"filament-pla-pink.json"},"text":text})
    };
    let plan = |name: &str, body: Value| {
        let path = s.write(name, &body);
        run(&s, &["model", "prepare", "--document", doc.d(), "--request", path.to_str().unwrap(), "--output", s.path("run").to_str().unwrap(), "--plan-only"])
    };
    let with = ok(plan("with.json", request(json!([{"text":"FM12","font":font(),"mode":"emboss","cap_height_mm":5.0,"depth_mm":0.6,
        "placement":{"anchor_mm":[-6.0,0.0,5.0],"normal":[0,0,1],"up":[0,1,0]}}]))));
    let names: Vec<&str> = with["plan"]["steps"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["scale_place", "check", "repair", "thicken", "base", "text", "export", "slice", "feedback"]);
    let op = &with["plan"]["steps"][5]["operations"][0];
    assert_eq!(op["op"], "text");
    // The stroke minimum is bound to the slice process's outer wall line width.
    assert_eq!(op["parameters"]["min_stroke_mm"], 0.42);
    assert_eq!(op["parameters"]["line_width"]["source"]["pointer"], "/outer_wall_line_width");
    assert_eq!(op["parameters"]["line_width"]["source"]["sha256"].as_str().unwrap().len(), 64);
    let without = ok(plan("without.json", request(json!([]))));
    let names: Vec<&str> = without["plan"]["steps"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert!(!names.contains(&"text"));
    assert_eq!(names.len(), 8);
    // A malformed text item is refused at expansion.
    refused(plan("bad.json", request(json!([{"text":"FM12","mode":"emboss"}]))), 2, "prepare_invalid_request");
}
