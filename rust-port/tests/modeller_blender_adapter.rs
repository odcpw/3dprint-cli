//! The declared headless-Blender adapter, driven through the real CLI with the real Blender
//! named by this machine's profile. There is no mock engine: a test that needs Blender fails
//! when the profile does not resolve it.
//!
//! The analytic input is a radius-10 mm icosphere (two subdivisions, 320 faces), imported as an
//! unwelded STL soup like a Meshy STL. Its bottom cap (z <= -6 mm) is a protected feature.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-blender-tests"));
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("ba-{}", uuid::Uuid::new_v4()));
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

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn run_with(args: &[&str], env: &[(&str, Option<&str>)]) -> (i32, Value, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_threedp-rs"));
    command.args(args).env("SOURCE_DATE_EPOCH", "1790467200");
    for (key, value) in env {
        match value {
            Some(v) => command.env(key, v),
            None => command.env_remove(key),
        };
    }
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{error}: stdout={} stderr={stderr}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(body["schema"], "3dp/1", "{body} {stderr}");
    assert!(body.get("errors").is_none(), "{body}");
    let code = output.status.code().expect("CLI exits normally");
    if code != 0 {
        assert!(body["error"].is_object(), "{body} {stderr}");
        assert!(
            body["recovery"].as_array().is_some_and(|r| !r.is_empty()),
            "{body}"
        );
    }
    (code, body, stderr)
}
fn run(args: &[&str]) -> (i32, Value, String) {
    run_with(args, &[])
}
fn ok(result: (i32, Value, String)) -> Value {
    let (code, body, stderr) = result;
    assert_eq!(code, 0, "{body} {stderr}");
    assert_eq!(body["ok"], true, "{body}");
    body
}

/// Two-subdivision icosphere of radius 10 mm, float32 coordinates, as a binary STL.
fn icosphere_stl(path: &Path) {
    let t = (1.0 + 5f64.sqrt()) / 2.0;
    let mut v: Vec<[f64; 3]> = [
        [-1.0, t, 0.0],
        [1.0, t, 0.0],
        [-1.0, -t, 0.0],
        [1.0, -t, 0.0],
        [0.0, -1.0, t],
        [0.0, 1.0, t],
        [0.0, -1.0, -t],
        [0.0, 1.0, -t],
        [t, 0.0, -1.0],
        [t, 0.0, 1.0],
        [-t, 0.0, -1.0],
        [-t, 0.0, 1.0],
    ]
    .to_vec();
    let norm = |p: [f64; 3]| {
        let l = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        [p[0] / l, p[1] / l, p[2] / l]
    };
    v = v.into_iter().map(norm).collect();
    let mut f: Vec<[usize; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    for _ in 0..2 {
        let mut cache = std::collections::HashMap::new();
        let mut next = Vec::new();
        for [a, b, c] in f {
            let mut mid = |x: usize, y: usize| {
                *cache.entry((x.min(y), x.max(y))).or_insert_with(|| {
                    let p = norm([
                        (v[x][0] + v[y][0]) / 2.0,
                        (v[x][1] + v[y][1]) / 2.0,
                        (v[x][2] + v[y][2]) / 2.0,
                    ]);
                    v.push(p);
                    v.len() - 1
                })
            };
            let (ab, bc, ca) = (mid(a, b), mid(b, c), mid(c, a));
            next.extend([[a, ab, ca], [b, bc, ab], [c, ca, bc], [ab, bc, ca]]);
        }
        f = next;
    }
    let mut bytes = vec![0u8; 80];
    bytes.extend_from_slice(&(f.len() as u32).to_le_bytes());
    for tri in &f {
        bytes.extend_from_slice(&[0u8; 12]);
        for &i in tri {
            for axis in 0..3 {
                bytes.extend_from_slice(&((v[i][axis] * 10.0) as f32).to_le_bytes());
            }
        }
        bytes.extend_from_slice(&[0, 0]);
    }
    fs::write(path, bytes).unwrap();
}

fn binding(value: &Value) -> Value {
    json!({"document_id":value["document_id"], "revision":value["revision"],
           "revision_sha256":value["revision_sha256"]})
}
fn head(document: &Path) -> Value {
    binding(&ok(run(&["model", "status", "--document", document.to_str().unwrap()]))["document"])
}
fn record(document: &Path, revision: &str) -> Value {
    serde_json::from_slice(
        &fs::read(document.join("revisions").join(revision).join("record.json")).unwrap(),
    )
    .unwrap()
}
fn blob_sha(record: &Value, kind: &str) -> String {
    record["meshes"][0][kind]["sha256"].as_str().unwrap().to_owned()
}
/// Each face as its three exact corner positions (bit patterns), in stored order.
fn face_corners(document: &Path, record: &Value) -> Vec<[[u64; 3]; 3]> {
    let read = |kind: &str| fs::read(document.join(record["meshes"][0][kind]["path"].as_str().unwrap())).unwrap();
    let positions: Vec<[u64; 3]> = read("positions")
        .chunks_exact(24)
        .map(|c| [0, 1, 2].map(|a| f64::from_le_bytes(c[a * 8..a * 8 + 8].try_into().unwrap()).to_bits()))
        .collect();
    read("triangles")
        .chunks_exact(12)
        .map(|c| {
            [0, 1, 2].map(|k| positions[u32::from_le_bytes(c[k * 4..k * 4 + 4].try_into().unwrap()) as usize])
        })
        .collect()
}
fn z_of(bits: [u64; 3]) -> f64 {
    f64::from_bits(bits[2])
}

fn checks(first: &str) -> Value {
    let mut names = vec![
        "degenerate_faces", "duplicate_faces", "boundary_edges", "nonmanifold_edges",
        "nonmanifold_vertices", "winding_coherence", "shell_orientation", "intersections",
    ];
    names.retain(|n| *n != first);
    names.insert(0, first);
    json!({"checks":names, "options":{"scope":"world","intersections":{"scope":"all_objects"}}})
}

struct Fixture {
    s: Scratch,
    document: PathBuf,
    model: Value,
    top: Value,
    bottom: Value,
    all: Value,
}

fn select(s: &Scratch, document: &Path, model: &Value, name: &str, lo: f64, hi: f64) -> Value {
    let request = s.write(
        name,
        &json!({"schema":"3dp/model-selection-request/1","model":model,
            "query":{"kind":"bounds","frame":"world","lo_mm":[-20.0,-20.0,lo],"hi_mm":[20.0,20.0,hi],"rule":"all_corners"}}),
    );
    ok(run(&["model", "select", "--document", document.to_str().unwrap(), "--request", request.to_str().unwrap()]))["selection"].clone()
}

/// Import, protect the bottom cap as feature `base`, then select top cap, bottom cap and all.
fn fixture() -> Fixture {
    let s = Scratch::new();
    let stl = s.path("icosphere.stl");
    icosphere_stl(&stl);
    let document = s.path("doc");
    ok(run(&["model", "import", "--source", stl.to_str().unwrap(), "--stl-unit-mm", "1", "--document", document.to_str().unwrap()]));
    let r1 = head(&document);
    let bottom1 = select(&s, &document, &r1, "bottom1.json", -20.0, -6.0);
    let feature = s.write(
        "feature.json",
        &json!({"schema":"3dp/model-feature-request/1","expected_parent":r1,
            "declaration":{"name":"base","selections":[bottom1["id"]],"protect":true,"kind":"base"}}),
    );
    ok(run(&["model", "feature", "--document", document.to_str().unwrap(), "--request", feature.to_str().unwrap()]));
    let model = head(&document);
    let top = select(&s, &document, &model, "top.json", 6.0, 20.0);
    let bottom = select(&s, &document, &model, "bottom.json", -20.0, -6.0);
    let all = select(&s, &document, &model, "all.json", -20.0, 20.0);
    Fixture { s, document, model, top, bottom, all }
}

impl Fixture {
    fn doc(&self) -> &str {
        self.document.to_str().unwrap()
    }
    fn request(&self, id: &str, selection: &Value, parameters: Value, first_check: &str, propose: bool) -> PathBuf {
        self.s.write(
            &format!("{id}.json"),
            &json!({"schema":"3dp/model-edit-request/1","request_id":id,"expected_parent":self.model,
                "operations":[{"id":"op","selection":{"kind":"stored","selection":selection},
                    "edit":{"kind":"blender","parameters":parameters}}],
                "require":checks(first_check),"propose":propose}),
        )
    }
    fn edit(&self, request: &Path) -> (i32, Value, String) {
        run(&["model", "edit", "--document", self.doc(), "--request", request.to_str().unwrap()])
    }
    fn attempts(&self) -> Vec<PathBuf> {
        let dir = self.document.join("adapter-attempts");
        let mut out: Vec<PathBuf> = fs::read_dir(&dir)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        out.sort();
        out
    }
    fn only_new_attempt(&self, before: &[PathBuf]) -> PathBuf {
        let after = self.attempts();
        let new: Vec<_> = after.iter().filter(|p| !before.contains(p)).collect();
        assert_eq!(new.len(), 1, "{after:?}");
        new[0].clone()
    }
    fn assert_unpublished(&self) {
        assert_eq!(head(&self.document), self.model, "head moved");
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn assert_refused_attempt(attempt: &Path, code: &str) {
    let outcome = read_json(&attempt.join("outcome.json"));
    assert_eq!(outcome["backend"]["native"], false, "{outcome}");
    assert_eq!(outcome["outcome"]["status"], "refused", "{outcome}");
    assert_eq!(outcome["outcome"]["published"], false, "{outcome}");
    assert_eq!(outcome["outcome"]["error"]["code"], code, "{outcome}");
}

fn smooth(pin: bool) -> Value {
    json!({"script":"adapter_region_smooth","mode":"window",
        "args":{"iterations":2,"max_displacement_mm":0.3,"pin_boundary":pin}})
}

#[test]
fn window_smooth_publishes_keeps_protection_and_replays_and_undoes() {
    let fx = fixture();
    let parent = record(&fx.document, fx.model["revision"].as_str().unwrap());
    let before = fx.attempts();
    let request = fx.request("smooth-1", &fx.top, smooth(true), "degenerate_faces", true);
    let proposed = ok(fx.edit(&request));
    // Propose: durable candidate, head unchanged.
    fx.assert_unpublished();
    let candidate = binding(&proposed["model"]);
    assert_ne!(candidate["revision"], fx.model["revision"]);
    let attempt = fx.only_new_attempt(&before);

    // Backend identity and hashes, all re-derived from the files on disk.
    let op = &proposed["edit"]["effects"]["operations"][0];
    let b = &op["blender"];
    assert_eq!(b["backend"]["kind"], "blender_adapter", "{b}");
    assert_eq!(b["backend"]["native"], false);
    assert!(b["backend"]["blender_version"].as_str().unwrap().starts_with("Blender "), "{b}");
    let script = fs::read(repo_root().join("kernel/blender/adapter_region_smooth.py")).unwrap();
    assert_eq!(b["script"]["sha256"], sha256(&script));
    assert_eq!(
        fs::read(attempt.join("scripts/adapter_region_smooth.py")).unwrap(),
        script,
        "the executed copy is the pinned bytes"
    );
    assert_eq!(b["request_sha256"], sha256(&fs::read(attempt.join("request.json")).unwrap()));
    for (list, dir) in [("inputs", "in"), ("outputs", "out")] {
        let files = b[list].as_array().unwrap();
        assert!(files.len() >= 4, "{b}");
        for file in files {
            let name = file["name"].as_str().unwrap();
            let path = if name == "request.json" { attempt.join(name) } else { attempt.join(dir).join(name) };
            assert_eq!(file["sha256"], sha256(&fs::read(&path).unwrap()), "{name}");
        }
    }
    assert_eq!(
        b["attempt_record_sha256"],
        sha256(&fs::read(attempt.join("attempt.json")).unwrap())
    );
    assert!(b["engine"]["wall_ms"].as_u64().unwrap() > 0);
    assert!(b["engine"]["peak_memory_bytes"].as_u64().unwrap() > 0, "{b}");

    // The edit moved the window interior, pinned its boundary and kept everything else exact.
    let m = &b["mapping"];
    assert!(m["moved_vertices"].as_u64().unwrap() > 0, "{m}");
    assert!(m["boundary_edges"].as_u64().unwrap() > 0, "{m}");
    assert!(b["exchange"]["pinned_vertices"].as_u64().unwrap() > 0);
    let displacement = m["max_vertex_displacement_mm"].as_f64().unwrap();
    assert!(displacement > 0.0 && displacement <= 0.3 + 1e-6, "{m}");
    let window = b["exchange"]["window_faces"].as_u64().unwrap();
    assert_eq!(m["unchanged_outside_faces"].as_u64().unwrap(), 320 - window);
    assert_eq!(proposed["edit"]["effects"]["checks"]["all_clear"], true);
    let child = record(&fx.document, candidate["revision"].as_str().unwrap());
    assert_eq!(child["lineage"]["methods"], json!(["blender_adapter"]));

    // Independent byte check: every protected (bottom) face and every face outside the window
    // exists in the child with bit-identical corner positions in the same order.
    let parent_faces = face_corners(&fx.document, &parent);
    let child_faces: HashSet<_> = face_corners(&fx.document, &child).into_iter().collect();
    let protected: Vec<_> = parent_faces
        .iter()
        .filter(|f| f.iter().all(|&p| z_of(p) <= -6.0))
        .collect();
    assert!(!protected.is_empty());
    assert!(protected.iter().all(|f| child_faces.contains(*f)));
    let outside = parent_faces
        .iter()
        .filter(|f| !f.iter().all(|&p| z_of(p) >= 6.0))
        .filter(|f| child_faces.contains(*f))
        .count();
    assert_eq!(outside as u64, 320 - window);
    let moved_child = child_faces.iter().filter(|f| !parent_faces.contains(f)).count();
    assert_eq!(moved_child as u64, window - m["retained_faces"].as_u64().unwrap());

    // Accept the proposal, then replay the identical request: no second Blender run.
    let accept = fx.s.write(
        "accept.json",
        &json!({"schema":"3dp/model-accept-request/1","request_id":"accept-1",
            "expected_parent":fx.model,"proposal":candidate}),
    );
    let accepted = ok(run(&["model", "accept", "--document", fx.doc(), "--request", accept.to_str().unwrap()]));
    let accepted_head = head(&fx.document);
    assert_eq!(binding(&accepted["current_head"]), accepted_head);
    let outcome = read_json(&attempt.join("outcome.json"));
    assert_eq!(outcome["outcome"]["status"], "proposed");
    let replay = ok(fx.edit(&request));
    assert_eq!(replay["edit"]["replayed"], true, "{replay}");
    assert_eq!(binding(&replay["model"]), candidate);
    assert_eq!(fx.attempts().len(), before.len() + 1, "replay must not run Blender again");

    // Reopen and check the accepted head independently.
    let check = fx.s.write(
        "check.json",
        &json!({"schema":"3dp/model-check-request/1","options":checks("intersections")["options"]}),
    );
    let checked = ok(run(&["model", "check", "--document", fx.doc(), "--request", check.to_str().unwrap()]));
    assert_eq!(checked["checks"]["all_clear"], true, "{checked}");

    // Undo restores the parent's exact geometry buffers.
    let undo = fx.s.write(
        "undo.json",
        &json!({"schema":"3dp/model-undo-request/1","request_id":"undo-1","expected_parent":accepted_head}),
    );
    let undone = ok(run(&["model", "undo", "--document", fx.doc(), "--request", undo.to_str().unwrap()]));
    let restored = record(&fx.document, undone["model"]["revision"].as_str().unwrap());
    for kind in ["positions", "triangles", "face_materials"] {
        assert_eq!(blob_sha(&restored, kind), blob_sha(&parent, kind), "{kind}");
    }
}

#[test]
fn whole_identity_maps_every_face_exactly() {
    let fx = fixture();
    let parent = record(&fx.document, fx.model["revision"].as_str().unwrap());
    let request = fx.request(
        "identity-1",
        &fx.all,
        json!({"script":"adapter_identity","mode":"whole"}),
        "degenerate_faces",
        false,
    );
    let published = ok(fx.edit(&request));
    let b = &published["edit"]["effects"]["operations"][0]["blender"];
    let m = &b["mapping"];
    assert_eq!(b["backend"]["native"], false);
    assert_eq!(m["retained_faces"], 320, "{m}");
    assert_eq!(m["changed_faces"], 0, "{m}");
    assert_eq!(m["generated_faces"], 0, "{m}");
    assert_eq!(m["moved_vertices"], 0, "{m}");
    assert_eq!(m["appended_vertices"], 0, "{m}");
    assert_eq!(m["exact_fraction_of_parent_faces"], 1.0, "{m}");
    let child = record(&fx.document, published["model"]["revision"].as_str().unwrap());
    for kind in ["positions", "triangles", "face_materials", "corner_normals"] {
        assert_eq!(blob_sha(&child, kind), blob_sha(&parent, kind), "{kind}");
    }
}

#[test]
fn smoothing_with_pinning_disabled_is_refused_for_moving_the_boundary() {
    let fx = fixture();
    let before = fx.attempts();
    let (code, body, _) = fx.edit(&fx.request("unpinned-1", &fx.top, smooth(false), "degenerate_faces", false));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_pinned_moved", "{body}");
    fx.assert_unpublished();
    let attempt = fx.only_new_attempt(&before);
    assert_refused_attempt(&attempt, "blender_adapter_pinned_moved");
    // Blender did run and its real output is retained beside the refusal.
    assert_eq!(read_json(&attempt.join("out/result.json"))["report"]["pin_boundary"], false);
    assert_eq!(read_json(&attempt.join("attempt.json"))["status"], "refused");
}

#[test]
fn window_over_a_protected_feature_refuses_before_blender_runs() {
    let fx = fixture();
    let before = fx.attempts();
    let (code, body, _) = fx.edit(&fx.request("protected-1", &fx.bottom, smooth(true), "degenerate_faces", false));
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_window_protected", "{body}");
    assert_eq!(fx.attempts(), before, "no attempt directory: Blender never started");
    fx.assert_unpublished();
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn a_byte_modified_pinned_script_is_refused_with_exit_5() {
    let fx = fixture();
    let real = repo_root();
    let root = fx.s.path("root");
    fs::create_dir_all(root.join("plugin/skills")).unwrap();
    fs::create_dir_all(root.join("kernel")).unwrap();
    // A checkout can link profiles/machines to private configuration. This
    // fixture needs only the repository marker and the pinned adapter profile.
    copy_tree(&real.join("profiles/fmodeller"), &root.join("profiles/fmodeller"));
    fs::copy(real.join("profiles/thresholds-default.toml"), root.join("profiles/thresholds-default.toml")).unwrap();
    copy_tree(&real.join("kernel/blender"), &root.join("kernel/blender"));
    let script = root.join("kernel/blender/adapter_region_smooth.py");
    let mut bytes = fs::read(&script).unwrap();
    bytes.extend_from_slice(b"# one extra byte sequence\n");
    fs::write(&script, bytes).unwrap();
    let before = fx.attempts();
    let request = fx.request("changed-1", &fx.top, smooth(true), "degenerate_faces", false);
    let (code, body, _) = run_with(
        &["model", "edit", "--document", fx.doc(), "--request", request.to_str().unwrap()],
        &[("THREEDP_ROOT", Some(root.to_str().unwrap()))],
    );
    assert_eq!(code, 5, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_script_changed", "{body}");
    let recovery = body["recovery"].to_string();
    assert!(recovery.contains("kernel/blender/adapter_region_smooth.py"), "{recovery}");
    assert_eq!(fx.attempts(), before, "Blender never started");
    fx.assert_unpublished();
}

#[test]
fn blender_absent_from_the_machine_profile_is_exit_3() {
    let fx = fixture();
    let profile = fx.s.path("no-blender.toml");
    fs::write(&profile, "schema = \"3dp/machine/1\"\nhost = \"test-no-blender\"\n").unwrap();
    let before = fx.attempts();
    let request = fx.request("absent-1", &fx.top, smooth(true), "degenerate_faces", false);
    let (code, body, _) = run_with(
        &["model", "edit", "--document", fx.doc(), "--request", request.to_str().unwrap()],
        &[
            ("THREEDP_MACHINE_PROFILE", Some(profile.to_str().unwrap())),
            ("THREEDP_ENGINE_BLENDER", None),
        ],
    );
    assert_eq!(code, 3, "{body}");
    assert_eq!(body["error"]["code"], "environment_unavailable", "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("no-blender.toml"), "{body}");
    assert!(body["recovery"].to_string().contains("doctor"), "{body}");
    assert_eq!(fx.attempts(), before);
    fx.assert_unpublished();
}

#[test]
fn a_budget_too_small_for_memory_or_runtime_is_an_engine_failure() {
    let fx = fixture();
    let before = fx.attempts();
    let mut tight = smooth(true);
    tight["budget"] = json!({"memory_mib":32,"runtime_s":60,"tasks":32,"threads":1});
    let (code, body, _) = fx.edit(&fx.request("oom-1", &fx.top, tight, "degenerate_faces", false));
    assert_eq!(code, 4, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_engine_failed", "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("out_of_memory"), "{body}");
    let attempt = fx.only_new_attempt(&before);
    let record = read_json(&attempt.join("attempt.json"));
    assert_eq!(record["status"], "engine_failed");
    assert_eq!(record["failure"]["kind"], "out_of_memory");
    assert!(!record["failure"]["stderr_tail"].as_str().unwrap().is_empty());
    assert!(!attempt.join("out/result.json").exists());
    assert_refused_attempt(&attempt, "blender_adapter_engine_failed");
    fx.assert_unpublished();

    let before = fx.attempts();
    let late = json!({"script":"adapter_test_defect","mode":"whole","args":{"defect":"stall","seconds":60},
        "budget":{"memory_mib":2048,"runtime_s":4,"tasks":32,"threads":1}});
    let (code, body, _) = fx.edit(&fx.request("late-1", &fx.all, late, "degenerate_faces", false));
    assert_eq!(code, 4, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("timeout"), "{body}");
    let attempt = fx.only_new_attempt(&before);
    assert_eq!(read_json(&attempt.join("attempt.json"))["failure"]["kind"], "timeout");
    fx.assert_unpublished();
}

#[test]
fn defective_adapter_output_is_refused_by_native_reverification() {
    let fx = fixture();
    for (defect, first, section) in [
        ("self_intersection", "intersections", "Intersections"),
        ("open_boundary", "boundary_edges", "BoundaryEdges"),
    ] {
        let before = fx.attempts();
        let parameters = json!({"script":"adapter_test_defect","mode":"whole","args":{"defect":defect}});
        let (code, body, _) = fx.edit(&fx.request(&format!("defect-{defect}"), &fx.all, parameters, first, false));
        assert_eq!(code, 1, "{defect}: {body}");
        assert_eq!(body["error"]["code"], "edit_postcondition_failed", "{defect}: {body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains(section), "{defect}: {message}");
        let attempt = fx.only_new_attempt(&before);
        // The adapter accepted the bytes for native verification; FM04 then refused them.
        assert_eq!(read_json(&attempt.join("attempt.json"))["status"], "awaiting_native_verification");
        assert_refused_attempt(&attempt, "edit_postcondition_failed");
        fx.assert_unpublished();
    }
}

#[test]
fn capabilities_list_every_pinned_script_as_non_native_with_its_file_hash() {
    let caps = ok(run(&["capabilities", "--json"]));
    let adapter = &caps["native_model"]["blender_adapter"];
    assert_eq!(adapter["backend"]["native"], false);
    let scripts = adapter["scripts"].as_array().unwrap();
    assert!(scripts.len() >= 2);
    for script in scripts {
        let path = repo_root().join(script["path"].as_str().unwrap());
        assert_eq!(script["sha256"], sha256(&fs::read(path).unwrap()), "{script}");
        assert_eq!(script["native"], false);
    }
    let helper = &adapter["helper"];
    assert_eq!(
        helper["sha256"],
        sha256(&fs::read(repo_root().join(helper["path"].as_str().unwrap())).unwrap())
    );
    assert!(
        caps["native_model"]["edit_requests"]["operations"]
            .as_array()
            .unwrap()
            .contains(&json!("blender"))
    );
}

#[test]
fn halo_context_returns_unchanged_and_a_declared_snap_tolerance_is_measured() {
    let fx = fixture();
    let mut with_halo = smooth(true);
    with_halo["halo_rings"] = json!(1);
    let published = ok(fx.edit(&fx.request("halo-1", &fx.top, with_halo, "degenerate_faces", true)));
    let b = &published["edit"]["effects"]["operations"][0]["blender"];
    let halo = b["exchange"]["halo_faces"].as_u64().unwrap();
    assert!(halo > 0, "{b}");
    assert!(b["mapping"]["retained_faces"].as_u64().unwrap() >= halo, "{b}");
    fx.assert_unpublished();

    // Pinning disabled moves the boundary by at most 0.3 mm; a declared 0.5 mm snap tolerance
    // puts it back exactly and reports how far it was moved.
    let mut snapped = smooth(false);
    snapped["snap_tolerance_mm"] = json!(0.5);
    let published = ok(fx.edit(&fx.request("snap-1", &fx.top, snapped, "degenerate_faces", true)));
    let m = &published["edit"]["effects"]["operations"][0]["blender"]["mapping"];
    assert!(m["snapped_vertices"].as_u64().unwrap() > 0, "{m}");
    let snap = m["max_snap_mm"].as_f64().unwrap();
    assert!(snap > 0.0 && snap <= 0.5, "{m}");

    // The same run with a tolerance below the actual movement is refused.
    let mut tight = smooth(false);
    tight["snap_tolerance_mm"] = json!(1e-6);
    let (code, body, _) = fx.edit(&fx.request("snap-2", &fx.top, tight, "degenerate_faces", false));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_pinned_moved", "{body}");
    fx.assert_unpublished();
}

#[test]
fn a_requested_thickness_minimum_is_screened_on_the_changed_faces() {
    let fx = fixture();
    // The sphere is about 20 mm through; a 1 mm minimum holds on the smoothed cap.
    let mut thick = smooth(true);
    thick["thickness"] = json!({"min_thickness_mm":1.0,"max_distance_mm":30.0,
        "agreement_tolerance_mm":0.05,"max_samples":16});
    let published = ok(fx.edit(&fx.request("thick-1", &fx.top, thick, "degenerate_faces", true)));
    let t = &published["edit"]["effects"]["operations"][0]["blender"]["thickness"];
    assert!(t["consistent"].as_u64().unwrap() > 0, "{t}");
    assert_eq!(t["below_threshold"], 0, "{t}");
    assert!(t["sampled_min_consistent_mm"].as_f64().unwrap() > 15.0, "{t}");

    // A 25 mm minimum is thicker than the sphere: refused, nothing published.
    let before = fx.attempts();
    let mut thin = smooth(true);
    thin["thickness"] = json!({"min_thickness_mm":25.0,"max_distance_mm":30.0,
        "agreement_tolerance_mm":0.05,"max_samples":16});
    let (code, body, _) = fx.edit(&fx.request("thick-2", &fx.top, thin, "degenerate_faces", false));
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "blender_adapter_thickness_below", "{body}");
    assert_refused_attempt(&fx.only_new_attempt(&before), "blender_adapter_thickness_below");
    fx.assert_unpublished();
}
