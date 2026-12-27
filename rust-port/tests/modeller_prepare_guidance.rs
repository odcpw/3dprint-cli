//! X2: refusals that guide the agent, discoverable vocabulary and stated defaults.
//!
//! Real CLI, real FM04 checks, the real Blender named by this machine's profile and the real
//! offline QIDI Studio route; nothing is mocked. Analytic inputs: an icosphere with vertices slid
//! along the surface past a neighbour (located self-intersections on a curved surface), written
//! as an unwelded float32 STL soup like a Meshy STL.
//!
//! - Two folds on a protected feature: `model prepare` refuses at repair with BOTH defects in
//!   `failure.details.located`, each in the head's (post-scale) frame and in the frame the feature
//!   was selected in, states what the head holds, and recovery[0] resumes from repair. Following
//!   the recovery templates with explicit review of the membership and tolerance completes the recipe.
//! - A patch over its tolerance: the refusal names the max_deviation_mm each window needs and the
//!   nearest protected feature; exactly that value repairs, slightly less refuses again.
//! - Every Query, RequirementClass, Criterion and AcceptanceStage variant (read from the enums'
//!   own serde vocabulary) is listed in capabilities and named in the guides.
use serde::de::DeserializeOwned;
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
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-guidance-tests"));
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("g-{}", uuid::Uuid::new_v4()));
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

fn run_in(s: &Scratch, args: &[String]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1790467200")
        .env("FMODELLER_WORKER_SCRATCH", s.path("worker-scratch"))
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
    (code, body)
}
fn run(s: &Scratch, args: &[&str]) -> (i32, Value) {
    run_in(s, &args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
}
fn ok(result: (i32, Value)) -> Value {
    let (code, body) = result;
    assert_eq!(code, 0, "{body}");
    body
}
/// Run a recovery entry exactly as given, except that argv[0] (the repository launcher, which
/// would build the crate) is this test's binary.
fn run_recovery(s: &Scratch, entry: &Value) -> (i32, Value) {
    let argv: Vec<String> = entry["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    assert!(argv[0].ends_with("3dp"), "recovery argv starts with the 3dp launcher: {argv:?}");
    run_in(s, &argv[1..])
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

fn dot(a: P, b: P) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Slide the vertex furthest along `dir` past its furthest neighbour, on the sphere: its fan
/// folds over that neighbour's fan. Returns the moved vertex.
fn fold(v: &mut [P], f: &[[usize; 3]], radius: f64, dir: P) -> usize {
    let top = (0..v.len()).max_by(|&a, &b| dot(v[a], dir).total_cmp(&dot(v[b], dir))).unwrap();
    let ring: BTreeSet<usize> = f.iter().filter(|t| t.contains(&top)).flatten().copied().filter(|&i| i != top).collect();
    let u = *ring.iter().max_by(|&&a, &&b| dot(v[a], dir).total_cmp(&dot(v[b], dir))).unwrap();
    let p = [0, 1, 2].map(|k| v[u][k] + 0.7 * (v[u][k] - v[top][k]));
    let l = dot(p, p).sqrt();
    v[top] = p.map(|c| c / l * radius);
    top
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

/// Faces within `rings` shared-vertex rings of `seeds`.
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

/// Closest distance from p to triangle t, by projection and edge clamping (written here, not
/// the modeller's routine).
fn point_triangle(p: P, t: [P; 3]) -> f64 {
    let sub = |a: P, b: P| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let cross = |a: P, b: P| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let seg = |p: P, a: P, b: P| {
        let ab = sub(b, a);
        let s = (dot(sub(p, a), ab) / dot(ab, ab)).clamp(0.0, 1.0);
        let q = [a[0] + s * ab[0], a[1] + s * ab[1], a[2] + s * ab[2]];
        dot(sub(p, q), sub(p, q)).sqrt()
    };
    let n = cross(sub(t[1], t[0]), sub(t[2], t[0]));
    let nn = dot(n, n);
    let d = dot(sub(p, t[0]), n) / nn;
    let q = [p[0] - d * n[0], p[1] - d * n[1], p[2] - d * n[2]];
    let inside = (0..3).all(|i| dot(cross(sub(t[(i + 1) % 3], t[i]), sub(q, t[i])), n) >= 0.0);
    if inside {
        (d * d * nn).sqrt()
    } else {
        seg(p, t[0], t[1]).min(seg(p, t[1], t[2])).min(seg(p, t[2], t[0]))
    }
}

// ------------------------------------------------------------------ CLI helpers

fn binding(value: &Value) -> Value {
    json!({"document_id":value["document_id"],"revision":value["revision"],"revision_sha256":value["revision_sha256"]})
}
fn head(s: &Scratch, document: &Path) -> Value {
    binding(&ok(run(s, &["model", "status", "--document", document.to_str().unwrap()]))["document"])
}
fn import(s: &Scratch, name: &str, v: &[P], f: &[[usize; 3]]) -> PathBuf {
    let source = s.path(&format!("{name}.stl"));
    stl(&source, v, f);
    let document = s.path(name);
    ok(run(s, &["model", "import", "--source", source.to_str().unwrap(), "--stl-unit-mm", "1", "--document", document.to_str().unwrap()]));
    document
}
fn select(s: &Scratch, document: &Path, query: Value, tag: &str) -> Value {
    let request = s.write(&format!("sel-{tag}.json"), &json!({"schema":"3dp/model-selection-request/1","model":head(s, document),"query":query}));
    ok(run(s, &["model", "select", "--document", document.to_str().unwrap(), "--request", request.to_str().unwrap()]))["selection"].clone()
}
fn declare(s: &Scratch, document: &Path, name: &str, query: Value, kind: &str) {
    let selection = select(s, document, query, name);
    let request = s.write(&format!("feature-{name}.json"), &json!({"schema":"3dp/model-feature-request/1","expected_parent":head(s, document),
        "declaration":{"name":name,"selections":[selection["id"]],"protect":true,"kind":kind,
            "constraints":[{"id":format!("{name}-preserve"),"purpose":format!("Keep the {name} unchanged"),"class":"hard_geometry","stage":"design",
                "criterion":{"kind":"qualitative","criterion":format!("Keep the {name} unchanged")},"evidence_method":"Exact selected face geometry comparison",
                "qualification":null,"origin":{"kind":"declaration","conversation":format!("x2-guidance-test:{name}")}}]}}));
    ok(run(s, &["model", "feature", "--document", document.to_str().unwrap(), "--request", request.to_str().unwrap()]));
}
fn faces_of_selection_query(f: &[[usize; 3]], v: &[P], lo: P, hi: P) -> HashSet<usize> {
    (0..f.len()).filter(|&i| f[i].iter().all(|&k| (0..3).all(|a| v[k][a] >= lo[a] && v[k][a] <= hi[a]))).collect()
}
fn arr3(v: &Value) -> P {
    let a = v.as_array().unwrap_or_else(|| panic!("not a 3-vector: {v}"));
    [0, 1, 2].map(|k| a[k].as_f64().unwrap())
}
fn qidi_unavailable(code: i32, body: &Value) -> bool {
    let unavailable = code == 3 && body["error"]["field"] == "slice" && std::env::var_os("FMODELLER_ALLOW_NO_QIDI").is_some();
    if unavailable {
        eprintln!("QIDI Studio unavailable; live slice not run: {}", body["error"]);
    }
    unavailable
}

/// Located defects of `model check`, grouped by which fold they belong to (nearest fold vertex).
fn check_locations(s: &Scratch, document: &Path, folds: &[P]) -> Vec<Vec<P>> {
    let (code, body) = run(s, &["model", "check", "--document", document.to_str().unwrap()]);
    assert_eq!(code, 1, "{body}");
    let section = body["checks"]["checks"].as_array().unwrap().iter().find(|c| c["check"] == "intersections").unwrap().clone();
    let mut groups = vec![Vec::new(); folds.len()];
    let all = section["examples"].as_array().unwrap().iter().chain(section["inconclusive_examples"].as_array().unwrap());
    for e in all {
        let p = arr3(&e["location_mm"]);
        let i = (0..folds.len())
            .min_by(|&a, &b| {
                let d = |q: P| dot([p[0] - q[0], p[1] - q[1], p[2] - q[2]], [p[0] - q[0], p[1] - q[1], p[2] - q[2]]);
                d(folds[a]).total_cmp(&d(folds[b]))
            })
            .unwrap();
        groups[i].push(p);
    }
    groups
}

// ------------------------------------------------------------------ tests

#[test]
fn two_protected_defects_are_both_located_in_both_frames_and_the_recovery_completes_the_run() {
    let s = Scratch::new();
    let (mut v, f) = icosphere(4, 10.0);
    let a = fold(&mut v, &f, 10.0, [0.0, 0.0, 1.0]);
    let b = fold(&mut v, &f, 10.0, [1.0, 0.0, 0.2]);
    let folds = [v[a], v[b]];
    let document = import(&s, "sphere", &v, &f);
    let doc = document.to_str().unwrap();
    let expected = check_locations(&s, &document, &folds);
    assert!(expected.iter().all(|g| !g.is_empty()), "both folds are located by model check: {expected:?}");
    // The protected "face": every face above z = -5 (both folds are inside it).
    let (lo, hi) = ([-11.0, -11.0, -5.0], [11.0, 11.0, 11.0]);
    declare(&s, &document, "face", json!({"kind":"bounds","frame":"world","lo_mm":lo,"hi_mm":hi,"rule":"all_corners"}), "appearance");
    let face_faces = faces_of_selection_query(&f, &v, lo, hi);
    let start = head(&s, &document);
    let request = s.write("prepare-1.json", &json!({"schema":"3dp/model-prepare-request/1","request_id":"x2-sphere-1",
        "expected_parent":start,"intent":"make this printable at 40 mm, keep the face unchanged, normal QIDI settings",
        "target_height_mm":40.0,"protect":["face"],"min_wall":{"mm":0.87},"base":{"kind":"flatten","cut_depth_mm":1.0}}));
    let run1 = s.path("run-1");
    let (code, body) = run(&s, &["model", "prepare", "--document", doc, "--request", request.to_str().unwrap(), "--output", run1.to_str().unwrap()]);

    // Planted negative 1: two defects on a protected feature refuse, both located.
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "repair_defect_on_protected", "{body}");
    assert_eq!(body["failure"]["step"], "repair");
    let located = body["failure"]["details"]["located"].as_array().expect("failure.details.located").clone();
    assert_eq!(located.len(), 2, "both defects, not only the first: {located:?}");
    let plan = &body["plan"];
    let scale = plan["uniform_scale"].as_f64().unwrap();
    let (pivot, translate) = (arr3(&plan["pivot_mm"]), arr3(&plan["translate_mm"]));
    assert!(scale > 1.9 && scale < 2.2, "a 20 mm sphere scaled to about 40 mm: {scale}");
    let mut matched = [false, false];
    for d in &located {
        assert_eq!(d["feature"], "face", "{d}");
        assert_eq!(d["what"], "protected");
        let current = arr3(&d["current_frame_mm"]);
        let selection = arr3(&d["selection_frame_mm"]);
        // The two frames differ by exactly the declared similarity of step 1.
        let mapped = [0, 1, 2].map(|k| scale * (selection[k] - pivot[k]) + pivot[k] + translate[k]);
        for k in 0..3 {
            assert!((mapped[k] - current[k]).abs() < 1e-6, "current = similarity(selection): {mapped:?} vs {current:?}");
        }
        // And the selection frame is the frame the user looked at: model check on the import.
        let i = (0..2).min_by(|&x, &y| {
            let dd = |q: P| dot([selection[0] - q[0], selection[1] - q[1], selection[2] - q[2]], [selection[0] - q[0], selection[1] - q[1], selection[2] - q[2]]);
            dd(folds[x]).total_cmp(&dd(folds[y]))
        }).unwrap();
        let mean = [0, 1, 2].map(|k| expected[i].iter().map(|p| p[k]).sum::<f64>() / expected[i].len() as f64);
        assert_eq!(d["findings"].as_u64().unwrap() as usize, expected[i].len(), "every finding of the fold is in its defect: {d}");
        for k in 0..3 {
            assert!((mean[k] - selection[k]).abs() < 1e-3, "selection frame = import frame of model check: {mean:?} vs {selection:?}");
        }
        assert_eq!(d["selection_frame"]["revision"], "r0001", "{d}");
        assert!(d["faces_on_feature"].as_array().unwrap().iter().all(|x| face_faces.contains(&(x.as_u64().unwrap() as usize))));
        matched[i] = true;
    }
    assert_eq!(matched, [true, true], "one located entry per fold");
    // The head is stated: step 1's output, not the start.
    let scaled = body["steps"][0]["revision_after"].clone();
    assert_eq!(body["head"]["revision"], scaled, "{}", body["head"]);
    assert_eq!(body["head"]["is_start"], false);
    assert!(body["head"]["holds"].as_str().unwrap().contains("scale_place"), "{}", body["head"]);
    assert_eq!(head(&s, &document), scaled, "nothing else was published");
    // recovery[0] resumes from repair; recovery[1..] select and revise with real argv.
    let recovery = body["recovery"].as_array().unwrap().clone();
    let argv0: Vec<&str> = recovery[0]["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    let at = |flag: &str| argv0.iter().position(|a| *a == flag).map(|i| argv0[i + 1]);
    assert_eq!(at("--resume"), Some(run1.to_str().unwrap()), "{argv0:?}");
    assert_eq!(at("--from-step"), Some("repair"), "{argv0:?}");
    assert_eq!(recovery.len(), 3, "resume, select, revise: {recovery:?}");
    assert!(recovery[1]["argv"].as_array().unwrap().iter().any(|a| a == "select"));
    assert!(recovery[2]["argv"].as_array().unwrap().iter().any(|a| a == "feature"));
    // The prepare result echoes the default QIDI process for a figurine and why.
    assert_eq!(body["slice_settings"]["process"], "process-0.16-figurine.json", "{}", body["slice_settings"]);
    assert_eq!(body["slice_settings"]["is_figurine_default"], true);
    assert!(body["slice_settings"]["reason"].as_str().unwrap().contains("supports off"), "{}", body["slice_settings"]);

    // Planted negative 2: a resume from an earlier step would walk the feature revision back.
    let template = |argv: &Value| -> PathBuf { PathBuf::from(argv.as_array().unwrap().last().unwrap().as_str().unwrap()) };
    let selected = ok(run_recovery(&s, &recovery[1]));
    let sid = selected["selection"]["id"].as_str().unwrap().to_string();
    // The difference query left both defect neighbourhoods out of the face, nothing else.
    let kept_faces = selected["report"]["faces"].as_u64().unwrap() as usize;
    assert!(kept_faces < face_faces.len() && kept_faces > face_faces.len() / 2, "{kept_faces} of {}", face_faces.len());
    let revise_path = template(&recovery[2]["argv"]);
    let text = fs::read_to_string(&revise_path).unwrap();
    let placeholder = text.split('"').find(|t| t.starts_with("SELECTION_ID_FROM_")).expect("placeholder in the template").to_string();
    fs::write(&revise_path, text.replace(&placeholder, &sid).replace("QUOTE THE USER", "test: release the two fold neighbourhoods")).unwrap();
    let (code, pending) = run_recovery(&s, &recovery[2]);
    assert_eq!(code, 5, "{pending}");
    assert_eq!(pending["published"], false);
    let mut confirmed = recovery[2].clone();
    confirmed["argv"].as_array_mut().unwrap().extend([
        json!("--confirm-protection-change"), pending["protection_review"]["sha256"].clone()
    ]);
    let revised = ok(run_recovery(&s, &confirmed));
    assert_eq!(revised["feature"]["name"], "face");
    let mut early: Vec<String> = recovery[0]["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    let fs_i = early.iter().position(|a| a == "--from-step").unwrap();
    early[fs_i + 1] = "scale_place".into();
    let out_i = early.iter().position(|a| a == "--output").unwrap();
    early[out_i + 1] = s.path("run-early").display().to_string();
    let (code, refused) = run_in(&s, &early[1..]);
    assert_eq!(code, 2, "{refused}");
    assert_eq!(refused["error"]["code"], "prepare_resume_revisions_on_top", "{refused}");

    // Use the synthetic fixture's measured limit only after checking that the
    // recovery request has not silently relaxed the previous tolerance.
    let mut entry = recovery[0].clone();
    let mut last = Value::Null;
    let mut reviewed_limit = Value::Null;
    for round in 0..4 {
        let (code, body) = run_recovery(&s, &entry);
        if qidi_unavailable(code, &body) {
            return;
        }
        eprintln!("evidence: recovery round {round}: exit {code}, status {}, error {}", body["status"], body["error"]["code"]);
        last = body.clone();
        if body["status"] == "completed" {
            break;
        }
        assert_eq!(body["failure"]["step"], "repair", "round {round}: only repair tolerance may still refuse: {body}");
        assert_eq!(body["error"]["code"], "blender_adapter_patch_deviation", "{body}");
        let next = Path::new(body["failure"]["next"]["prepare"].as_str().unwrap());
        let mut copy: Value = serde_json::from_slice(&fs::read(next).unwrap()).unwrap();
        assert_eq!(copy["repair"]["parameters"]["max_deviation_mm"], reviewed_limit);
        let measured = body["failure"]["details"]["required_max_deviation_mm"].as_f64().unwrap();
        assert!(measured > reviewed_limit.as_f64().unwrap_or(0.0) && measured < 0.4);
        reviewed_limit = json!(measured);
        copy["repair"]["parameters"]["max_deviation_mm"] = reviewed_limit.clone();
        fs::write(next, serde_json::to_vec(&copy).unwrap()).unwrap();
        entry = body["recovery"][0].clone();
    }
    assert_eq!(last["status"], "completed", "{last}");
    assert!(last["slice"]["grams"].as_f64().is_some_and(|g| g > 0.0), "QIDI really sliced the export: {}", last["slice"]);
    let face = last["protected_preservation"].as_array().unwrap().iter().find(|p| p["feature"] == "face").unwrap().clone();
    assert_eq!(face["unchanged_up_to_mapping"], true, "the revised face membership is byte-identical: {face}");
    let revised_by = &face["membership_revised"];
    assert!(revised_by["released_faces"].as_u64().unwrap() > 0, "{face}");
    assert_eq!(revised_by["added_faces"], 0, "{face}");
    let note = last["residuals"].as_array().unwrap().iter().find(|r| r["kind"] == "protected_membership_revised").expect("disclosed").clone();
    assert_eq!(note["blocking"], false);
    assert!(last["steps"][2]["summary"]["status"] == "repaired", "{}", last["steps"][2]);
    assert_eq!(last["slice"]["printing"], false);
    eprintln!("evidence: located {:?}; released {} of {} face faces; repair max deviation {}; slice {} g",
        located.iter().map(|d| (d["findings"].clone(), d["current_frame_mm"].clone(), d["selection_frame_mm"].clone())).collect::<Vec<_>>(),
        revised_by["released_faces"], revised_by["start_faces"], last["measurements"]["max_repair_deviation_mm"], last["slice"]["grams"]);
}

#[test]
fn a_patch_over_tolerance_names_the_required_deviation_and_the_nearest_protected_feature() {
    let s = Scratch::new();
    let (mut v, f) = icosphere(3, 10.0);
    let top = fold(&mut v, &f, 10.0, [0.0, 0.0, 1.0]);
    let document = import(&s, "folded", &v, &f);
    let doc = document.to_str().unwrap();
    // Seeds: the faces of the located findings, from a read-only plan.
    let plan_req = s.write("plan.json", &json!({"schema":"3dp/model-repair-request/1","request_id":"plan-0","expected_parent":head(&s, &document),"plan_only":true}));
    let plan = ok(run(&s, &["model", "repair", "--document", doc, "--request", plan_req.to_str().unwrap()]));
    let seeds: HashSet<usize> = plan["located"].as_array().unwrap().iter()
        .flat_map(|l| l["faces"].as_array().unwrap().iter().map(|x| x.as_u64().unwrap() as usize)).collect();
    assert!(seeds.iter().any(|&x| f[x].contains(&top)));
    // A protected "stamen": one face five rings out, a few millimetres from the two-ring window.
    let dist = rings_of(&f, &seeds, 5);
    let mut ring5: Vec<usize> = dist.iter().filter(|(_, d)| **d == 5).map(|(x, _)| *x).collect();
    ring5.sort_unstable();
    let stamen = ring5[0];
    let refs: Vec<Value> = [stamen].iter().map(|&x| json!({"object":0,"mesh":0,"face":x})).collect();
    declare(&s, &document, "stamen", json!({"kind":"faces","faces":refs}), "fragile");
    let parent = head(&s, &document);
    let repair = |id: &str, extra: Value| {
        let mut body = json!({"schema":"3dp/model-repair-request/1","request_id":id,"expected_parent":parent,"allow_near":["stamen"]});
        for (k, x) in extra.as_object().unwrap() {
            body[k] = x.clone();
        }
        let path = s.write(&format!("repair-{id}.json"), &body);
        run(&s, &["model", "repair", "--document", doc, "--request", path.to_str().unwrap()])
    };
    // Planted negative: a tolerance no patch can meet.
    let (code, body) = repair("tight", json!({"max_deviation_mm":0.0001}));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_patch_deviation", "{body}");
    let r = &body["refusal"];
    let over = r["windows_over_tolerance"].as_array().expect("per-window guidance").clone();
    assert_eq!(over.len(), 1, "{r}");
    let w = &over[0];
    let (da, db) = (w["deviation_patch_to_removed_mm"].as_f64().unwrap(), w["deviation_removed_to_patch_mm"].as_f64().unwrap());
    let required = w["required_max_deviation_mm"].as_f64().unwrap();
    assert!(required >= da.max(db) && required - da.max(db) < 1e-4, "required = max of both deviations, rounded up: {w}");
    assert_eq!(r["required_max_deviation_mm"].as_f64().unwrap(), required);
    // Nearest protected feature, checked against an independent distance.
    assert_eq!(w["nearest_protected"]["feature"], "stamen", "{w}");
    assert_eq!(body["windows"][0]["extra_rings"], 0, "the window is exactly the two-ring halo");
    let window: Vec<usize> = rings_of(&f, &seeds, 2).into_keys().collect();
    assert_eq!(body["windows"][0]["faces"].as_u64().unwrap() as usize, window.len(), "same window as the independent rings");
    let stamen_t = f[stamen].map(|k| v[k]);
    let mut best = f64::INFINITY;
    for &x in &window {
        for &k in &f[x] {
            best = best.min(point_triangle(v[k], stamen_t));
        }
    }
    let reported = w["nearest_protected"]["distance_mm"].as_f64().unwrap();
    assert!((reported - best).abs() < 1e-5, "nearest protected distance {reported} vs independent {best}");
    let reasonable_expected = required <= 0.4 && best >= 2.0;
    assert_eq!(w["raise_reasonable"], reasonable_expected, "{w}");
    assert!(w["reason"].as_str().is_some_and(|t| !t.is_empty()));
    assert_eq!(head(&s, &document), parent, "nothing published");
    // Slightly less than required still refuses; exactly the required value repairs.
    let (code, again) = repair("just-under", json!({"max_deviation_mm":da.max(db) - 0.001}));
    assert_eq!(code, 1, "{again}");
    assert_eq!(again["error"]["code"], "blender_adapter_patch_deviation", "{again}");
    let fixed = ok(repair("required", json!({"max_deviation_mm":required})));
    assert_eq!(fixed["status"], "repaired", "{fixed}");
    assert_eq!(fixed["windows"][0]["near_protected"][0]["feature"], "stamen", "published windows name their neighbours too");
    eprintln!("evidence: required {required} mm (deviations {da}/{db}); stamen at {reported} mm (independent {best}); raise_reasonable {}", w["raise_reasonable"]);
}

/// The variant names of a serde enum, read from its own "unknown variant" error.
fn variants<T: DeserializeOwned + std::fmt::Debug>(probe: Value) -> BTreeSet<String> {
    let message = serde_json::from_value::<T>(probe).unwrap_err().to_string();
    let list = message.split("expected one of ").nth(1).unwrap_or_else(|| panic!("serde lists the variants: {message}"));
    list.split(',').map(|x| x.trim().trim_matches('`').split('`').next().unwrap().to_string()).filter(|x| !x.is_empty()).collect()
}
fn missing(listed: &BTreeSet<String>, all: &BTreeSet<String>) -> Vec<String> {
    all.difference(listed).cloned().collect()
}

#[test]
fn capabilities_and_guides_name_every_query_and_constraint_variant() {
    use threedp_rs::manufacturing::{AcceptanceStage, Criterion, RequirementClass};
    use threedp_rs::modeller::select::Query;
    use threedp_rs::modeller::selection_requests::BindingSource;
    let queries = variants::<Query>(json!({"kind":"__none__"}));
    let classes = variants::<RequirementClass>(json!("__none__"));
    let criteria = variants::<Criterion>(json!({"kind":"__none__"}));
    let stages = variants::<AcceptanceStage>(json!("__none__"));
    let bindings = variants::<BindingSource>(json!({"kind":"__none__"}));
    // The probe really enumerates: the known compound kinds are there.
    for k in ["union", "intersection", "difference", "grow", "bounds"] {
        assert!(queries.contains(k), "{queries:?}");
    }
    assert_eq!(classes.len(), 3, "{classes:?}");
    let s = Scratch::new();
    let caps = ok(run(&s, &["capabilities"]));
    let vocab = &caps["native_model"]["vocabulary"];
    let listed = |key: &str| -> BTreeSet<String> {
        vocab[key].as_array().unwrap_or_else(|| panic!("vocabulary.{key}")).iter().map(|x| x["kind"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(missing(&listed("selection_query_kinds"), &queries), Vec::<String>::new());
    assert_eq!(missing(&listed("selection_binding_kinds"), &bindings), Vec::<String>::new());
    assert_eq!(missing(&listed("requirement_classes"), &classes), Vec::<String>::new());
    assert_eq!(missing(&listed("criterion_kinds"), &criteria), Vec::<String>::new());
    assert_eq!(missing(&listed("acceptance_stages"), &stages), Vec::<String>::new());
    // Nothing listed that the enums do not accept.
    assert_eq!(missing(&queries, &listed("selection_query_kinds")), Vec::<String>::new());
    assert_eq!(missing(&classes, &listed("requirement_classes")), Vec::<String>::new());
    // Planted negative: the checker reports a dropped variant.
    let mut dropped = listed("selection_query_kinds");
    dropped.remove("difference");
    assert_eq!(missing(&dropped, &queries), vec!["difference".to_string()]);
    // The guides name every kind in code spans.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let selection = fs::read_to_string(root.join("docs/fmodeller/SELECTION.md")).unwrap();
    let prepare = fs::read_to_string(root.join("docs/fmodeller/PREPARE.md")).unwrap();
    for k in queries.iter().chain(&bindings) {
        assert!(selection.contains(&format!("`{k}`")), "SELECTION.md names `{k}`");
    }
    for k in classes.iter().chain(&criteria).chain(&stages) {
        assert!(prepare.contains(&format!("`{k}`")), "PREPARE.md names `{k}`");
    }
    // The default figurine process is stated in the capabilities' prepare contract.
    let defaults = &caps["native_model"]["prepare"]["defaults"]["slice"];
    assert_eq!(defaults["default_process"], "process-0.16-figurine.json", "{defaults}");
}

#[test]
fn the_figurine_default_process_and_a_stock_choice_are_echoed_with_their_reason() {
    let s = Scratch::new();
    let (v, f) = icosphere(2, 10.0);
    let document = import(&s, "plain", &v, &f);
    let doc = document.to_str().unwrap();
    let plan = |id: &str, slice: Value| {
        let mut request = json!({"schema":"3dp/model-prepare-request/1","request_id":id,"expected_parent":head(&s, &document),
            "target_height_mm":30.0,"min_wall":{"from_process":true},"base":{"kind":"none"}});
        if !slice.is_null() {
            request["slice"] = slice;
        }
        let path = s.write(&format!("{id}.json"), &request);
        run(&s, &["model", "prepare", "--document", doc, "--request", path.to_str().unwrap(), "--output", s.path(id).to_str().unwrap(), "--plan-only"])
    };
    let default = ok(plan("default", Value::Null));
    let settings = &default["slice_settings"];
    assert_eq!(settings["process"], "process-0.16-figurine.json", "{settings}");
    assert_eq!(settings["filaments"], "filament-generic-pla.json");
    assert_eq!(settings["is_figurine_default"], true);
    assert!(settings["process_origin"].as_str().unwrap().contains("default"));
    // min_wall from the process really read the figurine profile: 0.42 + 0.45.
    assert!((default["plan"]["min_wall_mm"].as_f64().unwrap() - 0.87).abs() < 1e-9, "{}", default["plan"]["min_wall_mm"]);
    let stock = ok(plan("stock", json!({"process":"process-0.16-optimal.json","filaments":"filament-generic-pla.json"})));
    assert_eq!(stock["slice_settings"]["is_figurine_default"], false);
    assert_eq!(stock["slice_settings"]["process_origin"], "request");
    assert!(stock["slice_settings"]["reason"].as_str().unwrap().contains("supports OFF"), "{}", stock["slice_settings"]);
    // Planted negative: an unknown process is refused, never silently replaced by the default.
    let (code, body) = plan("unknown", json!({"process":"process-does-not-exist.json"}));
    assert_eq!(code, 3, "{body}");
    assert_eq!(body["error"]["code"], "prepare_profile_missing", "{body}");
}
