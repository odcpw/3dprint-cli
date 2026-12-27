//! `model repair`: located local repair through the real CLI and the real Blender named by this
//! machine's profile. There is no mock engine: a test that needs Blender fails when the profile
//! does not resolve it.
//!
//! Analytic inputs, written as unwelded float32 STL soups like Meshy STLs:
//! - a radius-10 mm icosphere with three subdivisions (1280 faces);
//! - the same sphere with one vertex slid along the surface past its neighbour, which folds its
//!   fan over the neighbour's fan: located self-intersections on a curved surface;
//! - an open-topped 20 mm box (a cup) whose rim is a real opening.
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-repair-tests"));
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("rp-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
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

fn run(args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1790467200")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!("{error}: stdout={} stderr={stderr}", String::from_utf8_lossy(&output.stdout))
    });
    assert_eq!(body["schema"], "3dp/1", "{body} {stderr}");
    assert!(body.get("errors").is_none(), "{body}");
    let code = output.status.code().expect("CLI exits normally");
    if code != 0 {
        assert!(body["error"].is_object(), "{body} {stderr}");
        assert!(body["recovery"].as_array().is_some_and(|r| !r.is_empty()), "{body}");
    }
    (code, body)
}
fn ok(result: (i32, Value)) -> Value {
    let (code, body) = result;
    assert_eq!(code, 0, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    body
}

// ------------------------------------------------------------------ geometry

type P = [f64; 3];

fn icosphere(subdivisions: usize, radius: f64) -> (Vec<P>, Vec<[usize; 3]>) {
    let t = (1.0 + 5f64.sqrt()) / 2.0;
    let norm = |p: P| {
        let l = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        [p[0] / l, p[1] / l, p[2] / l]
    };
    let mut v: Vec<P> = [
        [-1.0, t, 0.0], [1.0, t, 0.0], [-1.0, -t, 0.0], [1.0, -t, 0.0],
        [0.0, -1.0, t], [0.0, 1.0, t], [0.0, -1.0, -t], [0.0, 1.0, -t],
        [t, 0.0, -1.0], [t, 0.0, 1.0], [-t, 0.0, -1.0], [-t, 0.0, 1.0],
    ]
    .into_iter()
    .map(norm)
    .collect();
    let mut f: Vec<[usize; 3]> = vec![
        [0, 11, 5], [0, 5, 1], [0, 1, 7], [0, 7, 10], [0, 10, 11], [1, 5, 9], [5, 11, 4],
        [11, 10, 2], [10, 7, 6], [7, 1, 8], [3, 9, 4], [3, 4, 2], [3, 2, 6], [3, 6, 8],
        [3, 8, 9], [4, 9, 5], [2, 4, 11], [6, 2, 10], [8, 6, 7], [9, 8, 1],
    ];
    for _ in 0..subdivisions {
        let mut cache = HashMap::new();
        let mut next = Vec::new();
        for [a, b, c] in f {
            let mut mid = |x: usize, y: usize| {
                *cache.entry((x.min(y), x.max(y))).or_insert_with(|| {
                    v.push(norm([(v[x][0] + v[y][0]) / 2.0, (v[x][1] + v[y][1]) / 2.0, (v[x][2] + v[y][2]) / 2.0]));
                    v.len() - 1
                })
            };
            let (ab, bc, ca) = (mid(a, b), mid(b, c), mid(c, a));
            next.extend([[a, ab, ca], [b, bc, ab], [c, ca, bc], [ab, bc, ca]]);
        }
        f = next;
    }
    (v.into_iter().map(|p| p.map(|c| c * radius)).collect(), f)
}

/// Slide the highest vertex along the sphere past its highest neighbour: its fan then folds over
/// that neighbour's fan. Returns (moved vertex, neighbour).
fn fold(v: &mut [P], f: &[[usize; 3]], radius: f64) -> (usize, usize) {
    let top = (0..v.len()).max_by(|&a, &b| v[a][2].total_cmp(&v[b][2])).unwrap();
    let ring: BTreeSet<usize> = f.iter().filter(|t| t.contains(&top)).flatten().copied().filter(|&i| i != top).collect();
    let u = *ring.iter().max_by(|&&a, &&b| v[a][2].total_cmp(&v[b][2])).unwrap();
    let p = [0, 1, 2].map(|k| v[u][k] + 0.7 * (v[u][k] - v[top][k]));
    let l = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
    v[top] = p.map(|c| c / l * radius);
    (top, u)
}

fn stl(path: &Path, v: &[P], f: &[[usize; 3]]) {
    let mut bytes = vec![0u8; 80];
    bytes.extend_from_slice(&(f.len() as u32).to_le_bytes());
    for tri in f {
        bytes.extend_from_slice(&[0u8; 12]);
        for &i in tri {
            for axis in 0..3 {
                bytes.extend_from_slice(&(v[i][axis] as f32).to_le_bytes());
            }
        }
        bytes.extend_from_slice(&[0, 0]);
    }
    fs::write(path, bytes).unwrap();
}

/// An open-topped box (cup) of side 20 mm, n x n cells per wall, outward winding.
fn cup(n: usize) -> (Vec<P>, Vec<[usize; 3]>) {
    let s = 20.0 / n as f64;
    let mut v: Vec<P> = Vec::new();
    let mut f = Vec::new();
    let mut at: HashMap<[i64; 3], usize> = HashMap::new();
    let mut id = |p: [i64; 3], v: &mut Vec<P>| {
        *at.entry(p).or_insert_with(|| {
            v.push(p.map(|c| c as f64 * s));
            v.len() - 1
        })
    };
    let n = n as i64;
    // (origin, du, dv) with du x dv pointing outward.
    let walls: [([i64; 3], [i64; 3], [i64; 3]); 5] = [
        ([0, 0, 0], [0, 1, 0], [1, 0, 0]),     // bottom z=0, normal -z
        ([0, 0, 0], [1, 0, 0], [0, 0, 1]),     // y=0, normal -y
        ([n, n, 0], [-1, 0, 0], [0, 0, 1]),    // y=n, normal +y
        ([0, n, 0], [0, -1, 0], [0, 0, 1]),    // x=0, normal -x
        ([n, 0, 0], [0, 1, 0], [0, 0, 1]),     // x=n, normal +x
    ];
    for (o, du, dv) in walls {
        for a in 0..n {
            for b in 0..n {
                let p = |i: i64, j: i64| [0, 1, 2].map(|k| o[k] + du[k] * i + dv[k] * j);
                let q = [p(a, b), p(a + 1, b), p(a + 1, b + 1), p(a, b + 1)].map(|c| id(c, &mut v));
                f.push([q[0], q[1], q[2]]);
                f.push([q[0], q[2], q[3]]);
            }
        }
    }
    (v, f)
}

// ------------------------------------------------------------------ CLI helpers

fn binding(value: &Value) -> Value {
    json!({"document_id":value["document_id"],"revision":value["revision"],"revision_sha256":value["revision_sha256"]})
}
fn head(document: &Path) -> Value {
    binding(&ok(run(&["model", "status", "--document", document.to_str().unwrap()]))["document"])
}
fn import(s: &Scratch, name: &str, v: &[P], f: &[[usize; 3]]) -> PathBuf {
    let source = s.path(&format!("{name}.stl"));
    stl(&source, v, f);
    let document = s.path(name);
    ok(run(&["model", "import", "--source", source.to_str().unwrap(), "--stl-unit-mm", "1", "--document", document.to_str().unwrap()]));
    document
}
fn select_faces(s: &Scratch, document: &Path, faces: &[usize], tag: &str) -> Value {
    let model = head(document);
    let refs: Vec<Value> = faces.iter().map(|&face| json!({"object":0,"mesh":0,"face":face})).collect();
    let request = s.write(&format!("sel-{tag}.json"), &json!({"schema":"3dp/model-selection-request/1","model":model,"query":{"kind":"faces","faces":refs}}));
    ok(run(&["model", "select", "--document", document.to_str().unwrap(), "--request", request.to_str().unwrap()]))["selection"].clone()
}
fn declare(s: &Scratch, document: &Path, name: &str, faces: &[usize], protect: bool, kind: &str) {
    let selection = select_faces(s, document, faces, name);
    let request = s.write(&format!("feature-{name}.json"), &json!({"schema":"3dp/model-feature-request/1","expected_parent":head(document),
        "declaration":{"name":name,"selections":[selection["id"]],"protect":protect,"kind":kind}}));
    ok(run(&["model", "feature", "--document", document.to_str().unwrap(), "--request", request.to_str().unwrap()]));
}
fn repair(s: &Scratch, document: &Path, id: &str, extra: Value) -> (i32, Value) {
    let mut body = json!({"schema":"3dp/model-repair-request/1","request_id":id,"expected_parent":head(document)});
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    let request = s.write(&format!("repair-{id}.json"), &body);
    run(&["model", "repair", "--document", document.to_str().unwrap(), "--request", request.to_str().unwrap()])
}
fn repair_with_parent(s: &Scratch, document: &Path, id: &str, parent: &Value, extra: Value) -> (i32, Value) {
    let mut body = json!({"schema":"3dp/model-repair-request/1","request_id":id,"expected_parent":parent});
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    let request = s.write(&format!("repair-{id}-again.json"), &body);
    run(&["model", "repair", "--document", document.to_str().unwrap(), "--request", request.to_str().unwrap()])
}
fn record(document: &Path, revision: &str) -> Value {
    serde_json::from_slice(&fs::read(document.join("revisions").join(revision).join("record.json")).unwrap()).unwrap()
}
/// Each face as its three exact corner positions (bit patterns), in stored order.
fn face_corners(document: &Path, revision: &str) -> Vec<[[u64; 3]; 3]> {
    let record = record(document, revision);
    let read = |kind: &str| fs::read(document.join(record["meshes"][0][kind]["path"].as_str().unwrap())).unwrap();
    let positions: Vec<[u64; 3]> = read("positions")
        .chunks_exact(24)
        .map(|c| [0, 1, 2].map(|a| f64::from_le_bytes(c[a * 8..a * 8 + 8].try_into().unwrap()).to_bits()))
        .collect();
    read("triangles")
        .chunks_exact(12)
        .map(|c| [0, 1, 2].map(|k| positions[u32::from_le_bytes(c[k * 4..k * 4 + 4].try_into().unwrap()) as usize]))
        .collect()
}
fn revisions(document: &Path) -> usize {
    fs::read_dir(document.join("revisions")).unwrap().count()
}
fn mesh_sha(document: &Path, revision: &str) -> String {
    let r = record(document, revision);
    format!("{}{}", r["meshes"][0]["positions"]["sha256"], r["meshes"][0]["triangles"]["sha256"])
}
/// Faces within `rings` shared-vertex rings of `seeds` (rings = 0 is the seeds).
fn rings_of(f: &[[usize; 3]], seeds: &HashSet<usize>, rings: usize) -> HashMap<usize, usize> {
    let mut faces_at: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, t) in f.iter().enumerate() {
        for &v in t {
            faces_at.entry(v).or_default().push(i);
        }
    }
    let mut dist: HashMap<usize, usize> = seeds.iter().map(|&s| (s, 0)).collect();
    let mut queue: VecDeque<usize> = seeds.iter().copied().collect();
    while let Some(x) = queue.pop_front() {
        let d = dist[&x];
        if d == rings {
            continue;
        }
        for &v in &f[x] {
            for &g in &faces_at[&v] {
                if let std::collections::hash_map::Entry::Vacant(e) = dist.entry(g) {
                    e.insert(d + 1);
                    queue.push_back(g);
                }
            }
        }
    }
    dist
}

struct Folded {
    s: Scratch,
    document: PathBuf,
    f: Vec<[usize; 3]>,
    fan: HashSet<usize>,
}
fn folded() -> Folded {
    let s = Scratch::new();
    let (mut v, f) = icosphere(3, 10.0);
    let (top, u) = fold(&mut v, &f, 10.0);
    let fan: HashSet<usize> = (0..f.len()).filter(|&i| f[i].contains(&top) || f[i].contains(&u)).collect();
    let document = import(&s, "folded", &v, &f);
    Folded { s, document, f, fan }
}

/// The located defect faces, read from a read-only plan.
fn seeds(fx: &Folded) -> HashSet<usize> {
    let plan = ok(repair(&fx.s, &fx.document, &format!("plan-{}", uuid::Uuid::new_v4().simple()), json!({"plan_only":true})));
    assert_eq!(plan["status"], "planned", "{plan}");
    plan["located"].as_array().unwrap().iter()
        .flat_map(|l| l["faces"].as_array().unwrap().iter().map(|f| f.as_u64().unwrap() as usize))
        .collect()
}

// ------------------------------------------------------------------ tests

#[test]
fn check_findings_are_located_with_faces_point_and_box() {
    let fx = folded();
    let (code, body) = run(&["model", "check", "--document", fx.document.to_str().unwrap()]);
    assert_eq!(code, 1, "{body}");
    let section = body["checks"]["checks"].as_array().unwrap().iter().find(|s| s["check"] == "intersections").unwrap().clone();
    assert!(section["findings"].as_u64().unwrap() > 0, "{section}");
    for example in section["examples"].as_array().unwrap() {
        assert_eq!(example["faces"].as_array().unwrap().len(), 2, "{example}");
        let p = example["location_mm"].as_array().expect("every intersection finding has a point");
        let bbox = example["bbox_mm"].as_array().expect("and a box");
        for k in 0..3 {
            let (lo, hi, x) = (bbox[0][k].as_f64().unwrap(), bbox[1][k].as_f64().unwrap(), p[k].as_f64().unwrap());
            assert!(lo <= x + 1e-9 && x <= hi + 1e-9, "{example}");
        }
        // On the sphere, near the fold at the top: radius ~10, z high.
        let r = p.iter().map(|c| c.as_f64().unwrap().powi(2)).sum::<f64>().sqrt();
        assert!((r - 10.0).abs() < 0.2 && p[2].as_f64().unwrap() > 8.0, "{example}");
    }
    // The located pairs involve the folded fan.
    assert!(section["examples"].as_array().unwrap().iter().any(|e| e["faces"].as_array().unwrap().iter()
        .any(|f| fx.fan.contains(&(f["face"].as_u64().unwrap() as usize)))), "{section}");
}

#[test]
fn folded_sphere_is_patched_locally_rechecked_replayed_and_undone() {
    let fx = folded();
    let doc = fx.document.to_str().unwrap();
    // A protected cap far from the fold.
    let parent_faces = face_corners(&fx.document, "r0001");
    let low: Vec<usize> = (0..parent_faces.len())
        .filter(|&i| parent_faces[i].iter().all(|p| f64::from_bits(p[2]) < -6.0))
        .collect();
    assert!(!low.is_empty());
    declare(&fx.s, &fx.document, "south-cap", &low, true, "fragile");
    let parent = head(&fx.document);
    let before = face_corners(&fx.document, parent["revision"].as_str().unwrap());

    let body = ok(repair(&fx.s, &fx.document, "fold-1", json!({"max_deviation_mm":0.5})));
    assert_eq!(body["status"], "repaired", "{body}");
    assert_eq!(body["method"], "blender_adapter_patch");
    assert_eq!(body["backend"]["native"], false);
    let max_edge = body["effective"]["max_edge_length_mm"].as_f64().unwrap();
    let max_dev = body["effective"]["max_deviation_mm"].as_f64().unwrap();
    let windows = body["windows"].as_array().unwrap();
    assert!(!windows.is_empty());
    for w in windows {
        let p = &w["patch"];
        assert!(p["faces_removed"].as_u64().unwrap() > 0 && p["faces_added"].as_u64().unwrap() > 0, "{w}");
        assert!(p["new_edges"]["max_mm"].as_f64().unwrap() <= max_edge, "{w}");
        assert!(p["deviation_patch_to_removed_mm"].as_f64().unwrap() <= max_dev, "{w}");
        assert!(p["deviation_removed_to_patch_mm"].as_f64().unwrap() <= max_dev, "{w}");
        assert!(!w["findings"].as_array().unwrap().is_empty(), "{w}");
    }
    // The whole result is independently clear.
    let resulting = body["resulting"]["revision"].as_str().unwrap().to_owned();
    let check = ok(run(&["model", "check", "--document", doc]));
    assert_eq!(check["checks"]["all_clear"], true, "{check}");
    // Local: everything but the removed faces is byte-identical, protected faces included.
    let after = face_corners(&fx.document, &resulting);
    let removed = body["changed"]["faces_removed"].as_u64().unwrap() as usize;
    let after_set: HashSet<[[u64; 3]; 3]> = after.iter().copied().collect();
    let kept = before.iter().filter(|t| after_set.contains(*t)).count();
    assert_eq!(kept, before.len() - removed, "only the window faces changed");
    assert!(removed < before.len() / 10, "the repair is local: {removed} of {}", before.len());
    for &i in &low {
        assert!(after_set.contains(&before[i]), "protected face {i} is byte-identical");
    }
    // Replay returns the record; a changed request under the same id conflicts.
    let replay = ok(repair_with_parent(&fx.s, &fx.document, "fold-1", &parent, json!({"max_deviation_mm":0.5})));
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["resulting"], body["resulting"]);
    let conflict_request = fx.s.write("conflict.json", &json!({"schema":"3dp/model-repair-request/1",
        "request_id":"fold-1","expected_parent":parent,"max_deviation_mm":0.5,"halo_rings":3}));
    let (code, conflict) = run(&["model", "repair", "--document", doc, "--request", conflict_request.to_str().unwrap()]);
    assert_eq!(code, 5, "{conflict}");
    // Undo restores the parent geometry in a new revision.
    let undo = fx.s.write("undo.json", &json!({"schema":"3dp/model-undo-request/1","request_id":"undo-fold-1","expected_parent":head(&fx.document)}));
    let undone = ok(run(&["model", "undo", "--document", doc, "--request", undo.to_str().unwrap()]));
    let restored = undone["model"]["revision"].as_str().unwrap();
    assert_eq!(mesh_sha(&fx.document, restored), mesh_sha(&fx.document, parent["revision"].as_str().unwrap()));
}

#[test]
fn a_scaled_import_is_patched_in_world_millimetres() {
    // Height normalization leaves a uniform-scale object transform (as on a GLB import); the
    // adapter must measure and gate the patch in world millimetres and map it back exactly.
    let s = Scratch::new();
    let (mut v, f) = icosphere(3, 10.0);
    fold(&mut v, &f, 10.0);
    let source = s.path("scaled.stl");
    stl(&source, &v, &f);
    let document = s.path("scaled");
    ok(run(&["model", "import", "--source", source.to_str().unwrap(), "--stl-unit-mm", "1", "--height-mm", "40",
        "--document", document.to_str().unwrap()]));
    let transform = record(&document, "r0001")["objects"][0]["transform"].clone();
    let scale = transform[0][0].as_f64().unwrap();
    assert!((scale - 2.0).abs() < 0.05 && transform[0][0] == transform[1][1], "a 40 mm high, roughly 20 mm sphere: uniform scale near 2: {transform}");
    let body = ok(repair(&s, &document, "scaled-1", json!({"max_deviation_mm":1.0,"max_edge_length_mm":2.0})));
    assert_eq!(body["status"], "repaired", "{body}");
    let w = &body["windows"][0];
    // World size: the window spans more than the 1.4 mm local fold would in mesh units.
    let span = w["bbox_mm"][1][0].as_f64().unwrap() - w["bbox_mm"][0][0].as_f64().unwrap();
    assert!(span > 10.0, "window bbox is in world millimetres: {w}");
    assert!(w["patch"]["new_edges"]["max_mm"].as_f64().unwrap() <= 2.0, "{w}");
    assert!(w["patch"]["new_edges"]["max_mm"].as_f64().unwrap() > 1.0, "edges are measured in mm, not mesh units: {w}");
    assert_eq!(ok(run(&["model", "check", "--document", document.to_str().unwrap()]))["checks"]["all_clear"], true);
}

#[test]
fn repair_on_a_clean_mesh_is_an_explicit_no_op() {
    let s = Scratch::new();
    let (v, f) = icosphere(3, 10.0);
    let document = import(&s, "clean", &v, &f);
    let selections = || fs::read_dir(document.join("selections")).map(|d| d.count()).unwrap_or(0);
    let (revs, sels) = (revisions(&document), selections());
    let body = ok(repair(&s, &document, "clean-1", json!({})));
    assert_eq!(body["status"], "no_op", "{body}");
    assert_eq!(body["windows"], json!([]));
    assert_eq!(body["before"]["all_clear"], true);
    assert_eq!((revisions(&document), selections()), (revs, sels), "nothing was written");
    assert!(!document.join("repairs").exists());
    assert!(!document.join("adapter-attempts").exists(), "Blender never ran");
}

#[test]
fn an_incomplete_check_never_counts_as_clear() {
    let s = Scratch::new();
    let (v, f) = icosphere(3, 10.0);
    let document = import(&s, "clean-limited", &v, &f);
    let (code, body) = repair(&s, &document, "limited-1", json!({"check_limits":{"max_candidate_tests":10}}));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "repair_check_incomplete", "{body}");
    assert_eq!(revisions(&document), 1);
    // The same clean model with the profile's limits is a no-op: the limit made the difference.
    assert_eq!(ok(repair(&s, &document, "limited-2", json!({})))["status"], "no_op");
}

#[test]
fn a_window_reaching_a_protected_feature_refuses_unless_allowed_near() {
    let fx = folded();
    let doc = fx.document.to_str().unwrap();
    // A small protected feature on the outer ring of the default two-ring halo.
    let dist = rings_of(&fx.f, &seeds(&fx), 2);
    let stamen: Vec<usize> = {
        let mut ring: Vec<usize> = dist.iter().filter(|(_, d)| **d == 2).map(|(f, _)| *f).collect();
        ring.sort_unstable();
        ring.truncate(1);
        ring
    };
    declare(&fx.s, &fx.document, "stamen", &stamen, true, "fragile");
    let parent = head(&fx.document);
    let (code, body) = repair(&fx.s, &fx.document, "stamen-1", json!({"max_deviation_mm":0.5}));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "repair_window_protected", "{body}");
    assert_eq!(head(&fx.document), parent, "nothing published");
    // Allowed near: the stamen is pinned and stays byte-identical; the repair proceeds.
    let before = face_corners(&fx.document, parent["revision"].as_str().unwrap());
    let body = ok(repair(&fx.s, &fx.document, "stamen-2", json!({"max_deviation_mm":0.5,"allow_near":["stamen"]})));
    assert_eq!(body["status"], "repaired", "{body}");
    assert_eq!(body["allowed_near"], json!(["stamen"]));
    let after: HashSet<[[u64; 3]; 3]> = face_corners(&fx.document, body["resulting"]["revision"].as_str().unwrap()).into_iter().collect();
    for &i in &stamen {
        assert!(after.contains(&before[i]), "stamen face {i} unchanged");
    }
    assert_eq!(ok(run(&["model", "check", "--document", doc]))["checks"]["all_clear"], true);
}

#[test]
fn a_window_that_would_enclose_an_allowed_feature_is_not_a_disk_and_refuses() {
    let fx = folded();
    let dist = rings_of(&fx.f, &seeds(&fx), 1);
    let mut island: Vec<usize> = dist.iter().filter(|(_, d)| **d == 1).map(|(f, _)| *f).collect();
    island.sort_unstable();
    island.truncate(1);
    declare(&fx.s, &fx.document, "island", &island, true, "fragile");
    let parent = head(&fx.document);
    let (code, body) = repair(&fx.s, &fx.document, "island-1", json!({"allow_near":["island"],"max_deviation_mm":0.5}));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "repair_window_not_disk", "{body}");
    assert_eq!(head(&fx.document), parent);
}

#[test]
fn a_patch_coarser_than_the_declared_max_edge_refuses() {
    let fx = folded();
    let parent = head(&fx.document);
    let (code, body) = repair(&fx.s, &fx.document, "coarse-1", json!({"max_edge_length_mm":0.5,"max_deviation_mm":0.5}));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_patch_too_coarse", "{body}");
    assert_eq!(head(&fx.document), parent);
    let attempts: Vec<_> = fs::read_dir(fx.document.join("adapter-attempts")).unwrap().collect();
    assert_eq!(attempts.len(), 1, "Blender really ran once");
    let outcome: Value = serde_json::from_slice(&fs::read(attempts[0].as_ref().unwrap().path().join("outcome.json")).unwrap()).unwrap();
    assert_eq!(outcome["outcome"]["status"], "refused");
}

#[test]
fn a_patch_beyond_the_declared_deviation_refuses() {
    let fx = folded();
    let parent = head(&fx.document);
    let (code, body) = repair(&fx.s, &fx.document, "dev-1", json!({"max_deviation_mm":0.0001}));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_patch_deviation", "{body}");
    assert_eq!(head(&fx.document), parent);
}

#[test]
fn a_declared_opening_is_never_filled() {
    let s = Scratch::new();
    let (v, f) = cup(8);
    let document = import(&s, "cup", &v, &f);
    let rim: Vec<usize> = (0..f.len()).filter(|&i| f[i].iter().any(|&k| v[k][2] >= 20.0 - 1e-9)).collect();
    // Undeclared, the rim's open edges are located defects and a window would be patched there.
    let planned = ok(repair(&s, &document, "cup-plan", json!({"plan_only":true})));
    assert_eq!(planned["status"], "planned", "{planned}");
    let windowed: usize = planned["windows"].as_array().unwrap().iter().map(|w| w["faces"].as_u64().unwrap() as usize).sum();
    assert!(windowed >= rim.len(), "{planned}");
    assert!(planned["located"].as_array().unwrap().iter().any(|l| l["class"] == "boundary_edges"));
    // With a large deviation allowance the patch really caps the cup: the capability exists.
    let capped_doc = import(&s, "cup-capped", &v, &f);
    let capped = ok(repair(&s, &capped_doc, "cup-cap", json!({"max_deviation_mm":30.0,"max_edge_length_mm":3.0})));
    assert_eq!(capped["status"], "repaired", "{capped}");
    // Declared as an opening, the same rim is never part of a window: the repair refuses.
    declare(&s, &document, "mouth", &rim, false, "opening");
    let parent = head(&document);
    let (code, body) = repair(&s, &document, "cup-1", json!({"max_deviation_mm":30.0,"max_edge_length_mm":3.0}));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "repair_defect_on_opening", "{body}");
    assert_eq!(head(&document), parent);
    let check = run(&["model", "check", "--document", document.to_str().unwrap()]).1;
    let boundary = check["checks"]["checks"].as_array().unwrap().iter().find(|x| x["check"] == "boundary_edges").unwrap()["findings"].clone();
    assert_eq!(boundary, json!(32), "the mouth is still open: 4 x 8 rim edges");
}

#[test]
fn a_tolerated_partial_patch_publishes_only_pre_existing_findings() {
    // Two separate folds. Patch only the top one through the adapter directly, tolerating the
    // bottom fold's parent findings: it publishes. Tolerating all but one of them refuses, so
    // a finding not on the list can never pass.
    let s = Scratch::new();
    let (mut v, f) = icosphere(3, 10.0);
    let (top, u) = fold(&mut v, &f, 10.0);
    for p in v.iter_mut() {
        p[2] = -p[2];
    }
    let (bottom, _) = fold(&mut v, &f, 10.0);
    for p in v.iter_mut() {
        p[2] = -p[2];
    }
    assert_ne!(top, bottom);
    let document = import(&s, "two-folds", &v, &f);
    let doc = document.to_str().unwrap();
    let check = run(&["model", "check", "--document", doc]).1;
    let section = check["checks"]["checks"].as_array().unwrap().iter().find(|x| x["check"] == "intersections").unwrap().clone();
    let all: Vec<Value> = section["examples"].as_array().unwrap().iter().chain(section["inconclusive_examples"].as_array().unwrap()).cloned().collect();
    let low: Vec<Value> = all.iter().filter(|e| e["location_mm"][2].as_f64().unwrap() < 0.0).cloned().collect();
    assert!(!low.is_empty() && low.len() < all.len(), "{section}");
    let tolerate = |items: &[Value]| -> Vec<Value> {
        items.iter().map(|e| {
            let mut faces: Vec<Value> = e["faces"].as_array().unwrap().clone();
            faces.sort_by_key(|x| x["face"].as_u64().unwrap());
            json!({"check":"intersections","kind":e["kind"],"faces":faces})
        }).collect()
    };
    let near_top: HashSet<usize> = (0..f.len()).filter(|&i| f[i].contains(&top) || f[i].contains(&u)).collect();
    let window: Vec<usize> = rings_of(&f, &near_top, 1).keys().copied().collect();
    let selection = select_faces(&s, &document, &window, "top-fold");
    let edit = |id: &str, tolerated: Vec<Value>| {
        let request = s.write(&format!("{id}.json"), &json!({"schema":"3dp/model-edit-request/1","request_id":id,"expected_parent":head(&document),
            "operations":[{"id":"op","selection":{"kind":"stored","selection":selection},
                "edit":{"kind":"blender","parameters":{"script":"adapter_repair_patch","mode":"window","args":{"max_edge_mm":2.0},"halo_rings":1,
                    "patch":{"max_edge_length_mm":2.0,"max_deviation_mm":1.0,"close_open_edges":true}}}}],
            "limits":{"max_bytes":4294967296u64,"max_work_steps":4000000000u64,"max_elapsed_ms":300000},
            "require":{"checks":["degenerate_faces","duplicate_faces","boundary_edges","nonmanifold_edges","nonmanifold_vertices","winding_coherence","shell_orientation","intersections"],
                "options":{"scope":"world","limits":{"max_examples":1000},"intersections":{"scope":"all_objects","max_examples":1000}},"tolerate":tolerated}}));
        run(&["model", "edit", "--document", doc, "--request", request.to_str().unwrap()])
    };
    let parent = head(&document);
    let mut short = tolerate(&low);
    short.pop();
    let (code, body) = edit("tolerate-short", short);
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "edit_postcondition_failed", "{body}");
    assert_eq!(head(&document), parent);
    let published = ok(edit("tolerate-all", tolerate(&low)));
    let tolerated = &published["edit"]["effects"]["tolerated"];
    assert_eq!(tolerated[0]["check"], "intersections", "{published}");
    assert_eq!(tolerated[0]["all_pre_existing"], true);
    // Independently: what remains is exactly the bottom fold.
    let after = run(&["model", "check", "--document", doc]).1;
    let section = after["checks"]["checks"].as_array().unwrap().iter().find(|x| x["check"] == "intersections").unwrap().clone();
    let remaining = section["findings"].as_u64().unwrap() + section["inconclusive"].as_u64().unwrap();
    assert_eq!(remaining as usize, low.len(), "{section}");
    assert!(section["examples"].as_array().unwrap().iter().chain(section["inconclusive_examples"].as_array().unwrap())
        .all(|e| e["location_mm"][2].as_f64().unwrap() < 0.0), "{section}");
}

#[test]
fn a_disconnected_seam_refuses_in_the_engine() {
    // Bypass the planner: hand the script a ring of faces around one unselected face. The ring's
    // seam is two separate loops; capping each would cover the face it encloses.
    let fx = folded();
    let doc = fx.document.to_str().unwrap();
    let faces = face_corners(&fx.document, "r0001");
    let centre = (0..faces.len()).find(|&i| faces[i].iter().all(|p| f64::from_bits(p[2]) < -9.0)).unwrap();
    let ring: Vec<usize> = (0..faces.len())
        .filter(|&j| j != centre && faces[j].iter().any(|p| faces[centre].contains(p)))
        .collect();
    assert!(ring.len() >= 9, "{}", ring.len());
    let selection = select_faces(&fx.s, &fx.document, &ring, "ring");
    let request = fx.s.write("ring.json", &json!({"schema":"3dp/model-edit-request/1","request_id":"ring-1","expected_parent":head(&fx.document),
        "operations":[{"id":"op","selection":{"kind":"stored","selection":selection},
            "edit":{"kind":"blender","parameters":{"script":"adapter_repair_patch","mode":"window","args":{"max_edge_mm":2.0},"halo_rings":1,
                "patch":{"max_edge_length_mm":2.0,"max_deviation_mm":1.0,"close_open_edges":true}}}}],
        "limits":{"max_bytes":4294967296u64,"max_work_steps":4000000000u64,"max_elapsed_ms":300000},
        "require":{"checks":["degenerate_faces","duplicate_faces","boundary_edges","nonmanifold_edges","nonmanifold_vertices","winding_coherence","shell_orientation","intersections"],
            "options":{"scope":"world","intersections":{"scope":"all_objects"}}}}));
    let parent = head(&fx.document);
    let (code, body) = run(&["model", "edit", "--document", doc, "--request", request.to_str().unwrap()]);
    assert_eq!(code, 4, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_engine_failed", "{body}");
    assert_eq!(head(&fx.document), parent);
    let attempts: Vec<_> = fs::read_dir(fx.document.join("adapter-attempts")).unwrap().map(|e| e.unwrap().path()).collect();
    let stderr = fs::read_dir(&attempts[0]).unwrap().map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with("stderr.log"))
        .map(|p| fs::read_to_string(p).unwrap()).collect::<String>();
    assert!(stderr.contains("disconnected seam"), "{stderr}");
}
