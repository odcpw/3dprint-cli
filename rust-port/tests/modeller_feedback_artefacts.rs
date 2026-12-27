//! Crease and coincident-sheet artefacts must not pose as thin walls (FM20 run 1, cause 3),
//! while a real thin fin stays a finding with a measured deposited width.
//!
//! The planted part is one closed prism written here from a literal XY outline (z 0..8 mm):
//! a block of about 20 x 10 mm with
//! - `sheet`: two coincident sheets 2 um apart, a 0.002 x 6 mm spike at x 20..26, y 5..5.002;
//! - `crease`: a sharp 40-degree micro-ridge on the x = 0 side (flanks 0.06 mm wide), the
//!   geometry of the run-1 crease hits (sliver faces folding back at a ridge);
//! - `fin`: a real 0.3 mm fin at x 12..12.3, y 10..16.
//! It is imported, named and exported through the modeller CLI, sliced with the existing
//! offline QIDI route, then read by `model feedback` and by `model prepare`. Expectations are
//! the literal design values; nothing is read back from the implementation to form one.
//! Without QIDI Studio the tests fail unless FMODELLER_ALLOW_NO_QIDI=1 is set.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_threedp-rs");
const HEIGHT: f64 = 8.0;

type Tri = [[f64; 3]; 3];

fn ridge() -> (f64, f64) {
    // 40-degree apex: half-angle 20 degrees; flank width 0.06 mm.
    let half = 20f64.to_radians();
    (0.06 * half.cos(), 0.06 * half.sin())
}

fn outline() -> Vec<[f64; 2]> {
    let (r, h) = ridge();
    // The block's corners sit 0.3 mm out (x -0.3 / 20.3, y 10.4) so that no three outline
    // vertices are collinear: the ear-clipped caps then have no zero-area triangle.
    vec![
        [-0.3, 0.0], [20.3, 0.0], [20.0, 5.0], [26.0, 5.0], [26.0, 5.002], [20.0, 5.002], [20.3, 10.4],
        [12.3, 10.0], [12.3, 16.0], [12.0, 16.0], [12.0, 10.0], [-0.3, 10.4], [0.0, 5.0 + h], [-r, 5.0], [0.0, 5.0 - h],
    ]
}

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

/// Closed prism over a counter-clockwise outline, outward winding.
fn planted() -> Vec<Tri> {
    let p = outline();
    let at = |i: usize, z: f64| [p[i][0], p[i][1], z];
    let mut t = Vec::new();
    for [a, b, c] in ear_clip(&p) {
        t.push([at(a, 0.0), at(c, 0.0), at(b, 0.0)]);
        t.push([at(a, HEIGHT), at(b, HEIGHT), at(c, HEIGHT)]);
    }
    // Side quads split along the diagonal from the bottom of the lexicographically smaller
    // outline vertex, so the mirrored faces of the sheet and the fin never place a probe
    // centroid exactly on the opposite face's diagonal (an ambiguous ray hit).
    for i in 0..p.len() {
        let j = (i + 1) % p.len();
        if p[i] < p[j] {
            t.push([at(i, 0.0), at(j, 0.0), at(j, HEIGHT)]);
            t.push([at(i, 0.0), at(j, HEIGHT), at(i, HEIGHT)]);
        } else {
            t.push([at(i, 0.0), at(j, 0.0), at(i, HEIGHT)]);
            t.push([at(j, 0.0), at(j, HEIGHT), at(i, HEIGHT)]);
        }
    }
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
        .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-artefact-tests"));
    fs::create_dir_all(&base).unwrap();
    let path = base.join(format!("run-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&path).unwrap();
    fs::create_dir(path.join("worker-scratch")).unwrap();
    fs::canonicalize(path).unwrap()
}

fn run(dir: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::new(BIN)
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1790467200")
        .env("FMODELLER_WORKER_SCRATCH", dir.join("worker-scratch"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let value: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {text}\nstderr: {}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(value["schema"], "3dp/1");
    let code = out.status.code().unwrap_or(-1);
    if code != 0 {
        assert!(value["error"].is_object(), "{value}");
        assert!(value["recovery"].as_array().is_some_and(|r| !r.is_empty()), "{value}");
    }
    (code, value)
}

fn ok(dir: &Path, args: &[&str]) -> Value {
    let (code, v) = run(dir, args);
    assert_eq!(code, 0, "{args:?} -> {v}");
    v
}

fn write_json(dir: &Path, name: &str, v: &Value) -> String {
    let p = dir.join(name);
    fs::write(&p, serde_json::to_vec_pretty(v).unwrap()).unwrap();
    p.to_str().unwrap().to_owned()
}

struct Named {
    name: &'static str,
    kind: &'static str,
    protect: bool,
    lo: [f64; 3],
    hi: [f64; 3],
}

fn named() -> Vec<Named> {
    let (r, h) = ridge();
    let e = 1e-3;
    vec![
        Named { name: "sheet", kind: "appearance", protect: true, lo: [20.0 - e, 5.0 - e, -e], hi: [26.0 + e, 5.002 + e, HEIGHT + e] },
        Named { name: "crease", kind: "appearance", protect: true, lo: [-r - e, 5.0 - h - e, -e], hi: [e, 5.0 + h + e, HEIGHT + e] },
        Named { name: "fin", kind: "fragile", protect: true, lo: [12.0 - e, 10.0 - e, -e], hi: [12.3 + e, 16.0 + e, HEIGHT + e] },
    ]
}

fn head(dir: &Path, doc: &Path) -> Value {
    let d = ok(dir, &["model", "status", "--document", doc.to_str().unwrap()])["document"].clone();
    json!({"document_id": d["document_id"], "revision": d["revision"], "revision_sha256": d["revision_sha256"]})
}

/// Import, declare the three features (protected, with conversation constraints).
fn document(dir: &Path) -> PathBuf {
    let stl = dir.join("planted.stl");
    write_stl(&stl, &planted());
    let doc = dir.join("doc");
    ok(dir, &["model", "import", "--source", stl.to_str().unwrap(), "--stl-unit-mm", "1", "--document", doc.to_str().unwrap()]);
    for f in named() {
        let sel = write_json(dir, &format!("sel-{}.json", f.name), &json!({
            "schema":"3dp/model-selection-request/1", "model": head(dir, &doc),
            "query":{"kind":"bounds","frame":"world","lo_mm":f.lo,"hi_mm":f.hi,"rule":"all_corners"}}));
        let s = ok(dir, &["model", "select", "--document", doc.to_str().unwrap(), "--request", &sel]);
        assert!(s["report"]["faces"].as_u64().unwrap() > 0, "{} selects faces", f.name);
        let mut decl = json!({"name": f.name, "selections": [s["selection"]["id"]], "protect": f.protect, "kind": f.kind});
        if f.protect {
            decl["constraints"] = json!([{"id":format!("{}-preserve", f.name),"purpose":format!("Keep the {} unchanged", f.name),
                "class":"hard_geometry","stage":"design","criterion":{"kind":"qualitative","criterion":format!("Preserve the {}", f.name)},
                "evidence_method":"Exact selected face geometry comparison","qualification":null,
                "origin":{"kind":"declaration","conversation":format!("modeller-artefact-test:{}", f.name)}}]);
        }
        let feat = write_json(dir, &format!("feat-{}.json", f.name), &json!({
            "schema":"3dp/model-feature-request/1", "expected_parent": head(dir, &doc), "declaration": decl}));
        ok(dir, &["model", "feature", "--document", doc.to_str().unwrap(), "--request", &feat]);
    }
    doc
}

fn repo_profile(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../profiles/qidi-q2").join(name)
}

fn process_variant(dir: &Path, name: &str, key: &str, value: &str) -> String {
    let mut p: Value = serde_json::from_slice(&fs::read(repo_profile("process-0.16-figurine.json")).unwrap()).unwrap();
    p[key] = json!(value);
    write_json(dir, name, &p)
}

fn qidi_missing(code: i32, v: &Value) -> bool {
    let missing = code == 3 && std::env::var_os("FMODELLER_ALLOW_NO_QIDI").is_some();
    if missing {
        eprintln!("QIDI Studio unavailable; live artefact test not run: {}", v["error"]);
    }
    missing
}

fn slice(dir: &Path, project: &Path, mesh: &Path, label: &str, process: &str) -> Option<PathBuf> {
    let started = std::time::Instant::now();
    let (code, v) = run(dir, &["slice", "--project", project.to_str().unwrap(), "--model", mesh.to_str().unwrap(),
        "--label", label, "--route", "qidi", "--process", process, "--filaments", "filament-pla-white.json"]);
    if qidi_missing(code, &v) {
        return None;
    }
    assert_eq!(code, 0, "QIDI slice failed: {v}");
    eprintln!("QIDI slice {label}: {:.1} s", started.elapsed().as_secs_f64());
    Some(project.join("print").join(v["attempt"].as_str().unwrap()))
}

struct Fixture {
    dir: PathBuf,
    doc: PathBuf,
    classic: PathBuf,
    arachne: PathBuf,
}

fn fixture() -> Option<&'static Fixture> {
    static F: OnceLock<Option<Fixture>> = OnceLock::new();
    F.get_or_init(|| {
        let dir = root();
        let doc = document(&dir);
        let req = write_json(&dir, "export.json", &json!({"schema":"3dp/model-export-request/1","model":head(&dir, &doc),
            "format":"stl","attribute_loss":"allow_reported","max_stl_position_error_mm":0.0}));
        let e = ok(&dir, &["model", "export", "--document", doc.to_str().unwrap(), "--request", &req]);
        assert_eq!(e["source_checks"], "clear", "{e}");
        let mesh = doc.join("exports/e0001/model.stl");
        let project = dir.join("project");
        fs::create_dir(&project).unwrap();
        let classic = slice(&dir, &project, &mesh, "artefacts-classic", "process-0.16-figurine.json")?;
        let arachne_process = process_variant(&dir, "process-arachne.json", "wall_generator", "arachne");
        let arachne = slice(&dir, &project, &mesh, "artefacts-arachne", &arachne_process)?;
        Some(Fixture { dir, doc, classic, arachne })
    })
    .as_ref()
}

fn feedback(f: &Fixture, attempt: &Path, out: &str, extra: &[&str]) -> Value {
    let output = f.dir.join(out);
    let mut args = vec!["model", "feedback", "--document", f.doc.to_str().unwrap(), "--export", "e0001",
        "--slice", attempt.to_str().unwrap(), "--output", output.to_str().unwrap()];
    args.extend_from_slice(extra);
    let (code, reply) = run(&f.dir, &args);
    assert_eq!(code, 0, "{reply}");
    serde_json::from_slice(&fs::read(output.join("feedback.json")).unwrap()).unwrap()
}

fn share(v: &Value, name: &str) -> f64 {
    v["features"].as_array().unwrap().iter().find(|s| s["name"] == name).map_or(0.0, |s| s["share"].as_f64().unwrap())
}
fn thin_on<'a>(fb: &'a Value, name: &str) -> Vec<&'a Value> {
    fb["findings"].as_array().unwrap().iter().filter(|f| f["kind"] == "thin_wall" && share(f, name) > 0.0).collect()
}
fn artefacts_on<'a>(fb: &'a Value, name: &str) -> Vec<&'a Value> {
    fb["thin_artefacts"]["items"].as_array().unwrap().iter().filter(|a| share(a, name) >= 0.9).collect()
}
fn summary<'a>(fb: &'a Value, name: &str) -> &'a Value {
    fb["feature_summary"].as_array().unwrap().iter().find(|r| r["name"] == name).unwrap()
}
fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

/// The fin is the one positive: a real 0.3 mm wall, found and measured in both slices.
fn assert_fin(fb: &Value, expect_width: std::ops::RangeInclusive<f64>, expect_status: &str) {
    // One cluster per fin side (the sides' probes lie more than the 2 mm link apart).
    let fin = thin_on(fb, "fin");
    assert!(!fin.is_empty() && fin.len() <= 2, "{fin:?}");
    for f in fin {
        assert!(share(f, "fin") >= 0.9, "{f}");
        assert!((num(&f["measured"]["min_thickness_mm"]) - 0.3).abs() < 0.01, "{f}");
        let w = &f["measured"]["deposited_width_mm"];
        assert_eq!(w["status"], expect_status, "{f}");
        assert!(expect_width.contains(&num(&w["min"])), "deposited width {} not in {expect_width:?}: {f}", w["min"]);
        assert_eq!(f["evidence"]["detail"]["gcode"]["width_status"], expect_status);
    }
}

#[test]
fn sheets_and_creases_are_artefacts_and_the_fin_keeps_a_measured_classic_width() {
    let Some(f) = fixture() else { return };
    let fb = feedback(f, &f.classic, "fb-classic", &[]);
    assert_eq!(fb["coverage"]["complete"], true);
    // Planted negatives: no thin wall on the sheet or the crease.
    assert!(thin_on(&fb, "sheet").is_empty(), "{:?}", thin_on(&fb, "sheet"));
    assert!(thin_on(&fb, "crease").is_empty(), "{:?}", thin_on(&fb, "crease"));
    assert_eq!(summary(&fb, "sheet")["counts"]["thin_wall"], 0);
    assert_eq!(summary(&fb, "crease")["counts"]["thin_wall"], 0);
    // ...but both are reported, located and with their reason.
    let sheet = artefacts_on(&fb, "sheet");
    assert!(!sheet.is_empty(), "{}", fb["thin_artefacts"]);
    for a in &sheet {
        assert!(a["witnesses"]["coincident_sheet"].as_u64().unwrap() >= 1, "{a}");
        assert!((num(&a["min_thickness_mm"]) - 0.002).abs() < 0.0005, "{a}");
        let x = num(&a["model"]["point_mm"][0]);
        assert!((20.0..=26.0).contains(&x), "{a}");
        assert!(a["gcode_width_status"].get("thin_bead").is_none(), "{a}");
    }
    let crease = artefacts_on(&fb, "crease");
    assert!(!crease.is_empty(), "{}", fb["thin_artefacts"]);
    for a in &crease {
        assert!(a["witnesses"]["fold"].as_u64().unwrap() >= 1, "{a}");
        assert!(num(&a["min_thickness_mm"]) < 0.05, "{a}");
        // The crease sits on the bulky block: the beads there form a wide run.
        assert!(a["gcode_width_status"]["wide"].as_u64().unwrap() >= 1, "{a}");
        assert!(num(&a["model"]["point_mm"][0]).abs() < 0.1, "{a}");
    }
    assert!(summary(&fb, "sheet")["thin_artefact_groups"].as_u64().unwrap() >= 1);
    assert!(summary(&fb, "crease")["thin_artefact_groups"].as_u64().unwrap() >= 1);
    // Positive: QIDI's classic walls drop the 0.3 mm fin; the measured width says so (0 mm).
    assert_fin(&fb, 0.0..=0.0, "none");
}

#[test]
fn arachne_deposits_a_thin_bead_on_the_fin_and_its_width_is_measured_from_extrusion() {
    let Some(f) = fixture() else { return };
    let fb = feedback(f, &f.arachne, "fb-arachne", &[]);
    assert_eq!(fb["parameters"]["slice_config"]["wall_generator"], "arachne");
    assert_fin(&fb, 0.2..=0.55, "thin_bead");
    let fin = thin_on(&fb, "fin")[0];
    let at = &fin["measured"]["deposited_width_mm"]["at_min_thickness_sample"];
    assert!(at["beads_from_extrusion"].as_u64().unwrap() >= 1, "{fin}");
    assert!(fin["evidence"]["detail"]["confirmed_by"].as_array().unwrap().contains(&json!("gcode_thin_bead_width")), "{fin}");
    assert!(thin_on(&fb, "sheet").is_empty());
    assert!(thin_on(&fb, "crease").is_empty());
}

#[test]
fn with_the_artefact_class_disabled_the_crease_poses_as_a_present_wall_and_width_exposes_it() {
    let Some(f) = fixture() else { return };
    let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../profiles/thresholds-default.toml")).unwrap();
    assert!(text.contains("\nthin_artefact_max_mm = 0.05\n"));
    let policy = f.dir.join("policy-no-artefacts.toml");
    fs::write(&policy, text.replace("\nthin_artefact_max_mm = 0.05\n", "\nthin_artefact_max_mm = 0.0\n")).unwrap();
    let fb = feedback(f, &f.classic, "fb-no-artefacts", &["--policy", policy.to_str().unwrap()]);
    assert_eq!(fb["thin_artefacts"]["groups"], 0);
    // Without the class both planted negatives come back as thin walls (the run-1 symptom)...
    let sheet = thin_on(&fb, "sheet");
    assert!(!sheet.is_empty());
    assert!(sheet.iter().any(|w| num(&w["measured"]["min_thickness_mm"]) < 0.003), "{sheet:?}");
    let crease = thin_on(&fb, "crease");
    assert!(!crease.is_empty());
    // ...and on the crease, bead coverage reads "present" while the measured width shows a
    // wide deposited run, so "present" cannot vouch for a 0.0x mm wall.
    for c in &crease {
        assert!(num(&c["measured"]["min_thickness_mm"]) < 0.05, "{c}");
        assert_eq!(c["evidence"]["detail"]["gcode"]["status"], "present", "{c}");
        assert_eq!(c["measured"]["deposited_width_mm"]["status"], "wide", "{c}");
        assert!(num(&c["measured"]["deposited_width_mm"]["min"]) >= 0.84, "{c}");
    }
    assert_fin(&fb, 0.0..=0.0, "none");
}

fn prepare(dir: &Path, doc: &Path, out: &str, extra: &[&str]) -> (i32, Value) {
    let request = write_json(dir, &format!("{out}.json"), &json!({
        "schema":"3dp/model-prepare-request/1","request_id":out,"expected_parent":head(dir, doc),
        "intent":"keep the sheet, crease and fin as they are, no base, slice with the normal settings",
        "target_height_mm":HEIGHT,"protect":["sheet","crease","fin"],"fragile":["fin"],
        "min_wall":{"mm":0.87},"thicken":{"auto":false},"base":{"kind":"none"},
        "slice":{"process":"process-0.16-figurine.json","filaments":"filament-pla-white.json"},
        "accept":{"protected_thin":["fin"]}}));
    let output = dir.join(out);
    let mut args = vec!["model", "prepare", "--document", doc.to_str().unwrap(), "--request", &request,
        "--output", output.to_str().unwrap()];
    args.extend_from_slice(extra);
    let (code, v) = run(dir, &args);
    if qidi_missing(code, &v) {
        return (code, Value::Null);
    }
    (code, v)
}

fn residuals<'a>(result: &'a Value, kind: &str) -> Vec<&'a Value> {
    result["residuals"].as_array().unwrap().iter().filter(|r| r["kind"] == kind).collect()
}

#[test]
fn prepare_reclassifies_sheet_and_crease_residuals_and_keeps_the_fin() {
    // Its own document: the recipe publishes revisions, the feedback fixture only reads.
    let dir = root();
    let doc = document(&dir);
    let (code, result) = prepare(&dir, &doc, "prep-artefacts", &[]);
    if result.is_null() {
        return;
    }
    assert_eq!(result["status"], "completed", "{result}");
    // Positive: the protected 0.3 mm fin is a protected thin region (accepted by the user here).
    let thin = residuals(&result, "protected_thin_region");
    let names: Vec<&str> = thin.iter().map(|r| r["feature"].as_str().unwrap()).collect();
    assert_eq!(names, ["fin"], "{thin:?}");
    assert_eq!(thin[0]["accepted"], true);
    let p10 = num(&thin[0]["stats"]["p10_measured_mm"]);
    assert!((0.25..=0.35).contains(&p10), "{}", thin[0]);
    // Planted negatives: no protected_thin_region on sheet or crease; reclassified with reason.
    let art = residuals(&result, "protected_thin_artefacts");
    let of = |name: &str| art.iter().find(|r| r["feature"] == name).copied().unwrap_or_else(|| panic!("no artefact residual for {name}: {art:?}"));
    assert!(of("sheet")["witnesses"]["coincident_sheet"].as_u64().unwrap() >= 1, "{}", of("sheet"));
    assert!(of("crease")["witnesses"]["fold"].as_u64().unwrap() >= 1, "{}", of("crease"));
    for r in &art {
        assert_eq!(r["blocking"], false);
        assert!(num(&r["min_mm"]) < 0.05, "{r}");
    }
    assert!(art.iter().all(|r| r["feature"] != "fin"), "{art:?}");
    // With only artefacts and the accepted fin left, the candidate is ready.
    assert_eq!(result["ready"], true, "{}", result["not_ready_reasons"]);
    assert_eq!(code, 0);

    // Control: the same run with the artefact class disabled (an edited profile copy) puts
    // the sheet and crease back as blocking protected thin regions.
    let profile = include_str!("../src/modeller/prepare-profile.toml");
    assert!(profile.contains("\nartefact_max_mm = 0.05\n"));
    let edited = dir.join("prepare-profile-no-artefacts.toml");
    fs::write(&edited, profile.replace("\nartefact_max_mm = 0.05\n", "\nartefact_max_mm = 0.0\n")).unwrap();
    let control_dir = root();
    let control_doc = document(&control_dir);
    let (code, control) = prepare(&control_dir, &control_doc, "prep-control", &["--profile", edited.to_str().unwrap()]);
    assert_eq!(code, 1, "{control}");
    assert_eq!(control["ready"], false);
    let blocking: Vec<&str> = residuals(&control, "protected_thin_region")
        .iter()
        .filter(|r| r["blocking"] == true)
        .map(|r| r["feature"].as_str().unwrap())
        .collect();
    assert!(blocking.contains(&"sheet"), "{blocking:?}");
    assert!(blocking.contains(&"crease"), "{blocking:?}");
    assert!(residuals(&control, "protected_thin_artefacts").is_empty());
}
