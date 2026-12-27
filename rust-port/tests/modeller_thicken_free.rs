//! F10: free-standing local thickening (`inflate`) through the real `model` CLI.
//!
//! Fixtures are box unions meshed here on one explicit lattice (every coordinate is a
//! literal of the lattice), so the analytic expectations are independent of the kernel:
//! a 0.6 mm fin on a 12 x 10 x 4 mm block, optionally with a neighbouring wall 0.2 mm away.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-thicken-free-tests"));
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("t-{}", uuid::Uuid::new_v4()));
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

fn run(args: &[&str]) -> (i32, Value, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1790467200")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{error}: stdout={} stderr={stderr}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(body["schema"], "3dp/1", "{body} {stderr}");
    let code = output.status.code().expect("CLI exits normally");
    if code != 0 {
        assert!(body["error"].is_object(), "{body}");
        assert!(
            body["recovery"].as_array().is_some_and(|r| !r.is_empty()),
            "{body}"
        );
    }
    (code, body, stderr)
}
fn ok(result: (i32, Value, String)) -> Value {
    let (code, body, stderr) = result;
    assert_eq!(code, 0, "{body} {stderr}");
    body
}
fn refused(result: (i32, Value, String), exit: i32, code: &str) -> Value {
    let (actual, body, stderr) = result;
    assert_eq!(actual, exit, "{body} {stderr}");
    assert_eq!(body["error"]["code"], code, "{body}");
    body
}
fn binding(v: &Value) -> Value {
    json!({"document_id":v["document_id"],"revision":v["revision"],"revision_sha256":v["revision_sha256"]})
}
fn head(document: &Path) -> Value {
    binding(&ok(run(&["model", "status", "--document", document.to_str().unwrap()]))["document"])
}

// ------------------------------------------------------------------ lattice fixture

type Box3 = ([f64; 3], [f64; 3]);

/// Boundary of a union of lattice-aligned boxes: one outward quad (two triangles) per
/// filled-cell face whose neighbour is empty. Shared lattice lines make it watertight.
fn lattice_stl(xs: &[f64], ys: &[f64], zs: &[f64], boxes: &[Box3]) -> String {
    let filled = |i: isize, j: isize, k: isize| -> bool {
        if i < 0 || j < 0 || k < 0 {
            return false;
        }
        let (i, j, k) = (i as usize, j as usize, k as usize);
        if i + 1 >= xs.len() || j + 1 >= ys.len() || k + 1 >= zs.len() {
            return false;
        }
        let c = [
            0.5 * (xs[i] + xs[i + 1]),
            0.5 * (ys[j] + ys[j + 1]),
            0.5 * (zs[k] + zs[k + 1]),
        ];
        boxes
            .iter()
            .any(|(lo, hi)| (0..3).all(|a| c[a] > lo[a] && c[a] < hi[a]))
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
    let (nx, ny, nz) = (xs.len() - 1, ys.len() - 1, zs.len() - 1);
    for i in 0..nx as isize {
        for j in 0..ny as isize {
            for k in 0..nz as isize {
                if !filled(i, j, k) {
                    continue;
                }
                let (x0, x1) = (xs[i as usize], xs[i as usize + 1]);
                let (y0, y1) = (ys[j as usize], ys[j as usize + 1]);
                let (z0, z1) = (zs[k as usize], zs[k as usize + 1]);
                // Counterclockwise seen from outside.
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

const FIN_HALF: f64 = 0.3;
const BLOCK_TOP: f64 = 4.0;
const FIN_TOP: f64 = 14.0;

fn lattice(with_wall: bool) -> String {
    let xs = [-6.0, -3.0, -1.5, -0.3, 0.3, 0.5, 2.5, 4.0, 6.0];
    let mut ys = vec![-5.0];
    ys.extend((0..=16).map(|i| -4.0 + 0.5 * i as f64));
    ys.push(5.0);
    let mut zs = vec![0.0, 2.0];
    zs.extend((0..=20).map(|i| 4.0 + 0.5 * i as f64));
    let mut boxes = vec![
        ([-6.0, -5.0, 0.0], [6.0, 5.0, BLOCK_TOP]),
        ([-FIN_HALF, -4.0, BLOCK_TOP], [FIN_HALF, 4.0, FIN_TOP]),
    ];
    if with_wall {
        // 0.2 mm from the fin's +x face: a 0.3 mm growth per side must collide.
        boxes.push(([0.5, -4.0, BLOCK_TOP], [2.5, 4.0, FIN_TOP]));
    }
    lattice_stl(&xs, &ys, &zs, &boxes)
}

// ------------------------------------------------------------------ document helpers

struct Doc {
    path: PathBuf,
}

fn import(s: &Scratch, name: &str, with_wall: bool) -> Doc {
    let source = s.path(&format!("{name}.stl"));
    fs::write(&source, lattice(with_wall)).unwrap();
    let path = s.path(name);
    ok(run(&[
        "model",
        "import",
        "--source",
        source.to_str().unwrap(),
        "--document",
        path.to_str().unwrap(),
        "--stl-unit-mm",
        "1",
    ]));
    Doc { path }
}

impl Doc {
    fn arg(&self) -> &str {
        self.path.to_str().unwrap()
    }
    fn select(&self, s: &Scratch, name: &str, lo: [f64; 3], hi: [f64; 3]) -> Value {
        let request = s.write(
            name,
            &json!({"schema":"3dp/model-selection-request/1","model":head(&self.path),
                    "query":{"kind":"bounds","frame":"world","lo_mm":lo,"hi_mm":hi,"rule":"all_corners"}}),
        );
        ok(run(&[
            "model",
            "select",
            "--document",
            self.arg(),
            "--request",
            request.to_str().unwrap(),
        ]))["selection"]
            .clone()
    }
    fn feature(&self, s: &Scratch, name: &str, selection: &Value, protect: bool) {
        let request = s.write(
            &format!("feature-{name}.json"),
            &json!({"schema":"3dp/model-feature-request/1","expected_parent":head(&self.path),
                    "declaration":{"name":name,"selections":[selection["id"]],"protect":protect}}),
        );
        ok(run(&[
            "model",
            "feature",
            "--document",
            self.arg(),
            "--request",
            request.to_str().unwrap(),
        ]));
    }
    fn edit(&self, s: &Scratch, name: &str, request: &Value) -> (i32, Value, String) {
        let path = s.write(name, request);
        run(&[
            "model",
            "edit",
            "--document",
            self.arg(),
            "--request",
            path.to_str().unwrap(),
        ])
    }
    fn positions(&self, model: &Value) -> Vec<[f64; 3]> {
        let record: Value = serde_json::from_slice(
            &fs::read(
                self.path
                    .join("revisions")
                    .join(model["revision"].as_str().unwrap())
                    .join("record.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let reference = &record["meshes"][0]["positions"];
        assert_eq!(reference["component_type"], "f64");
        let bytes = fs::read(self.path.join(reference["path"].as_str().unwrap())).unwrap();
        bytes
            .chunks_exact(24)
            .map(|row| {
                [0, 1, 2].map(|a| f64::from_le_bytes(row[a * 8..a * 8 + 8].try_into().unwrap()))
            })
            .collect()
    }
}

fn checks() -> Value {
    json!({"checks":["degenerate_faces","duplicate_faces","boundary_edges","nonmanifold_edges",
                     "nonmanifold_vertices","winding_coherence","shell_orientation","intersections"],
           "options":{"scope":"world","intersections":{"scope":"all_objects"}}})
}

fn params(min_wall: f64, max_displacement: f64) -> Value {
    json!({"min_wall_mm":min_wall,"max_displacement_mm":max_displacement,"falloff_mm":1.0,
           "tolerance_mm":0.01,"opposite_max_angle_deg":30.0,"smoothing_iterations":2,
           "max_passes":3})
}

fn inflate_request(id: &str, parent: &Value, selection: Value, parameters: Value) -> Value {
    json!({"schema":"3dp/model-edit-request/1","request_id":id,"expected_parent":parent,
           "operations":[{"id":"grow","selection":selection,
                          "edit":{"kind":"inflate","parameters":parameters}}],
           "require":checks()})
}

fn fin_selection(doc: &Doc, s: &Scratch) -> Value {
    doc.select(
        s,
        "select-fin.json",
        [-FIN_HALF - 1e-6, -4.0 - 1e-6, BLOCK_TOP - 1e-6],
        [FIN_HALF + 1e-6, 4.0 + 1e-6, FIN_TOP + 1e-6],
    )
}
fn block_selection(doc: &Doc, s: &Scratch) -> Value {
    doc.select(
        s,
        "select-block.json",
        [-6.0 - 1e-6, -5.0 - 1e-6, -1e-6],
        [6.0 + 1e-6, 5.0 + 1e-6, BLOCK_TOP + 1e-6],
    )
}

fn is_fin_interior(p: [f64; 3]) -> bool {
    p[0].abs() <= FIN_HALF + 1e-6 && p[2] > BLOCK_TOP + 1e-6
}

/// Every position that is not a fin vertex above the block is bit-identical; returns the
/// count of changed positions.
fn assert_outside_fin_exact(before: &[[f64; 3]], after: &[[f64; 3]]) -> usize {
    assert_eq!(before.len(), after.len());
    let mut changed = 0;
    for (b, a) in before.iter().zip(after) {
        let same = b.iter().zip(a).all(|(x, y)| x.to_bits() == y.to_bits());
        if !same {
            assert!(is_fin_interior(*b), "unselected position moved: {b:?} -> {a:?}");
            changed += 1;
        }
    }
    changed
}

/// Analytic wall of the fin at a core lattice station (|y| <= 3, 5 <= z <= 13): the
/// distance between the +x and -x surface vertices that started at x = +-0.3.
fn core_walls(before: &[[f64; 3]], after: &[[f64; 3]]) -> Vec<f64> {
    let mut plus = std::collections::BTreeMap::new();
    let mut minus = std::collections::BTreeMap::new();
    for (b, a) in before.iter().zip(after) {
        let core = b[1].abs() <= 3.0 + 1e-9 && b[2] >= 5.0 - 1e-9 && b[2] <= 13.0 + 1e-9;
        if !core {
            continue;
        }
        let station = ((b[1] * 2.0).round() as i64, (b[2] * 2.0).round() as i64);
        if (b[0] - FIN_HALF).abs() < 1e-6 {
            plus.insert(station, a[0]);
        } else if (b[0] + FIN_HALF).abs() < 1e-6 {
            minus.insert(station, a[0]);
        }
    }
    assert_eq!(plus.len(), 13 * 17, "core stations on the +x side");
    assert_eq!(plus.len(), minus.len());
    plus.iter().map(|(k, xp)| xp - minus[k]).collect()
}

fn stored(selection: &Value) -> Value {
    json!({"kind":"stored","selection":selection})
}

// ------------------------------------------------------------------ tests

#[test]
fn analytic_fin_reaches_the_target_wall_and_the_block_stays_exact() {
    let s = Scratch::new();
    let doc = import(&s, "fin", false);
    let block = block_selection(&doc, &s);
    doc.feature(&s, "block", &block, true);
    let parent = head(&doc.path);
    let fin = fin_selection(&doc, &s);
    let before = doc.positions(&parent);
    // Before: every core station is the literal 0.6 mm fin.
    let walls = core_walls(&before, &before);
    assert!(walls.iter().all(|w| (w - 0.6).abs() < 1e-6), "{walls:?}");

    let request = inflate_request("fin-to-1p2", &parent, stored(&fin), params(1.2, 0.5));
    let body = ok(doc.edit(&s, "inflate.json", &request));
    let child = binding(&body["model"]);
    assert_ne!(child["revision"], parent["revision"]);
    let effect = &body["edit"]["effects"]["operations"][0];
    let report = &effect["inflate"];
    assert_eq!(effect["effect"]["operation"], "inflate", "{body}");
    assert_eq!(report["min_wall_mm"], 1.2);
    // Kernel's own before/after on the same sample set.
    let core_before = report["core_before"]["min_mm"].as_f64().unwrap();
    let core_after = report["core_after"]["min_mm"].as_f64().unwrap();
    assert!((core_before - 0.6).abs() < 1e-6, "{report}");
    assert!(core_after >= 1.2 - 0.01, "{report}");
    assert_eq!(report["core_after"]["below_min_wall"], 0);
    let travel = report["max_world_displacement_mm"].as_f64().unwrap();
    assert!(travel <= 0.5 + 1e-9 && travel > 0.29, "{report}");
    // All eight checks completed with zero findings on the published candidate.
    let checks = &body["edit"]["effects"]["checks"];
    assert_eq!(checks["checks"].as_array().unwrap().len(), 8, "{body}");
    assert_eq!(checks["all_clear"], true, "{body}");

    // Independent analytic measurement from the stored positions.
    let after = doc.positions(&child);
    let walls = core_walls(&before, &after);
    for w in &walls {
        assert!((w - 1.2).abs() < 1e-6, "core wall {w} is not 1.2 mm: {walls:?}");
    }
    let changed = assert_outside_fin_exact(&before, &after);
    assert!(changed > 0);
    // Protected block still declared and carried byte-exact.
    let features = ok(run(&["model", "feature", "--document", doc.arg()]));
    let names: Vec<_> = features["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"block".to_string()), "{features}");

    // Replay returns the recorded publication; undo restores the parent bytes.
    let replay = ok(doc.edit(&s, "inflate.json", &request));
    assert_eq!(binding(&replay["model"]), child);
    let undo = s.write(
        "undo.json",
        &json!({"schema":"3dp/model-undo-request/1","request_id":"undo-1","expected_parent":child}),
    );
    let undone = ok(run(&[
        "model",
        "undo",
        "--document",
        doc.arg(),
        "--request",
        undo.to_str().unwrap(),
    ]));
    let restored = doc.positions(&binding(&undone["model"]));
    assert_eq!(restored.len(), before.len());
    assert!(
        restored
            .iter()
            .zip(&before)
            .all(|(a, b)| a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()))
    );
}

#[test]
fn growth_into_a_neighbouring_wall_refuses_on_the_intersection_check() {
    let s = Scratch::new();
    let doc = import(&s, "fin-wall", true);
    let parent = head(&doc.path);
    let fin = fin_selection(&doc, &s);
    let request = inflate_request("collide", &parent, stored(&fin), params(1.2, 0.5));
    let body = refused(doc.edit(&s, "collide.json", &request), 1, "edit_postcondition_failed");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("Intersections"), "{body}");
    assert_eq!(head(&doc.path), parent, "nothing was published");

    // Planted control: the identical request without the neighbouring wall publishes.
    let control = import(&s, "fin-control", false);
    let control_parent = head(&control.path);
    let control_fin = fin_selection(&control, &s);
    ok(control.edit(
        &s,
        "control.json",
        &inflate_request("control", &control_parent, stored(&control_fin), params(1.2, 0.5)),
    ));
}

#[test]
fn protected_feature_needs_an_explicit_permit_and_records_its_travel() {
    let s = Scratch::new();
    let doc = import(&s, "fin-protected", false);
    let block = block_selection(&doc, &s);
    doc.feature(&s, "block", &block, true);
    let fin = fin_selection(&doc, &s);
    doc.feature(&s, "fin", &fin, true);
    let parent = head(&doc.path);
    let selection = json!({"kind":"feature","name":"fin"});

    // Without permission the protected fin cannot be selected.
    let denied = inflate_request("no-permit", &parent, selection.clone(), params(1.2, 0.5));
    refused(doc.edit(&s, "denied.json", &denied), 1, "edit_protected_overlap");
    assert_eq!(head(&doc.path), parent);

    // A permit for a feature that is not protected is invalid.
    let mut bad = params(1.2, 0.5);
    bad["permit"] = json!([{"feature":"missing","max_displacement_mm":0.4}]);
    refused(
        doc.edit(&s, "bad.json", &inflate_request("bad", &parent, selection.clone(), bad)),
        2,
        "edit_feature_missing",
    );

    // The block remains protected; permitting only the fin publishes.
    let mut permitted = params(1.2, 0.5);
    permitted["permit"] = json!([{"feature":"fin","max_displacement_mm":0.4}]);
    let request = inflate_request("permit", &parent, selection, permitted);
    let body = ok(doc.edit(&s, "permit.json", &request));
    let report = &body["edit"]["effects"]["operations"][0]["inflate"];
    let permit = &report["permitted"][0];
    assert_eq!(permit["feature"], "fin");
    assert_eq!(permit["declared_max_displacement_mm"], 0.4);
    let travel = permit["measured_max_displacement_mm"].as_f64().unwrap();
    assert!(travel > 0.29 && travel <= 0.4 + 1e-9, "{report}");
    // The request itself (with the permit) is the recorded canonical request.
    let child = binding(&body["model"]);
    let before = doc.positions(&parent);
    let after = doc.positions(&child);
    assert!(assert_outside_fin_exact(&before, &after) > 0);
    // Both features are still declared protected on the child.
    let features = ok(run(&["model", "feature", "--document", doc.arg()]));
    for f in features["features"].as_array().unwrap() {
        assert_eq!(f["protect"], true, "{f}");
    }
}

#[test]
fn a_displacement_cap_below_the_need_refuses_with_the_measured_shortfall() {
    let s = Scratch::new();
    let doc = import(&s, "fin-capped", false);
    let parent = head(&doc.path);
    let fin = fin_selection(&doc, &s);
    let request = inflate_request("capped", &parent, stored(&fin), params(1.2, 0.2));
    let body = refused(doc.edit(&s, "capped.json", &request), 1, "edit_thickness_shortfall");
    let message = body["error"]["message"].as_str().unwrap();
    // A flat core station reaches at most 0.6 + 2 x 0.2 = 1.0 mm, so the measured shortfall
    // is at least 0.2 mm, and the cap is named.
    let shortfall: f64 = message
        .split("(shortfall ")
        .nth(1)
        .and_then(|rest| rest.split(" mm").next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no measured shortfall in {message}"));
    assert!(shortfall >= 0.2 - 1e-4 && shortfall <= 0.6, "{message}");
    assert!(message.contains("reached their displacement cap 0.2 mm"), "{message}");
    assert_eq!(head(&doc.path), parent);

    // Nothing thinner than the declared wall: refused as no change.
    let thin_enough = inflate_request("nothing", &parent, stored(&fin), params(0.5, 0.2));
    refused(doc.edit(&s, "nothing.json", &thin_enough), 1, "edit_no_change");
}

#[test]
fn min_wall_binds_to_hash_checked_profile_perimeter_widths() {
    let s = Scratch::new();
    let profile = s.path("process.json");
    fs::write(
        &profile,
        br#"{"outer_wall_line_width":"0.42","inner_wall_line_width":"0.45"}"#,
    )
    .unwrap();
    let sha = {
        use sha2::{Digest, Sha256};
        Sha256::digest(fs::read(&profile).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let doc = import(&s, "fin-profile", false);
    let parent = head(&doc.path);
    let fin = fin_selection(&doc, &s);
    let source = |sha: &str| {
        json!({"path":profile,"sha256":sha,
               "pointers":["/outer_wall_line_width","/inner_wall_line_width"]})
    };
    let mut wrong_sum = params(0.9, 0.5);
    wrong_sum["min_wall_source"] = source(&sha);
    refused(
        doc.edit(&s, "sum.json", &inflate_request("sum", &parent, stored(&fin), wrong_sum)),
        2,
        "edit_invalid",
    );
    let mut stale = params(0.87, 0.5);
    stale["min_wall_source"] = source(&"0".repeat(64));
    refused(
        doc.edit(&s, "stale.json", &inflate_request("stale", &parent, stored(&fin), stale)),
        5,
        "edit_profile_conflict",
    );
    let mut bound = params(0.87, 0.5);
    bound["min_wall_source"] = source(&sha);
    let body = ok(doc.edit(&s, "bound.json", &inflate_request("bound", &parent, stored(&fin), bound)));
    let report = &body["edit"]["effects"]["operations"][0]["inflate"];
    assert_eq!(report["min_wall_source"]["sha256"], sha);
    assert!((report["min_wall_source"]["sum_mm"].as_f64().unwrap() - 0.87).abs() < 1e-12);
    let after = doc.positions(&binding(&body["model"]));
    let walls = core_walls(&doc.positions(&parent), &after);
    assert!(walls.iter().all(|w| (w - 0.87).abs() < 1e-6), "{walls:?}");
}

fn blender_smooth() -> Value {
    json!({"script":"adapter_region_smooth","mode":"window",
           "args":{"iterations":2,"max_displacement_mm":0.3,"pin_boundary":true}})
}

fn adapter_attempts(doc: &Doc) -> usize {
    fs::read_dir(doc.path.join("adapter-attempts")).map_or(0, |d| d.count())
}

/// A permit is inflate's alone. A batch that pairs an inflate (carrying a permit for the
/// protected fin) with a Blender operation is refused as a whole, in either order, before
/// Blender starts; a Blender window over the fin stays refused even on the very document and
/// feature that an inflate permit has just been shown to reshape.
#[test]
fn a_permit_is_inflate_only_mixed_batches_and_blender_windows_keep_protection() {
    let s = Scratch::new();
    let doc = import(&s, "fin-mixed", false);
    let fin = fin_selection(&doc, &s);
    doc.feature(&s, "fin", &fin, true);
    let parent = head(&doc.path);
    let feature_fin = json!({"kind":"feature","name":"fin"});
    let mut permitted = params(1.2, 0.5);
    permitted["permit"] = json!([{"feature":"fin","max_displacement_mm":0.4}]);
    let inflate_op = json!({"id":"grow","selection":feature_fin,
                            "edit":{"kind":"inflate","parameters":permitted}});
    let blender_op = json!({"id":"smooth","selection":feature_fin,
                            "edit":{"kind":"blender","parameters":blender_smooth()}});
    let batch = |id: &str, operations: Value| {
        json!({"schema":"3dp/model-edit-request/1","request_id":id,"expected_parent":parent,
               "operations":operations,"require":checks()})
    };

    // Mixed batches, both orders: one edit_invalid refusal at the batch, nothing published,
    // and no adapter attempt directory (Blender never started).
    for (name, operations) in [
        ("inflate-then-blender", json!([inflate_op, blender_op])),
        ("blender-then-inflate", json!([blender_op, inflate_op])),
    ] {
        let body = refused(
            doc.edit(&s, &format!("{name}.json"), &batch(name, operations)),
            2,
            "edit_invalid",
        );
        assert_eq!(body["error"]["field"], "operations", "{body}");
        assert_eq!(head(&doc.path), parent, "{name} published");
        assert_eq!(adapter_attempts(&doc), 0, "{name} started an adapter attempt");
    }

    // A Blender window over the protected fin, alone: refused before Blender runs.
    let window = batch("blender-window", json!([blender_op]));
    refused(doc.edit(&s, "window.json", &window), 2, "blender_adapter_window_protected");
    assert_eq!(adapter_attempts(&doc), 0);
    // Blender parameters have no permit: one is refused as an unknown field, not honoured.
    let mut smuggled = blender_smooth();
    smuggled["permit"] = json!([{"feature":"fin","max_displacement_mm":0.4}]);
    let smuggled_op = json!({"id":"smooth","selection":feature_fin,
                             "edit":{"kind":"blender","parameters":smuggled}});
    let body = refused(
        doc.edit(&s, "smuggled.json", &batch("smuggled", json!([smuggled_op]))),
        2,
        "invalid_model_request",
    );
    assert!(body["error"]["message"].as_str().unwrap().contains("unknown field `permit`"), "{body}");
    assert_eq!(adapter_attempts(&doc), 0);
    assert_eq!(head(&doc.path), parent);

    // Positive control: the same permit, in an inflate-only batch, reshapes the fin.
    let body = ok(doc.edit(&s, "inflate-only.json", &batch("inflate-only", json!([inflate_op]))));
    assert_eq!(body["edit"]["effects"]["operations"][0]["inflate"]["permitted"][0]["feature"], "fin");
    let child = binding(&body["model"]);
    assert_ne!(child, parent);

    // On the child the fin is still protected, and a Blender window over it is still refused.
    let window = json!({"schema":"3dp/model-edit-request/1","request_id":"blender-window-child",
                        "expected_parent":child,"operations":[blender_op],"require":checks()});
    refused(doc.edit(&s, "window-child.json", &window), 2, "blender_adapter_window_protected");
    assert_eq!(adapter_attempts(&doc), 0);
    assert_eq!(head(&doc.path), child);
}
