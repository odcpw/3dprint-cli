//! FM14 `model prepare` and its ordering fixes, through the real `model` CLI.
//!
//! The sculpture is a box union meshed here on one explicit lattice, so every expectation is a
//! literal of the design: a 16 x 12 x 4 mm block, a 6 x 4 x 6 mm "face" tower, a 0.6 mm "ear"
//! plate on the tower, an unprotected 0.6 mm fin on the block and a 0.4 x 0.4 x 1 mm ornament
//! spike. The recipe runs the real native kernels, the real construct worker and the real
//! offline QIDI Studio route (`3dp slice --route qidi`); nothing is mocked. Without QIDI the
//! live tests fail unless FMODELLER_ALLOW_NO_QIDI=1 is set, in which case they say so and stop.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-prepare-tests"));
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("t-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("worker-scratch")).unwrap();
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

fn run_in(scratch: &Scratch, args: &[&str]) -> (i32, Value, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1790467200")
        .env("FMODELLER_WORKER_SCRATCH", scratch.path("worker-scratch"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!("{error}: stdout={} stderr={stderr}", String::from_utf8_lossy(&output.stdout))
    });
    assert_eq!(body["schema"], "3dp/1", "{body} {stderr}");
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
    body
}
fn binding(v: &Value) -> Value {
    json!({"document_id":v["document_id"],"revision":v["revision"],"revision_sha256":v["revision_sha256"]})
}

// ------------------------------------------------------------------ lattice fixture

type Box3 = ([f64; 3], [f64; 3]);

/// Boundary of a union of lattice-aligned boxes: one outward quad per filled-cell face whose
/// neighbour is empty. Shared lattice lines make it watertight.
fn lattice_stl(xs: &[f64], ys: &[f64], zs: &[f64], boxes: &[Box3]) -> String {
    let filled = |i: isize, j: isize, k: isize| -> bool {
        if i < 0 || j < 0 || k < 0 {
            return false;
        }
        let (i, j, k) = (i as usize, j as usize, k as usize);
        if i + 1 >= xs.len() || j + 1 >= ys.len() || k + 1 >= zs.len() {
            return false;
        }
        let c = [0.5 * (xs[i] + xs[i + 1]), 0.5 * (ys[j] + ys[j + 1]), 0.5 * (zs[k] + zs[k + 1])];
        boxes.iter().any(|(lo, hi)| (0..3).all(|a| c[a] > lo[a] && c[a] < hi[a]))
    };
    let mut out = String::from("solid lattice\n");
    let mut quad = |q: [[f64; 3]; 4]| {
        for t in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
            out.push_str("facet normal 0 0 0\nouter loop\n");
            for v in t {
                out.push_str(&format!("vertex {} {} {}\n", v[0], v[1], v[2]));
            }
            out.push_str("endloop\nendfacet\n");
        }
    };
    for i in 0..(xs.len() - 1) as isize {
        for j in 0..(ys.len() - 1) as isize {
            for k in 0..(zs.len() - 1) as isize {
                if !filled(i, j, k) {
                    continue;
                }
                let (x0, x1) = (xs[i as usize], xs[i as usize + 1]);
                let (y0, y1) = (ys[j as usize], ys[j as usize + 1]);
                let (z0, z1) = (zs[k as usize], zs[k as usize + 1]);
                if !filled(i + 1, j, k) {
                    quad([[x1, y0, z0], [x1, y1, z0], [x1, y1, z1], [x1, y0, z1]]);
                }
                if !filled(i - 1, j, k) {
                    quad([[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]]);
                }
                if !filled(i, j + 1, k) {
                    quad([[x0, y1, z0], [x0, y1, z1], [x1, y1, z1], [x1, y1, z0]]);
                }
                if !filled(i, j - 1, k) {
                    quad([[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]]);
                }
                if !filled(i, j, k + 1) {
                    quad([[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]]);
                }
                if !filled(i, j, k - 1) {
                    quad([[x0, y0, z0], [x0, y1, z0], [x1, y1, z0], [x1, y0, z0]]);
                }
            }
        }
    }
    out.push_str("endsolid lattice\n");
    out
}

const BLOCK: Box3 = ([-8.0, -6.0, 0.0], [8.0, 6.0, 4.0]);
const FACE: Box3 = ([-3.0, -2.0, 4.0], [3.0, 2.0, 10.0]);
const EAR: Box3 = ([-0.3, -1.5, 10.0], [0.3, 1.5, 14.0]);
const FIN: Box3 = ([5.7, -4.0, 4.0], [6.3, 4.0, 12.0]);
const ORNAMENT: Box3 = ([-6.4, 4.0, 4.0], [-6.0, 4.4, 5.0]);
/// Second fin for the declared-gap case: a 0.7 mm slot between x 6.3 and 7.0.
const FIN_B: Box3 = ([7.0, -4.0, 4.0], [7.6, 4.0, 12.0]);

fn lines(fixed: &[f64], lo: f64, hi: f64, step: f64) -> Vec<f64> {
    let mut v: Vec<f64> = fixed.to_vec();
    let n = ((hi - lo) / step).round() as i64;
    v.extend((0..=n).map(|i| lo + step * i as f64));
    v.sort_by(f64::total_cmp);
    v.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    v
}

fn sculpture(with_gap: bool) -> String {
    let xs = lines(&[-8.0, -6.4, -6.0, -3.0, -0.3, 0.3, 3.0, 5.7, 6.3, 7.0, 7.6, 8.0], 0.0, 0.0, 1.0);
    let ys = lines(&[-6.0, 4.4, 6.0], -4.0, 4.0, 0.5);
    let zs = lines(&[0.0, 2.0], 4.0, 14.0, 0.5);
    let mut boxes = vec![BLOCK, FACE, EAR, FIN, ORNAMENT];
    if with_gap {
        boxes.push(FIN_B);
    }
    lattice_stl(&xs, &ys, &zs, &boxes)
}

struct Doc {
    path: PathBuf,
}
impl Doc {
    fn arg(&self) -> &str {
        self.path.to_str().unwrap()
    }
    fn head(&self, s: &Scratch) -> Value {
        binding(&ok(run_in(s, &["model", "status", "--document", self.arg()]))["document"])
    }
    fn select_box(&self, s: &Scratch, name: &str, b: Box3) -> Value {
        let e = 1e-6;
        let request = s.write(
            &format!("select-{name}.json"),
            &json!({"schema":"3dp/model-selection-request/1","model":self.head(s),
                "query":{"kind":"bounds","frame":"world","lo_mm":[b.0[0]-e,b.0[1]-e,b.0[2]-e],
                    "hi_mm":[b.1[0]+e,b.1[1]+e,b.1[2]+e],"rule":"all_corners"}}),
        );
        ok(run_in(s, &["model", "select", "--document", self.arg(), "--request", request.to_str().unwrap()]))["selection"].clone()
    }
    fn feature(&self, s: &Scratch, name: &str, selection: &Value, protect: bool, kind: &str) -> Value {
        let mut declaration = json!({"name":name,"selections":[selection["id"]],"protect":protect,"kind":kind});
        if protect {
            // A protected feature carries its conversation intent, as checked export requires.
            declaration["constraints"] = json!([{"id":format!("{name}-preserve"),"purpose":format!("Keep the {name} unchanged"),
                "class":"hard_geometry","stage":"design","criterion":{"kind":"qualitative","criterion":format!("Preserve the selected {name} geometry")},
                "evidence_method":"Exact selected face geometry comparison","qualification":null,
                "origin":{"kind":"declaration","conversation":format!("modeller-prepare-test:{name}")}}]);
        }
        let request = s.write(
            &format!("feature-{name}.json"),
            &json!({"schema":"3dp/model-feature-request/1","expected_parent":self.head(s),"declaration":declaration}),
        );
        ok(run_in(s, &["model", "feature", "--document", self.arg(), "--request", request.to_str().unwrap()]))
    }
}

fn import(s: &Scratch, name: &str, stl: &str) -> Doc {
    let source = s.path(&format!("{name}.stl"));
    fs::write(&source, stl).unwrap();
    let path = s.path(name);
    ok(run_in(s, &["model", "import", "--source", source.to_str().unwrap(), "--document", path.to_str().unwrap(), "--stl-unit-mm", "1"]));
    Doc { path }
}

/// The conversation-named features of the sculpture: face, ear (fragile), ornament.
fn named_sculpture(s: &Scratch, name: &str, with_gap: bool) -> Doc {
    let doc = import(s, name, &sculpture(with_gap));
    let face = doc.select_box(s, "face", ([-3.0, -2.0, 4.0], [3.0, 2.0, 10.0]));
    doc.feature(s, "face", &face, true, "appearance");
    let ear = doc.select_box(s, "ear", ([-0.3, -1.5, 10.0], [0.3, 1.5, 14.0]));
    doc.feature(s, "ear", &ear, true, "fragile");
    let ornament = doc.select_box(s, "ornament", ([-6.4, 4.0, 4.0], [-6.0, 4.4, 5.0]));
    doc.feature(s, "ornament", &ornament, true, "ornament");
    doc
}

fn qidi_unavailable(code: i32, body: &Value) -> bool {
    let unavailable = code == 3
        && body["error"]["field"] == "slice"
        && std::env::var_os("FMODELLER_ALLOW_NO_QIDI").is_some();
    if unavailable {
        eprintln!("QIDI Studio unavailable; live prepare test not run: {}", body["error"]);
    }
    unavailable
}

fn prepare_request(doc: &Doc, s: &Scratch, id: &str, min_wall: f64) -> Value {
    json!({"schema":"3dp/model-prepare-request/1","request_id":id,"expected_parent":doc.head(s),
        "intent":"make this printable at 16 mm, keep the face, ear and ornament, give it a stable base",
        "target_height_mm":16.0,"protect":["face","ear","ornament"],"fragile":["ear"],
        "min_wall":{"mm":min_wall},
        "thicken":{"permit":["ear"]},
        "base":{"kind":"attached","height_mm":2.0,"overlap_mm":0.4,"margin_mm":1.0,"shape":"box",
            "magnet_recess":{"diameter_mm":4.2,"depth_mm":1.0,"min_wall_mm":1.0}},
        "slice":{"process":"process-0.16-figurine.json","filaments":"filament-pla-white.json"},
        "accept":{"protected_thin":["ornament"]}})
}

fn prepare(s: &Scratch, doc: &Doc, request: &Value, file: &str, output: &str, extra: &[&str]) -> (i32, Value, String) {
    let path = s.write(file, request);
    let out = s.path(output);
    let mut args = vec!["model", "prepare", "--document", doc.arg(), "--request", path.to_str().unwrap(), "--output", out.to_str().unwrap()];
    args.extend_from_slice(extra);
    run_in(s, &args)
}

fn read_3mf(path: &Path) -> String {
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut xml = String::new();
    archive.by_name("3D/3dmodel.model").unwrap().read_to_string(&mut xml).unwrap();
    xml
}

/// Exported world triangles of a 3MF, read independently of the modeller's codec.
fn triangles_3mf(xml: &str) -> Vec<[[f64; 3]; 3]> {
    let attr = |tag: &str, key: &str| -> f64 {
        let k = format!("{key}=\"");
        let i = tag.find(&k).unwrap() + k.len();
        tag[i..i + tag[i..].find('"').unwrap()].parse().unwrap()
    };
    let mut vertices = Vec::new();
    let mut triangles = Vec::new();
    for tag in xml.split('<') {
        if tag.starts_with("vertex ") {
            vertices.push([attr(tag, "x"), attr(tag, "y"), attr(tag, "z")]);
        } else if tag.starts_with("triangle ") {
            let v = [attr(tag, "v1"), attr(tag, "v2"), attr(tag, "v3")].map(|i| vertices[i as usize]);
            triangles.push(v);
        }
    }
    triangles
}

fn triangle_sets(xml: &str) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let mut current: Option<String> = None;
    for tag in xml.split('<') {
        if let Some(rest) = tag.strip_prefix("t:triangleset ") {
            let i = rest.find("name=\"").unwrap() + 6;
            let name = rest[i..i + rest[i..].find('"').unwrap()].to_string();
            out.insert(name.clone(), 0);
            current = Some(name);
        } else if let Some(rest) = tag.strip_prefix("t:refrange ") {
            let num = |k: &str| -> u64 {
                let i = rest.find(k).unwrap() + k.len();
                rest[i..i + rest[i..].find('"').unwrap()].parse().unwrap()
            };
            *out.get_mut(current.as_ref().unwrap()).unwrap() += num("endindex=\"") - num("startindex=\"") + 1;
        } else if tag.starts_with("t:ref ") {
            *out.get_mut(current.as_ref().unwrap()).unwrap() += 1;
        }
    }
    out
}

/// Width of the ear at its middle, measured on the exported surface: the x extent of export
/// vertices with |y| <= 0.5 inside the ear's core height band (after the declared mapping).
fn ear_width(triangles: &[[[f64; 3]; 3]], s: f64, dz: f64) -> f64 {
    let (zlo, zhi) = (s * 11.5 + dz, s * 12.5 + dz);
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for t in triangles {
        for p in t {
            if p[2] >= zlo && p[2] <= zhi && p[1].abs() <= 0.5 && p[0].abs() < 1.5 {
                lo = lo.min(p[0]);
                hi = hi.max(p[0]);
            }
        }
    }
    hi - lo
}

/// Every literal triangle of `b`'s exterior on the design lattice, mapped by s*p + (0,0,dz),
/// must appear in the export (independent of every modeller digest).
fn assert_box_surface_exported(triangles: &[[[f64; 3]; 3]], design: &str, b: Box3, s: f64, dz: f64, label: &str) -> usize {
    let mut exported: Vec<[i64; 9]> = triangles
        .iter()
        .map(|t| {
            let mut k = [0i64; 9];
            for c in 0..3 {
                for a in 0..3 {
                    k[c * 3 + a] = (t[c][a] * 1e9).round() as i64;
                }
            }
            k
        })
        .collect();
    exported.sort_unstable();
    let mut found = 0;
    let mut corners = Vec::new();
    for line in design.lines() {
        if let Some(rest) = line.strip_prefix("vertex ") {
            let v: Vec<f64> = rest.split_whitespace().map(|x| x.parse().unwrap()).collect();
            corners.push([v[0], v[1], v[2]]);
            if corners.len() == 3 {
                let inside = corners.iter().all(|p| (0..3).all(|a| p[a] >= b.0[a] - 1e-9 && p[a] <= b.1[a] + 1e-9));
                if inside && corners.iter().any(|p| p[2] > b.0[2] + 1e-9) {
                    let mut k = [0i64; 9];
                    for c in 0..3 {
                        let m = [s * corners[c][0], s * corners[c][1], s * corners[c][2] + dz];
                        for a in 0..3 {
                            k[c * 3 + a] = (m[a] * 1e9).round() as i64;
                        }
                    }
                    assert!(exported.binary_search(&k).is_ok(), "{label}: mapped design triangle {corners:?} missing from export");
                    found += 1;
                }
                corners.clear();
            }
        }
    }
    assert!(found > 0, "{label}: no design triangles");
    found
}

fn step<'a>(result: &'a Value, name: &str) -> &'a Value {
    result["steps"].as_array().unwrap().iter().find(|s| s["name"] == name).unwrap()
}

// ------------------------------------------------------------------ live recipe tests

#[test]
fn recipe_prepares_slices_and_maps_feedback_then_reruns_one_changed_parameter() {
    let s = Scratch::new();
    let doc = named_sculpture(&s, "statue", false);
    let start = doc.head(&s);
    let request = prepare_request(&doc, &s, "statue-1", 1.0);

    // Ordinary preparation should never lose protected features just because a flag was omitted.
    let draft = ok(run_in(&s, &["model", "prepare", "--document", doc.arg(),
        "--height-mm", "16", "--base-mm", "2", "--plan-only"]));
    let template = &draft["request_template"];
    assert_eq!(template["expected_parent"], start);
    for name in ["face", "ear", "ornament"] {
        assert!(template["protect"].as_array().unwrap().iter().any(|n| n == name));
    }
    let replay = ok(prepare(&s, &doc, template, "draft.json", "replay", &["--plan-only"]));
    assert_eq!(replay["plan"], draft["plan"]);
    assert!(!s.path("replay").exists());

    // The fixed expansion is returned before anything runs, and changes nothing.
    let planned = ok(prepare(&s, &doc, &request, "plan.json", "plan-run", &["--plan-only"]));
    let names: Vec<&str> = planned["plan"]["steps"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["scale_place", "check", "repair", "thicken", "base", "export", "slice", "feedback"]);
    assert_eq!(doc.head(&s), start);
    assert!(!s.path("plan-run").exists());
    let scale = (16.0 - ((2.0 - 0.4) - 0.0)) / 14.0;
    assert!((planned["plan"]["uniform_scale"].as_f64().unwrap() - scale).abs() < 1e-15);

    let (code, result, stderr) = prepare(&s, &doc, &request, "prepare-1.json", "run-1", &[]);
    if qidi_unavailable(code, &result) {
        return;
    }
    assert_eq!(code, 0, "{result} {stderr}");
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(result["ready"], true, "{}", result["not_ready_reasons"]);
    for name in names {
        assert_eq!(step(&result, name)["status"], "completed", "{name}: {}", step(&result, name));
    }
    // Step 1: one declared similarity, baked, recorded.
    let mapping = &step(&result, "scale_place")["summary"]["mappings"][0];
    assert_eq!(mapping["store"], "bake");
    assert!((mapping["uniform_scale"].as_f64().unwrap() - scale).abs() < 1e-15);
    // Step 4: the permitted fragile ear and the unprotected fin were thickened; the ornament,
    // protected and thinner than the minimum, was reported and never edited.
    let targets = step(&result, "thicken")["summary"]["targets"].as_array().unwrap().clone();
    assert!(targets.iter().any(|t| t["feature"] == "ear" && t["outcome"] == "thickened"), "{targets:?}");
    assert!(targets.iter().any(|t| t["feature"].as_str().unwrap().starts_with("thin-auto") && t["outcome"] == "thickened"), "{targets:?}");
    let residuals = result["residuals"].as_array().unwrap();
    assert!(residuals.iter().any(|r| r["kind"] == "protected_thin_region" && r["feature"] == "ornament" && r["accepted"] == true && r["blocking"] == false), "{residuals:?}");
    // Protected features unchanged up to the declared mapping (the recipe's own multiset proof)...
    for p in result["protected_preservation"].as_array().unwrap() {
        if p["feature"] != "ear" {
            assert_eq!(p["unchanged_up_to_mapping"], true, "{p}");
            assert!(p["max_deviation_from_declared_mm"].as_f64().unwrap() < 1e-12, "{p}");
        }
    }
    // ...and independently: every literal face and ornament triangle, scaled and lifted by the
    // declared mapping, is in the exported 3MF.
    let export = &result["export"];
    assert_eq!(export["format"], "3mf");
    let xml = read_3mf(Path::new(export["mesh"].as_str().unwrap()));
    let triangles = triangles_3mf(&xml);
    let design = sculpture(false);
    let dz = 2.0 - 0.4;
    assert_box_surface_exported(&triangles, &design, ([-3.0, -2.0, 4.0], [3.0, 2.0, 10.0 - 1e-9]), scale, dz, "face sides");
    assert_box_surface_exported(&triangles, &design, ORNAMENT, scale, dz, "ornament");
    // The ear reached the declared 1.0 mm (tolerance 0.03), from 0.6 * s.
    let width = ear_width(&triangles, scale, dz);
    assert!(width >= 1.0 - 0.03 - 1e-9 && width < 1.15, "ear width {width}");
    // Height: the finished object is 16 mm tall on a flat base (the thickened ear's top rim
    // may rise by the inflate's sub-micron mitre; 0.01 mm bounds it).
    let dims = &result["measurements"]["final_dimensions_mm"];
    assert!((dims[2].as_f64().unwrap() - 16.0).abs() < 0.01, "{dims}");
    assert!(result["measurements"]["final_bounds_mm"][0][2].as_f64().unwrap().abs() < 1e-12);
    assert!(result["measurements"]["bed_contact"]["flat_downward_area_mm2"].as_f64().unwrap() > 100.0);
    // Step 6: the 3MF names the features as triangle sets matching the feature map.
    let sets = triangle_sets(&xml);
    for f in export["features"].as_array().unwrap() {
        assert_eq!(sets.get(f["name"].as_str().unwrap()).copied(), f["faces"].as_u64(), "{f} {sets:?}");
    }
    assert!(sets.contains_key("face") && sets.contains_key("ear") && sets.contains_key("ornament"));
    // Step 7: the existing QIDI route sliced exactly that export, offline.
    let slice = &result["slice"];
    assert_eq!(slice["input_mesh_sha256"], export["mesh_sha256"]);
    assert_eq!(slice["printing"], false);
    assert!(slice["grams"].as_f64().unwrap() > 0.0);
    // Step 8: feedback has one row per named feature.
    let rows = result["feedback"]["summary_per_feature"].as_array().unwrap();
    for name in ["face", "ear", "ornament"] {
        assert!(rows.iter().any(|r| r["name"] == name), "{rows:?}");
    }
    // Matched views of the placed and the final model.
    if result["views"]["status"] == "rendered" {
        assert_eq!(result["views"]["before"].as_array().unwrap().len(), result["views"]["after"].as_array().unwrap().len());
    }

    // Rerun from thicken with one changed parameter: min wall 1.0 -> 1.2.
    let mut changed = request.clone();
    changed["request_id"] = json!("statue-2");
    changed["min_wall"] = json!({"mm":1.2});
    let run1 = s.path("run-1");
    let (code, rerun, stderr) = prepare(&s, &doc, &changed, "prepare-2.json", "run-2", &["--resume", run1.to_str().unwrap(), "--from-step", "thicken"]);
    assert_eq!(code, 0, "{rerun} {stderr}");
    for name in ["scale_place", "check", "repair"] {
        assert_eq!(step(&rerun, name)["status"], "reused");
    }
    assert!(!rerun["rewind"]["undone"].as_array().unwrap().is_empty());
    let xml2 = read_3mf(Path::new(rerun["export"]["mesh"].as_str().unwrap()));
    let width2 = ear_width(&triangles_3mf(&xml2), scale, dz);
    assert!(width2 >= 1.2 - 0.03 - 1e-9 && width2 > width + 0.1, "ear width {width} -> {width2}");
    assert_ne!(rerun["slice"]["gcode"]["sha256"], slice["gcode"]["sha256"]);

    // Rerun from the first step with a changed base height (2 -> 3 mm): the base intent fixes
    // the declared placement, so the walk-back reaches the start and every step reruns.
    let mut taller = changed.clone();
    taller["request_id"] = json!("statue-2b");
    taller["base"]["height_mm"] = json!(3.0);
    let run2 = s.path("run-2");
    let (code, rebased, stderr) = prepare(&s, &doc, &taller, "prepare-2b.json", "run-2b", &["--resume", run2.to_str().unwrap(), "--from-step", "scale_place"]);
    assert_eq!(code, 0, "{rebased} {stderr}");
    let scale3 = (16.0 - ((3.0 - 0.4) - 0.0)) / 14.0;
    assert!((rebased["plan"]["uniform_scale"].as_f64().unwrap() - scale3).abs() < 1e-15);
    let tri3 = triangles_3mf(&read_3mf(Path::new(rebased["export"]["mesh"].as_str().unwrap())));
    let half_w = (scale3 * 16.0 + 2.0) / 2.0;
    let on_top_edge = |z: f64| tri3.iter().flatten().any(|p| (p[0].abs() - half_w).abs() < 1e-9 && (p[2] - z).abs() < 1e-9);
    assert!(on_top_edge(3.0) && !on_top_edge(2.0), "the base edge now rises to z = 3");
    assert!((rebased["measurements"]["final_dimensions_mm"][2].as_f64().unwrap() - 16.0).abs() < 0.01);
    assert_box_surface_exported(&tri3, &design, ORNAMENT, scale3, 3.0 - 0.4, "ornament after the base change");

    // Planted: a rerun from base that changes an earlier step (the target height) is refused.
    let mut moved = changed.clone();
    moved["request_id"] = json!("statue-3");
    moved["target_height_mm"] = json!(18.0);
    let run2 = s.path("run-2");
    let (code, body, _) = prepare(&s, &doc, &moved, "prepare-3.json", "run-3", &["--resume", run2.to_str().unwrap(), "--from-step", "base"]);
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["error"]["code"], "prepare_rerun_earlier_step_changed");
}

#[test]
fn exhausted_budget_and_failed_step_leave_nothing_ready() {
    let s = Scratch::new();
    let doc = named_sculpture(&s, "statue", false);
    // Planted: a zero thicken budget. Steps 1-3 run; thicken stops; nothing is exported.
    let mut request = prepare_request(&doc, &s, "budget-1", 1.0);
    request["budgets"] = json!({"steps":{"thicken":0}});
    let (code, result, _) = prepare(&s, &doc, &request, "budget.json", "run-budget", &[]);
    assert_eq!(code, 1, "{result}");
    assert_eq!(result["error"]["code"], "prepare_budget_exhausted", "{result}");
    let saved: Value = serde_json::from_slice(&fs::read(s.path("run-budget/result.json")).unwrap()).unwrap();
    assert_eq!(saved["status"], "failed");
    assert_eq!(saved["ready"], false);
    assert_eq!(saved["failure"]["step"], "thicken");
    assert!(saved["candidate"].is_null() && saved["export"].is_null() && saved["slice"].is_null());
    assert_eq!(step(&saved, "scale_place")["status"], "completed");
    assert_eq!(step(&saved, "export")["status"], "not_run");
    assert_eq!(saved["last_good_revision"], doc.head(&s));

    // Planted: a minimum wall the permitted cap cannot reach fails the inflate edit itself.
    let doc2 = named_sculpture(&s, "statue2", false);
    let request = prepare_request(&doc2, &s, "shortfall-1", 1.4);
    let before = doc2.head(&s);
    let (code, result, _) = prepare(&s, &doc2, &request, "shortfall.json", "run-shortfall", &[]);
    assert_eq!(code, 1, "{result}");
    let saved: Value = serde_json::from_slice(&fs::read(s.path("run-shortfall/result.json")).unwrap()).unwrap();
    assert_eq!(saved["ready"], false);
    assert_eq!(saved["failure"]["step"], "thicken");
    assert_eq!(saved["failure"]["code"], "edit_thickness_shortfall", "{}", saved["failure"]);
    assert_ne!(saved["last_good_revision"], before);
    assert!(saved["candidate"].is_null());
}

#[test]
fn a_cut_through_a_protected_feature_refuses_and_is_not_ready() {
    let s = Scratch::new();
    let doc = named_sculpture(&s, "statue", false);
    // The conversation also protects the block's lower band; a 2 mm flatten cut would remove it.
    let foot = doc.select_box(&s, "foot", ([-8.0, -6.0, 0.0], [8.0, 6.0, 4.0]));
    doc.feature(&s, "foot", &foot, true, "base");
    let mut request = prepare_request(&doc, &s, "cut-1", 1.0);
    request["protect"] = json!(["face", "ear", "ornament", "foot"]);
    request["base"] = json!({"kind":"flatten","cut_depth_mm":2.0});
    let (code, result, _) = prepare(&s, &doc, &request, "cut.json", "run-cut", &[]);
    assert_ne!(code, 0, "{result}");
    let saved: Value = serde_json::from_slice(&fs::read(s.path("run-cut/result.json")).unwrap()).unwrap();
    assert_eq!(saved["ready"], false);
    assert_eq!(saved["failure"]["step"], "base", "{}", saved["failure"]);
    assert!(saved["candidate"].is_null());
    // The protected foot was not touched: it is still resolved and unchanged up to the mapping.
    let foot = saved["protected_preservation"].as_array().unwrap().iter().find(|p| p["feature"] == "foot").unwrap().clone();
    assert_eq!(foot["unchanged_up_to_mapping"], true, "{foot}");
}

#[test]
fn a_changed_declared_gap_is_blocking_and_automatic_thickening_avoids_it() {
    let s = Scratch::new();
    let declare_gap = |doc: &Doc| {
        // The slot's two facing walls, x = 6.3 and x = 7.0.
        let a = doc.select_box(&s, "wall-a", ([6.3, -4.0, 4.0], [6.3, 4.0, 12.0]));
        let b = doc.select_box(&s, "wall-b", ([7.0, -4.0, 4.0], [7.0, 4.0, 12.0]));
        let request = s.write(
            "gap.json",
            &json!({"schema":"3dp/model-feature-request/1","expected_parent":doc.head(&s),
                "declaration":{"name":"slot","selections":[a["id"],b["id"]],"protect":false,"kind":"gap"}}),
        );
        ok(run_in(&s, &["model", "feature", "--document", doc.arg(), "--request", request.to_str().unwrap()]));
        let fin = doc.select_box(&s, "fin-a", FIN);
        doc.feature(&s, "fin-a", &fin, false, "fin");
    };
    // Control: automatic thickening reports the fins beside the slot and leaves them.
    let doc = named_sculpture(&s, "slot-auto", true);
    declare_gap(&doc);
    let request = prepare_request(&doc, &s, "slot-auto", 1.0);
    let (code, result, _) = prepare(&s, &doc, &request, "slot-auto.json", "run-slot-auto", &[]);
    if qidi_unavailable(code, &result) {
        return;
    }
    assert_eq!(code, 0, "{result}");
    let candidates = step(&result, "thicken")["summary"]["candidates"].as_array().unwrap().clone();
    assert!(candidates.iter().any(|c| c["outcome"].as_str().unwrap().contains("declared gap slot")), "{candidates:?}");
    let slot = result["protected_preservation"].as_array().unwrap().iter().find(|p| p["feature"] == "slot").unwrap().clone();
    assert_eq!(slot["unchanged_up_to_mapping"], true, "{slot}");
    assert!(!result["residuals"].as_array().unwrap().iter().any(|r| r["kind"] == "declared_gap_changed"));

    // Planted: the agent explicitly thickens fin A; its slot wall moves 0.3 mm into the gap.
    let doc = named_sculpture(&s, "slot-explicit", true);
    declare_gap(&doc);
    let mut request = prepare_request(&doc, &s, "slot-explicit", 1.0);
    request["thicken"] = json!({"permit":["ear"],"targets":["fin-a"],"auto":false});
    let (code, result, _) = prepare(&s, &doc, &request, "slot-explicit.json", "run-slot-explicit", &[]);
    assert_eq!(code, 1, "{result}");
    assert_eq!(result["error"]["code"], "prepare_not_ready");
    let saved: Value = serde_json::from_slice(&fs::read(s.path("run-slot-explicit/result.json")).unwrap()).unwrap();
    assert_eq!(saved["status"], "completed");
    assert_eq!(saved["ready"], false);
    assert!(saved["residuals"].as_array().unwrap().iter().any(|r| r["kind"] == "declared_gap_changed" && r["feature"] == "slot" && r["blocking"] == true), "{}", saved["residuals"]);
}

/// A process variant beside the test, derived from the repository's figurine process.
fn process_variant(s: &Scratch, name: &str, key: &str, value: &str) -> String {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../profiles/qidi-q2/process-0.16-figurine.json");
    let mut p: Value = serde_json::from_slice(&fs::read(base).unwrap()).unwrap();
    p[key] = json!(value);
    s.write(name, &p).to_str().unwrap().to_string()
}

#[test]
fn a_floating_island_in_the_slice_is_a_blocking_residual() {
    let s = Scratch::new();
    // A post and an arm with a nub hanging from it to z 13 (nothing beneath the nub's foot).
    let xs = lines(&[0.0, 4.0, 12.0, 14.0, 16.0, 20.0], 0.0, 0.0, 1.0);
    let ys = lines(&[0.0, 10.0], 0.0, 0.0, 1.0);
    let zs = lines(&[0.0, 4.0, 13.0, 18.0, 20.0], 0.0, 0.0, 1.0);
    let boxes = [([0.0, 0.0, 0.0], [20.0, 10.0, 4.0]), ([0.0, 0.0, 4.0], [4.0, 10.0, 20.0]),
        ([4.0, 0.0, 18.0], [16.0, 10.0, 20.0]), ([12.0, 0.0, 13.0], [14.0, 10.0, 18.0])];
    let run = |name: &str, process: String| {
        let doc = import(&s, name, &lattice_stl(&xs, &ys, &zs, &boxes));
        let request = json!({"schema":"3dp/model-prepare-request/1","request_id":name,"expected_parent":doc.head(&s),
            "target_height_mm":20.0,"min_wall":{"mm":0.8},"base":{"kind":"none"},
            "slice":{"process":process,"filaments":"filament-pla-white.json"}});
        prepare(&s, &doc, &request, &format!("{name}.json"), &format!("run-{name}"), &[])
    };
    // Control: the figurine process supports the nub; nothing floats and the candidate is ready.
    let (code, result, _) = run("supported", "process-0.16-figurine.json".into());
    if qidi_unavailable(code, &result) {
        return;
    }
    assert_eq!(code, 0, "{result}");
    assert!(!result["residuals"].as_array().unwrap().iter().any(|r| r["kind"] == "floating_island"));
    // Planted: supports off. The nub's first layer is deposited on nothing: not ready.
    let off = process_variant(&s, "no-support.json", "enable_support", "0");
    let (code, result, _) = run("unsupported", off);
    assert_eq!(code, 1, "{result}");
    // The foundation audit stops the slice before feedback. Its evidence
    // must still be visible in prepare, and the failed slice cannot be used.
    assert_eq!(result["error"]["code"], "model_island_foundations");
    assert_eq!(result["failure"]["step"], "slice");
    assert_eq!(result["ready"], false);
    assert!(result["slice"].is_null());
    let details = &result["failure"]["details"];
    let report = fs::read(details["report"].as_str().unwrap()).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&report).unwrap()["findings"], details["findings"]);
    let islands: Vec<Value> = result["residuals"].as_array().unwrap().iter().filter(|r| r["kind"] == "floating_island").cloned().collect();
    assert!(!islands.is_empty(), "{}", result["residuals"]);
    assert!(islands.iter().all(|r| r["blocking"] == true));
    let z = islands[0]["z_mm"].as_f64().unwrap();
    assert!((12.9..=13.4).contains(&z), "island at z {z}, the nub's foot is at 13");
}

// ------------------------------------------------------------------ ordering fixes (no slicer)

#[test]
fn import_into_a_missing_parent_folder_exits_2_with_recovery() {
    let s = Scratch::new();
    let source = s.path("part.stl");
    fs::write(&source, sculpture(false)).unwrap();
    let document = s.path("absent/folder/doc");
    let (code, body, _) = run_in(&s, &["model", "import", "--source", source.to_str().unwrap(), "--document", document.to_str().unwrap(), "--stl-unit-mm", "1"]);
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["error"]["code"], "model_document_parent_missing");
    assert_eq!(body["recovery"][0]["argv"][0], "mkdir");
    assert!(!s.path("absent").exists());
}

fn positions(doc: &Doc, revision: &str) -> (Vec<[f64; 3]>, Value) {
    let record: Value = serde_json::from_slice(&fs::read(doc.path.join("revisions").join(revision).join("record.json")).unwrap()).unwrap();
    let reference = &record["meshes"][0]["positions"];
    let bytes = fs::read(doc.path.join(reference["path"].as_str().unwrap())).unwrap();
    let p = bytes.chunks_exact(24).map(|r| [0, 1, 2].map(|a| f64::from_le_bytes(r[a * 8..a * 8 + 8].try_into().unwrap()))).collect();
    (p, record["objects"][0]["transform"].clone())
}

#[test]
fn a_protected_object_places_scales_and_bakes_only_through_a_recorded_mapping() {
    let s = Scratch::new();
    let doc = named_sculpture(&s, "statue", false);
    let all = |doc: &Doc| {
        let request = s.write("all.json", &json!({"schema":"3dp/model-selection-request/1","model":doc.head(&s),"query":{"kind":"all"}}));
        ok(run_in(&s, &["model", "select", "--document", doc.arg(), "--request", request.to_str().unwrap()]))["selection"].clone()
    };
    let edit = |id: &str, edit: Value| {
        let request = s.write(&format!("{id}.json"), &json!({"schema":"3dp/model-edit-request/1","request_id":id,
            "expected_parent":doc.head(&s),"operations":[{"id":id,"selection":{"kind":"stored","selection":all(&doc)},"edit":edit}]}));
        run_in(&s, &["model", "edit", "--document", doc.arg(), "--request", request.to_str().unwrap()])
    };
    let (p0, t0) = positions(&doc, doc.head(&s)["revision"].as_str().unwrap());
    // The before-state trap: placement of a protected object now works; local bytes stay.
    let placed = ok(edit("place-1", json!({"kind":"place","parameters":{"plane_z_mm":5.0,"center_xy_mm":[1.0,2.0]}})));
    let (p1, t1) = positions(&doc, placed["model"]["revision"].as_str().unwrap());
    assert_eq!(p0, p1);
    assert_ne!(t0, t1);
    assert_eq!(t1[2][3], 5.0);
    assert!(placed.to_string().contains("\"mappings\""), "{placed}");
    // A non-uniform scale of a protected object is refused.
    let (code, body, _) = edit("squash-1", json!({"kind":"transform","parameters":{"kind":"scale","factors":[1.0,1.0,0.5],"pivot_mm":[0,0,0]}}));
    assert_eq!(code, 2, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("uniformly scaled"));
    // A baked similarity: every local position becomes s * (T p) + t exactly; transform identity.
    let baked = ok(edit("bake-1", json!({"kind":"similarity","parameters":{"uniform_scale":1.25,"pivot_mm":[0.0,0.0,0.0],"translate_mm":[0.0,0.0,-5.0]}})));
    let (p2, t2) = positions(&doc, baked["model"]["revision"].as_str().unwrap());
    assert_eq!(t2, json!([[1.0,0.0,0.0,0.0],[0.0,1.0,0.0,0.0],[0.0,0.0,1.0,0.0],[0.0,0.0,0.0,1.0]]));
    for (a, b) in p0.iter().zip(&p2) {
        let expect = [1.25 * (a[0] + 1.0), 1.25 * (a[1] + 2.0), 1.25 * (a[2] + 5.0) - 5.0];
        for k in 0..3 {
            assert!((b[k] - expect[k]).abs() < 1e-12, "{a:?} -> {b:?}");
        }
    }
    // The protected features are still declared, resolved and exportable after the mapping.
    let status = ok(run_in(&s, &["model", "feature", "--document", doc.arg()]));
    assert_eq!(status["total"], 3);
    let record: Value = serde_json::from_slice(&fs::read(doc.path.join("revisions").join(baked["model"]["revision"].as_str().unwrap()).join("record.json")).unwrap()).unwrap();
    let states = record["feature_states"].as_array().unwrap();
    assert!(states.iter().all(|st| st["protect"] == true && st["declared_mapping"]["store"] == "bake"), "{states:?}");
}

#[test]
fn a_feature_is_renamed_unprotected_and_reselected_with_lineage_not_undo() {
    let s = Scratch::new();
    let doc = named_sculpture(&s, "statue", false);
    let revise = |file: &str, change: Value| {
        let mut request = json!({"schema":"3dp/model-feature-revise-request/1","expected_parent":doc.head(&s),"revise":change});
        request["revise"]["reason"] = json!("conversation: the user named both ears");
        let path = s.write(file, &request);
        run_in(&s, &["model", "feature", "--document", doc.arg(), "--request", path.to_str().unwrap()])
    };
    let renamed = ok(revise("r1.json", json!({"feature":"ear","rename":"ears"})));
    assert_eq!(renamed["feature"]["name"], "ears");
    assert_eq!(renamed["feature"]["revisions"][0]["previous_name"], "ear");
    let id = renamed["feature"]["id"].clone();
    let head = doc.head(&s);
    let (code, pending, _) = revise("r2.json", json!({"feature":"ears","protect":false}));
    assert_eq!(code, 5, "{pending}");
    assert_eq!(pending["error"]["code"], "feature_protection_change_pending");
    assert_eq!(doc.head(&s), head);
    let digest = pending["protection_review"]["sha256"].as_str().unwrap();
    let confirm = |token: &str| run_in(&s, &["model", "feature", "--document", doc.arg(),
        "--request", s.path("r2.json").to_str().unwrap(), "--confirm-protection-change", token]);
    assert_eq!(confirm("wrong-revision").0, 5);
    let unprotected = ok(confirm(digest));
    assert_eq!(unprotected["feature"]["revisions"][1]["protection_change_sha256"], digest);
    assert_eq!(unprotected["feature"]["protect"], false);
    assert_eq!(unprotected["feature"]["id"], id);
    // Now an edit may change the unprotected ears (a smooth of the ear region).
    let all_request = s.write("all.json", &json!({"schema":"3dp/model-selection-request/1","model":doc.head(&s),"query":{"kind":"bounds","frame":"world","lo_mm":[-0.31,-1.51,10.4],"hi_mm":[0.31,1.51,13.6],"rule":"all_corners"}}));
    let selection = ok(run_in(&s, &["model", "select", "--document", doc.arg(), "--request", all_request.to_str().unwrap()]))["selection"].clone();
    let request = s.write("smooth.json", &json!({"schema":"3dp/model-edit-request/1","request_id":"smooth-ears","expected_parent":doc.head(&s),
        "operations":[{"id":"smooth","selection":{"kind":"stored","selection":selection},
            "edit":{"kind":"smooth","parameters":{"connectivity":"exact_position","iterations":1,"max_displacement_mm":0.2,"bed_z_mm":0,"bed_band_mm":0.5}}}]}));
    ok(run_in(&s, &["model", "edit", "--document", doc.arg(), "--request", request.to_str().unwrap()]));
    // Re-protecting changed geometry without fresh membership is refused...
    let (code, body, _) = revise("r3.json", json!({"feature":"ears","protect":true}));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "feature_revise_reselect_required");
    // ...with a fresh selection on the current geometry it is accepted, and the lineage keeps
    // every earlier name, protection and membership.
    let ears = doc.select_box(&s, "ears-now", ([-0.5, -1.7, 10.0], [0.5, 1.7, 14.2]));
    let reselected = ok(revise("r4.json", json!({"feature":"ears","protect":true,"selections":[ears["id"]]})));
    let revisions = reselected["feature"]["revisions"].as_array().unwrap();
    assert_eq!(revisions.len(), 3);
    assert_eq!(revisions[2]["changed"], json!(["protect", "selections"]));
    assert!(revisions[2]["previous_state"].is_object());
    assert_eq!(reselected["feature"]["id"], id);
    // A nothing-changes revision and an unknown name are refused.
    assert_eq!(revise("r5.json", json!({"feature":"ears","protect":true})).0, 2);
    assert_eq!(revise("r6.json", json!({"feature":"nose","rename":"x"})).0, 2);
}

#[test]
fn checked_3mf_export_names_features_as_triangle_sets_and_stl_does_not() {
    let s = Scratch::new();
    let doc = named_sculpture(&s, "statue", false);
    let export = |format: &str| {
        let mut request = json!({"schema":"3dp/model-export-request/1","model":doc.head(&s),"format":format,"attribute_loss":"allow_reported"});
        if format == "stl" {
            request["max_stl_position_error_mm"] = json!(0.001);
        }
        let path = s.write(&format!("export-{format}.json"), &request);
        ok(run_in(&s, &["model", "export", "--document", doc.arg(), "--request", path.to_str().unwrap()]))
    };
    let reply = export("3mf");
    let record = PathBuf::from(reply["record"]["path"].as_str().unwrap());
    let dir = record.parent().unwrap();
    let xml = read_3mf(&dir.join("model.3mf"));
    assert!(xml.contains("xmlns:t=\"http://schemas.microsoft.com/3dmanufacturing/trianglesets/2021/07\""));
    let map: Value = serde_json::from_slice(&fs::read(dir.join("feature-map.json")).unwrap()).unwrap();
    let sets = triangle_sets(&xml);
    assert_eq!(sets.len(), 3);
    for f in map["features"].as_array().unwrap() {
        assert_eq!(sets[f["name"].as_str().unwrap()], f["mapping"]["faces"].as_u64().unwrap());
    }
    // Every set's triangles are exactly the feature's design triangles: the ornament set
    // references only triangles inside the ornament box.
    let triangles = triangles_3mf(&xml);
    let mut ornament = Vec::new();
    let mut current = String::new();
    for tag in xml.split('<') {
        if let Some(rest) = tag.strip_prefix("t:triangleset ") {
            current = rest[rest.find("name=\"").unwrap() + 6..].split('"').next().unwrap().to_string();
        } else if current == "ornament" && tag.starts_with("t:ref") {
            let nums: Vec<usize> = tag.split('"').filter_map(|x| x.parse().ok()).collect();
            let (a, b) = if nums.len() == 2 { (nums[0], nums[1]) } else { (nums[0], nums[0]) };
            ornament.extend(a..=b);
        }
    }
    assert!(!ornament.is_empty());
    for i in ornament {
        for p in triangles[i] {
            assert!(p[0] >= -6.4 - 1e-9 && p[0] <= -6.0 + 1e-9 && p[1] >= 4.0 - 1e-9 && p[1] <= 4.4 + 1e-9 && p[2] >= 4.0 - 1e-9 && p[2] <= 5.0 + 1e-9, "{p:?}");
        }
    }
    let stl = export("stl");
    assert_eq!(stl["format"], "stl");
}
