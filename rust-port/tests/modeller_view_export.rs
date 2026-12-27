//! `3dp model view-export` and the pinned live-view loader, driven through the real CLI and the
//! real Blender named by this machine's profile (no mock engine: the Blender tests fail when the
//! profile does not resolve it).
//!
//! The input is literal geometry written here as an ASCII STL: three disjoint closed boxes, a
//! body, an ear and a loose block that no feature names. Expectations (which faces carry which
//! colour, the bounds, the counts) come from those literal coordinates; the GLB is decoded by an
//! independent reader in this file, not by the exporter's code.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_threedp-rs");

const BODY: ([f64; 3], [f64; 3]) = ([0.0, 0.0, 0.0], [20.0, 10.0, 10.0]);
const EAR: ([f64; 3], [f64; 3]) = ([30.0, 0.0, 0.0], [32.0, 4.0, 12.0]);
const LOOSE: ([f64; 3], [f64; 3]) = ([-15.0, 2.0, 0.0], [-10.0, 7.0, 3.0]);

struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-view-tests"));
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(fs::canonicalize(root).unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn write(&self, name: &str, value: &Value) -> String {
        let p = self.path(name);
        fs::write(&p, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        p.to_str().unwrap().to_owned()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn run_env(args: &[&str], env: &[(&str, &str)]) -> (i32, Value) {
    let mut c = Command::new(BIN);
    c.args(args).env("SOURCE_DATE_EPOCH", "1790467200");
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {} {stderr}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(v["schema"], "3dp/1", "{v}");
    assert!(v.get("errors").is_none(), "{v}");
    let code = out.status.code().unwrap();
    if code != 0 {
        assert!(v["error"].is_object(), "{v}");
        assert!(v["recovery"].as_array().is_some_and(|r| !r.is_empty()), "{v}");
    }
    (code, v)
}
fn run(args: &[&str]) -> (i32, Value) {
    run_env(args, &[])
}
fn ok(args: &[&str]) -> Value {
    let (code, v) = run(args);
    assert_eq!(code, 0, "{args:?} -> {v}");
    v
}

fn box_facets(lo: [f64; 3], hi: [f64; 3]) -> String {
    let c = |i: usize| [if i & 1 == 0 { lo[0] } else { hi[0] }, if i & 2 == 0 { lo[1] } else { hi[1] }, if i & 4 == 0 { lo[2] } else { hi[2] }];
    // Outward quads as corner indices (bit0 x, bit1 y, bit2 z).
    let quads = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
    let mut s = String::new();
    for q in quads {
        for t in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
            s.push_str("facet normal 0 0 0\nouter loop\n");
            for i in t {
                let p = c(i);
                s.push_str(&format!("vertex {} {} {}\n", p[0], p[1], p[2]));
            }
            s.push_str("endloop\nendfacet\n");
        }
    }
    s
}

struct Doc {
    s: Scratch,
    doc: PathBuf,
}
impl Doc {
    fn doc(&self) -> &str {
        self.doc.to_str().unwrap()
    }
    fn binding(&self) -> Value {
        let d = ok(&["model", "status", "--document", self.doc()])["document"].clone();
        json!({"document_id":d["document_id"],"revision":d["revision"],"revision_sha256":d["revision_sha256"]})
    }
    fn select(&self, binding: &Value, name: &str, lo: [f64; 3], hi: [f64; 3]) -> Value {
        let req = self.s.write(&format!("sel-{name}.json"), &json!({"schema":"3dp/model-selection-request/1","model":binding,
            "query":{"kind":"bounds","frame":"world","lo_mm":lo,"hi_mm":hi,"rule":"all_corners"}}));
        ok(&["model", "select", "--document", self.doc(), "--request", &req])["selection"]["id"].clone()
    }
    fn feature(&self, binding: Value, name: &str, lo: [f64; 3], hi: [f64; 3], protect: bool) -> Value {
        let sel = self.select(&binding, name, lo, hi);
        let req = self.s.write(&format!("feat-{name}.json"), &json!({"schema":"3dp/model-feature-request/1","expected_parent":binding,
            "declaration":{"name":name,"selections":[sel],"protect":protect,"description":name}}));
        ok(&["model", "feature", "--document", self.doc(), "--request", &req])["model"].clone()
    }
    fn rename(&self, binding: Value, feature: &str, to: &str) -> Value {
        let req = self.s.write(&format!("rename-{feature}.json"), &json!({"schema":"3dp/model-feature-revise-request/1",
            "expected_parent":binding,"revise":{"feature":feature,"rename":to,"reason":"test: a second revision"}}));
        ok(&["model", "feature", "--document", self.doc(), "--request", &req])["model"].clone()
    }
    fn view(&self, revision: &str, file: &str, extra: &[&str]) -> (i32, Value) {
        let out = self.s.path(file);
        let mut args = vec!["model", "view-export", "--document", self.doc(), "--revision", revision, "--output", out.to_str().unwrap()];
        args.extend_from_slice(extra);
        run(&args)
    }
}

/// Body, ear (protected) and an ear-tip feature overlapping the ear's top two faces; the loose
/// block stays unnamed.
fn fixture(tag: &str) -> (Doc, Value) {
    let s = Scratch::new(tag);
    let stl = s.path("three-boxes.stl");
    let text = format!("solid t\n{}{}{}endsolid t\n", box_facets(BODY.0, BODY.1), box_facets(EAR.0, EAR.1), box_facets(LOOSE.0, LOOSE.1));
    fs::write(&stl, text).unwrap();
    let doc = s.path("doc");
    ok(&["model", "import", "--source", stl.to_str().unwrap(), "--stl-unit-mm", "1", "--document", doc.to_str().unwrap()]);
    let d = Doc { s, doc };
    let b = d.binding();
    let b = d.feature(b, "body", [-0.1, -0.1, -0.1], [20.1, 10.1, 10.1], false);
    let b = d.feature(b, "ear", [29.9, -0.1, -0.1], [32.1, 4.1, 12.1], true);
    let b = d.feature(b, "ear-tip", [29.9, -0.1, 11.9], [32.1, 4.1, 12.1], false);
    (d, b)
}

// ------------------------------------------------------------------ independent GLB reader

struct Glb {
    json: Value,
    bin: Vec<u8>,
}
fn read_glb(path: &Path) -> Glb {
    let b = fs::read(path).unwrap();
    assert_eq!(&b[0..4], b"glTF");
    assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), 2);
    assert_eq!(u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize, b.len());
    let jl = u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize;
    assert_eq!(&b[16..20], b"JSON");
    let json: Value = serde_json::from_slice(&b[20..20 + jl]).unwrap();
    let o = 20 + jl;
    let bl = u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
    assert_eq!(&b[o + 4..o + 8], b"BIN\0");
    Glb { json, bin: b[o + 8..o + 8 + bl].to_vec() }
}
impl Glb {
    fn view(&self, accessor: u64) -> (&[u8], u64) {
        let a = &self.json["accessors"][accessor as usize];
        let v = &self.json["bufferViews"][a["bufferView"].as_u64().unwrap() as usize];
        let off = v["byteOffset"].as_u64().unwrap_or(0) as usize;
        let len = v["byteLength"].as_u64().unwrap() as usize;
        (&self.bin[off..off + len], a["count"].as_u64().unwrap())
    }
    /// World millimetres: glTF (x, y, z) metres -> (x, -z, y) * 1000.
    fn positions_mm(&self, accessor: u64) -> Vec<[f64; 3]> {
        let (bytes, count) = self.view(accessor);
        let f = |i: usize| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap()) as f64;
        (0..count as usize).map(|v| [f(3 * v) * 1000.0, -f(3 * v + 2) * 1000.0, f(3 * v + 1) * 1000.0]).collect()
    }
    fn indices(&self, accessor: u64) -> Vec<u32> {
        let (bytes, count) = self.view(accessor);
        (0..count as usize).map(|i| u32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap())).collect()
    }
    /// Per material group: the triangles' world corner positions.
    fn groups(&self) -> BTreeMap<String, Vec<[[f64; 3]; 3]>> {
        let mut out: BTreeMap<String, Vec<[[f64; 3]; 3]>> = BTreeMap::new();
        for mesh in self.json["meshes"].as_array().unwrap() {
            for p in mesh["primitives"].as_array().unwrap() {
                let pos = self.positions_mm(p["attributes"]["POSITION"].as_u64().unwrap());
                let idx = self.indices(p["indices"].as_u64().unwrap());
                let m = &self.json["materials"][p["material"].as_u64().unwrap() as usize];
                let key = m["extras"]["fm_view_group"].as_str().unwrap().to_owned();
                let e = out.entry(key).or_default();
                for t in idx.chunks(3) {
                    e.push([pos[t[0] as usize], pos[t[1] as usize], pos[t[2] as usize]]);
                }
            }
        }
        out
    }
}

fn inside(t: &[[f64; 3]; 3], b: ([f64; 3], [f64; 3])) -> bool {
    t.iter().all(|p| (0..3).all(|a| p[a] >= b.0[a] - 1e-4 && p[a] <= b.1[a] + 1e-4))
}

fn tree_digest(dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.insert(p.strip_prefix(root).unwrap().display().to_string(), sha256(&fs::read(&p).unwrap()));
            }
        }
    }
    walk(dir, dir, &mut out);
    out
}

// ------------------------------------------------------------------ export

#[test]
fn view_export_binds_the_head_and_colours_each_named_feature() {
    let (d, binding) = fixture("bind");
    let before = tree_digest(&d.doc);
    let (code, v) = d.view(binding["revision"].as_str().unwrap(), "v1.glb", &[]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["model"], binding, "the record binds the exact revision");
    assert_eq!(v["viewing_only"], true);
    assert_eq!(v["manufacturing_artifact"], false);
    assert_eq!(v["checked"], false);
    let glb_path = d.s.path("v1.glb");
    let side_path = d.s.path("v1.view.json");
    let glb_bytes = fs::read(&glb_path).unwrap();
    let side: Value = serde_json::from_slice(&fs::read(&side_path).unwrap()).unwrap();
    assert_eq!(side["schema"], "3dp/model-view-export/1");
    assert_eq!(side["model"], binding);
    assert_eq!(side["glb"]["sha256"], sha256(&glb_bytes));
    assert_eq!(side["glb"]["bytes"], glb_bytes.len());
    assert_eq!(side["loader"]["sha256"], sha256(&fs::read(repo_root().join("kernel/blender/live_view_load.py")).unwrap()));
    assert_eq!(v["sidecar"]["sha256"], sha256(&fs::read(&side_path).unwrap()));

    let glb = read_glb(&glb_path);
    assert_eq!(glb.json["asset"]["extras"]["viewing_only"], true);
    assert_eq!(glb.json["asset"]["extras"]["manufacturing_artifact"], false);
    assert_eq!(glb.json["asset"]["extras"]["revision_sha256"], binding["revision_sha256"]);
    let groups = glb.groups();
    let ids: BTreeMap<String, String> = side["features"].as_array().unwrap().iter()
        .map(|f| (f["name"].as_str().unwrap().to_owned(), f["feature_id"].as_str().unwrap().to_owned())).collect();
    // Literal design: 12 triangles per box. The ear-tip's two faces were already the ear's.
    let body = &groups[&ids["body"]];
    let ear = &groups[&ids["ear"]];
    let loose = &groups["unassigned"];
    assert_eq!((body.len(), ear.len(), loose.len()), (12, 12, 12));
    assert!(!groups.contains_key(&ids["ear-tip"]), "first-declared feature keeps an overlapping face");
    assert!(body.iter().all(|t| inside(t, BODY)), "every body-coloured face lies in the body box");
    assert!(ear.iter().all(|t| inside(t, EAR)), "every ear-coloured face lies in the ear box");
    assert!(loose.iter().all(|t| inside(t, LOOSE)), "unnamed faces are the loose block");
    let tip = side["features"].as_array().unwrap().iter().find(|f| f["name"] == "ear-tip").unwrap();
    assert_eq!((tip["faces_in_feature"].as_u64(), tip["faces_shown_in_earlier_feature"].as_u64()), (Some(2), Some(2)));
    // Sidecar groups agree with the bytes and carry distinct colours.
    for g in side["groups"].as_array().unwrap() {
        let key = g["group"].as_str().unwrap();
        assert_eq!(g["faces"].as_u64().unwrap() as usize, groups.get(key).map_or(0, Vec::len), "{g}");
        let m = glb.json["materials"].as_array().unwrap().iter().find(|m| m["extras"]["fm_view_group"] == key).unwrap();
        assert_eq!(m["pbrMetallicRoughness"]["baseColorFactor"], g["rgba_linear"]);
    }
    let colours: std::collections::HashSet<String> = side["groups"].as_array().unwrap().iter().map(|g| g["hex_srgb"].to_string()).collect();
    assert_eq!(colours.len(), side["groups"].as_array().unwrap().len());
    // Bounds from the literal boxes; the GLB frame maps back to world Z-up millimetres.
    // (float32 metres in the GLB: within 1e-4 mm of the literal design.)
    let near = |v: &Value, want: [f64; 3]| v.as_array().unwrap().iter().zip(want).all(|(a, b)| (a.as_f64().unwrap() - b).abs() < 1e-4);
    assert!(near(&side["bounds_mm"]["min"], [-15.0, 0.0, 0.0]), "{}", side["bounds_mm"]);
    assert!(near(&side["bounds_mm"]["max"], [32.0, 10.0, 12.0]), "{}", side["bounds_mm"]);
    assert_eq!(side["faces"]["written"], 36);
    assert_eq!(side["vertices"]["written"], 24, "STL soup corners welded to 8 per box");
    // The document, including exports/, is untouched; no checked export was made.
    assert_eq!(tree_digest(&d.doc), before);
    assert!(!d.doc.join("exports").exists() || fs::read_dir(d.doc.join("exports")).unwrap().next().is_none());
}

#[test]
fn a_stale_revision_is_refused_and_writes_nothing() {
    let (d, binding) = fixture("stale");
    let old = binding["revision"].as_str().unwrap().to_owned();
    let head = d.rename(binding, "body", "torso");
    assert_ne!(head["revision"], json!(old));
    let (code, v) = d.view(&old, "stale.glb", &[]);
    assert_eq!(code, 5, "{v}");
    assert_eq!(v["error"]["code"], "model_revision_stale", "{v}");
    assert!(!d.s.path("stale.glb").exists() && !d.s.path("stale.view.json").exists());
    let (code, v) = d.view("r0999", "unknown.glb", &[]);
    assert_eq!(code, 5, "{v}");
    // The head itself works and shows the new name.
    let (code, v) = d.view(head["revision"].as_str().unwrap(), "head.glb", &[]);
    assert_eq!(code, 0, "{v}");
    assert!(v["groups"].as_array().unwrap().iter().any(|g| g["name"] == "torso"), "{v}");
}

#[test]
fn outputs_are_never_overwritten_without_force_and_never_enter_the_document() {
    let (d, binding) = fixture("out");
    let rev = binding["revision"].as_str().unwrap();
    assert_eq!(d.view(rev, "v.glb", &[]).0, 0);
    let first = fs::read(d.s.path("v.glb")).unwrap();
    let (code, v) = d.view(rev, "v.glb", &[]);
    assert_eq!(code, 5, "{v}");
    assert_eq!(v["error"]["code"], "view_export_output_exists");
    // Only the sidecar left over also blocks.
    fs::remove_file(d.s.path("v.glb")).unwrap();
    assert_eq!(d.view(rev, "v.glb", &[]).0, 5);
    assert!(!d.s.path("v.glb").exists());
    let (code, v) = d.view(rev, "v.glb", &["--force"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(fs::read(d.s.path("v.glb")).unwrap(), first, "same revision, same bytes");
    let inside_doc = d.doc.join("view.glb");
    let (code, v) = run(&["model", "view-export", "--document", d.doc(), "--revision", rev, "--output", inside_doc.to_str().unwrap()]);
    assert_eq!(code, 2, "{v}");
    assert!(!inside_doc.exists());
    let (code, v) = d.view(rev, "v.stl", &[]);
    assert_eq!(code, 2, "{v}");
}

#[test]
fn a_changed_loader_is_refused_with_exit_5() {
    let (d, binding) = fixture("pin");
    let root = d.s.path("root");
    fs::create_dir_all(root.join("plugin/skills")).unwrap();
    fs::create_dir_all(root.join("profiles")).unwrap();
    fs::create_dir_all(root.join("kernel/blender")).unwrap();
    fs::copy(repo_root().join("profiles/thresholds-default.toml"), root.join("profiles/thresholds-default.toml")).unwrap();
    let mut loader = fs::read(repo_root().join("kernel/blender/live_view_load.py")).unwrap();
    // Unchanged copy: accepted.
    fs::write(root.join("kernel/blender/live_view_load.py"), &loader).unwrap();
    let out = d.s.path("pinned.glb");
    let args = ["model", "view-export", "--document", d.doc(), "--revision", binding["revision"].as_str().unwrap(), "--output", out.to_str().unwrap()];
    assert_eq!(run_env(&args, &[("THREEDP_ROOT", root.to_str().unwrap())]).0, 0);
    fs::remove_file(&out).unwrap();
    fs::remove_file(d.s.path("pinned.view.json")).unwrap();
    loader.extend_from_slice(b"# changed\n");
    fs::write(root.join("kernel/blender/live_view_load.py"), &loader).unwrap();
    let (code, v) = run_env(&args, &[("THREEDP_ROOT", root.to_str().unwrap())]);
    assert_eq!(code, 5, "{v}");
    assert_eq!(v["error"]["code"], "view_export_loader_changed");
    assert!(!out.exists());
}

#[test]
fn capabilities_mark_view_export_viewing_only() {
    let v = ok(&["capabilities"]);
    let m = &v["native_model"];
    assert!(m["commands"].as_array().unwrap().contains(&json!("model view-export")));
    let ve = &m["view_export"];
    assert_eq!(ve["viewing_only"], true);
    assert_eq!(ve["manufacturing_artifact"], false);
    assert_eq!(ve["checked"], false);
    assert_eq!(ve["authoritative"], false);
    assert_eq!(ve["pick_source"], false);
    // The checked export contract is still the only one with checks and its own schema.
    assert_eq!(m["export_requests"]["schema"], "3dp/model-export-request/1");
    let (code, h) = run(&["model", "view-export", "--help"]);
    assert_eq!(code, 0, "{h}");
}

// ------------------------------------------------------------------ real headless Blender

/// The feature id whose imported material carries the ear's (renamed) name.
fn g_ear(load: &Value) -> String {
    load["groups"].as_object().unwrap().iter()
        .find(|(_, g)| g["materials"].to_string().contains("ear-left"))
        .map(|(k, _)| k.clone())
        .unwrap_or_default()
}

fn blender() -> PathBuf {
    let ctx = threedp_rs::machine::MachineContext::from_process(&repo_root());
    ctx.resolve("engines", "blender", None, true)
        .unwrap_or_else(|f| panic!("Blender is required by this test: {}", f.message))
        .expect("blender resolved")
}

fn blender_run(scratch: &Path, extra: &[&str]) -> (i32, String) {
    let tmp = scratch.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    let out = Command::new(blender())
        .current_dir(scratch)
        .env("TMPDIR", &tmp)
        .args(["--factory-startup", "-b", "--python-exit-code", "1"])
        .args(extra)
        .output()
        .unwrap();
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn the_loader_replaces_the_previous_revision_and_refuses_mismatches_in_real_blender() {
    let (d, binding) = fixture("blender");
    assert_eq!(d.view(binding["revision"].as_str().unwrap(), "v1.glb", &[]).0, 0);
    let head = d.rename(binding.clone(), "ear", "ear-left");
    assert_eq!(d.view(head["revision"].as_str().unwrap(), "v2.glb", &[]).0, 0);
    // A tampered sidecar: v2's bytes, but the ear group's colour edited. The loader must refuse it.
    let mut bad: Value = serde_json::from_slice(&fs::read(d.s.path("v2.view.json")).unwrap()).unwrap();
    for g in bad["groups"].as_array_mut().unwrap() {
        if g["name"] == "ear-left" {
            g["rgba_linear"] = json!([0.0, 0.0, 1.0, 1.0]);
        }
    }
    fs::write(d.s.path("bad.view.json"), serde_json::to_vec(&bad).unwrap()).unwrap();
    // A GLB whose bytes differ from its sidecar.
    let mut glb = fs::read(d.s.path("v2.glb")).unwrap();
    let n = glb.len();
    glb[n - 1] ^= 0x01;
    fs::write(d.s.path("flip.glb"), &glb).unwrap();
    let mut flip: Value = serde_json::from_slice(&fs::read(d.s.path("v2.view.json")).unwrap()).unwrap();
    flip["glb"]["file"] = json!("flip.glb");
    fs::write(d.s.path("flip.view.json"), serde_json::to_vec(&flip).unwrap()).unwrap();

    let inputs = tree_digest(&d.s.0);
    let scratch = d.s.path("blender");
    fs::create_dir_all(&scratch).unwrap();
    let report = scratch.join("report.json");
    let loader = repo_root().join("kernel/blender/live_view_load.py");
    let side = |n: &str| d.s.path(n).to_str().unwrap().to_owned();
    let (code, log) = blender_run(&scratch, &["--python", loader.to_str().unwrap(), "--",
        "--sidecar", &side("v1.view.json"), "--sidecar", &side("bad.view.json"), "--sidecar", &side("flip.view.json"),
        "--sidecar", &side("v2.view.json"), "--report", report.to_str().unwrap()]);
    assert_eq!(code, 1, "two refusals make the run exit 1: {log}");
    let r: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    let loads = r["loads"].as_array().unwrap();
    let v1 = format!("fm-view {} {}", &binding["document_id"].as_str().unwrap()[..8], binding["revision"].as_str().unwrap());
    let v2 = format!("fm-view {} {}", &binding["document_id"].as_str().unwrap()[..8], head["revision"].as_str().unwrap());
    assert_eq!(loads[0]["ok"], true, "{}", loads[0]);
    assert_eq!(loads[0]["collection"], json!(v1));
    assert_eq!(loads[0]["document_view_collections"], json!([v1]));
    // Imported per-feature materials match the sidecar (the loader's check), and independently
    // the literal face counts.
    let side1: Value = serde_json::from_slice(&fs::read(d.s.path("v1.view.json")).unwrap()).unwrap();
    for g in side1["groups"].as_array().unwrap().iter().filter(|g| g["faces"].as_u64().unwrap() > 0) {
        let got = &loads[0]["groups"][g["group"].as_str().unwrap()];
        assert_eq!(got["faces"], g["faces"], "{got}");
        for (a, b) in got["rgba_linear"].as_array().unwrap().iter().zip(g["rgba_linear"].as_array().unwrap()) {
            assert!((a.as_f64().unwrap() - b.as_f64().unwrap()).abs() < 1e-4, "{got} {g}");
        }
    }
    assert_eq!(loads[0]["faces"], 36);
    let b = &loads[0]["bounds_mm"];
    for (got, want) in b[0].as_array().unwrap().iter().chain(b[1].as_array().unwrap()).zip([-15.0, 0.0, 0.0, 32.0, 10.0, 12.0]) {
        assert!((got.as_f64().unwrap() - want).abs() < 1e-3, "{b}");
    }
    // Colour mismatch: refused, the v1 view stays.
    assert_eq!(loads[1]["ok"], false, "{}", loads[1]);
    assert!(loads[1]["refused"].as_str().unwrap().contains("colour"), "{}", loads[1]);
    assert_eq!(loads[1]["view_collections"], json!([v1]));
    // Byte mismatch: refused before import, the v1 view stays.
    assert_eq!(loads[2]["ok"], false);
    assert!(loads[2]["refused"].as_str().unwrap().contains("sha256"), "{}", loads[2]);
    assert_eq!(loads[2]["view_collections"], json!([v1]));
    // The good second revision replaces the first instead of duplicating it.
    assert_eq!(loads[3]["ok"], true, "{}", loads[3]);
    assert_eq!(loads[3]["replaced"], json!([v1]));
    assert_eq!(loads[3]["document_view_collections"], json!([v2]));
    assert!(loads[3]["groups"].as_object().unwrap().values().any(|g| g["materials"] == json!([format!("{} ear-left", g_ear(&loads[3]))])), "{}", loads[3]);
    // Materials keep their sidecar names after the old revision's are purged (no ".001").
    for g in loads[3]["groups"].as_object().unwrap().values() {
        assert!(!g["materials"].to_string().contains(".00"), "{}", loads[3]);
    }
    // The replaced revision's objects, meshes and materials are gone, not merely hidden.
    assert_eq!(loads[3]["data_counts"], loads[0]["data_counts"], "{} {}", loads[0], loads[3]);
    assert_eq!(r["saved"], false);
    assert_eq!(r["blend_file"], "");
    // Nothing outside the scratch directory changed: every input byte is identical and the only
    // new files are under blender/.
    let after = tree_digest(&d.s.0);
    for (k, v) in &inputs {
        assert_eq!(after.get(k), Some(v), "{k} changed");
    }
    for k in after.keys().filter(|k| !inputs.contains_key(*k)) {
        assert!(k.starts_with("blender/"), "unexpected new file {k}");
    }
    assert!(!after.keys().any(|k| k.ends_with(".blend") || k.ends_with(".blend1")));
}

#[test]
fn the_pinned_python_snippet_runs_in_real_blender() {
    // Execute the exported snippet in a Blender Python namespace with stdout captured.
    let (d, binding) = fixture("snippet");
    let (code, v) = d.view(binding["revision"].as_str().unwrap(), "m.glb", &[]);
    assert_eq!(code, 0, "{v}");
    let snippet = v["blender_python"].as_str().unwrap();
    let scratch = d.s.path("blender");
    fs::create_dir_all(&scratch).unwrap();
    let code_file = scratch.join("code.json");
    fs::write(&code_file, serde_json::to_vec(&json!(snippet)).unwrap()).unwrap();
    let out = scratch.join("captured.txt");
    let driver = format!(
        "import bpy, io, json\nfrom contextlib import redirect_stdout\ncode = json.load(open({c:?}))\nbuf = io.StringIO()\nwith redirect_stdout(buf):\n    exec(code, {{'bpy': bpy}})\nopen({o:?}, 'w').write(buf.getvalue())\n",
        c = code_file.to_str().unwrap(),
        o = out.to_str().unwrap()
    );
    let (code, log) = blender_run(&scratch, &["--python-expr", &driver]);
    assert_eq!(code, 0, "{log}");
    // The add-on returns everything printed (the glTF importer logs too); the result is the
    // one marked line.
    let captured = fs::read_to_string(&out).unwrap();
    let line = captured.lines().find_map(|l| l.strip_prefix("FM_LIVE_VIEW_RESULT ")).unwrap_or_else(|| panic!("{captured}"));
    let loaded: Value = serde_json::from_str(line).unwrap();
    assert_eq!(loaded["model"], binding);
    assert_eq!(loaded["faces"], 36);
    assert_eq!(loaded["viewing_only"], true);
    // Planted negative: the same code refuses a loader whose bytes differ from the pin.
    let loader = repo_root().join("kernel/blender/live_view_load.py");
    let changed = scratch.join("live_view_load.py");
    let mut bytes = fs::read(&loader).unwrap();
    bytes.extend_from_slice(b"# changed\n");
    fs::write(&changed, bytes).unwrap();
    let snippet_changed = snippet.replace(loader.to_str().unwrap(), changed.to_str().unwrap());
    assert_ne!(snippet_changed, snippet);
    fs::write(&code_file, serde_json::to_vec(&json!(snippet_changed)).unwrap()).unwrap();
    fs::remove_file(&out).ok();
    let (code, log) = blender_run(&scratch, &["--python-expr", &driver]);
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("differs from its pin"), "{log}");
}
