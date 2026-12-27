#![cfg(target_os = "linux")]

#[path = "fixtures/gate_profiles.rs"]
mod gate_profiles;

use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;
use threedp_rs::{evidence, foundation, readiness};

#[test]
fn artwork_native_markers_require_selection_without_changing_legacy_standalone() {
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!("3dp-native-selection-{}", uuid::Uuid::new_v4()));
    let attempts = root.join("artwork/attempts");
    let make_gcode = |folder: &str, name: &str| {
        let attempt = attempts.join(folder);
        fs::create_dir_all(&attempt).unwrap();
        let gcode = attempt.join(name);
        fs::write(&gcode, b"G90\n").unwrap();
        gcode
    };

    let legacy = make_gcode("0001-legacy-slice", "plate.gcode");
    let standalone = readiness::selection_check(&legacy, true);
    assert_eq!(standalone["state"], "pass", "{standalone}");
    assert_eq!(
        standalone["detail"],
        "Standalone G-code; gate binds its exact hash"
    );

    // No summary: a package entry alone still routes through artwork selection.
    let packaged = make_gcode("0002-artwork", "plate.gcode");
    fs::write(
        packaged.parent().unwrap().join("native-package.json"),
        b"{}",
    )
    .unwrap();
    let unselected = readiness::selection_check(&packaged, true);
    assert_eq!(unselected["state"], "unmeasured", "{unselected}");
    assert!(
        unselected["detail"]
            .as_str()
            .unwrap()
            .contains("slice-select")
    );
    assert_eq!(
        readiness::selection_check(&packaged, false)["state"],
        "pass"
    );

    // A native filename under a native attempt must remain classified even
    // when both publisher documents are missing.
    let missing_manifest = make_gcode("0003-slice-native", "native.gcode");
    let unselected = readiness::selection_check(&missing_manifest, true);
    assert_eq!(unselected["state"], "unmeasured", "{unselected}");
    assert_eq!(
        readiness::selection_check(&missing_manifest, false)["state"],
        "pass"
    );

    // `Path::exists()` would miss this dangling symlink and grant standalone.
    let broken = make_gcode("0004-artwork", "plate.gcode");
    symlink(
        "missing.json",
        broken.parent().unwrap().join("native-package.json"),
    )
    .unwrap();
    let unselected = readiness::selection_check(&broken, true);
    assert_eq!(unselected["state"], "unmeasured", "{unselected}");

    let outside = root.join("other/plate.gcode");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(&outside, b"G90\n").unwrap();
    fs::write(outside.parent().unwrap().join("native-package.json"), b"{}").unwrap();
    assert_eq!(readiness::selection_check(&outside, true)["state"], "stale");
    fs::remove_dir_all(root).unwrap();
}

fn binary() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_threedp-rs"))
}

fn run(executable: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(executable).args(args).output().unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        output.status.code().unwrap(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

#[test]
fn retained_slice_readiness_comparison_and_selection() {
    let root = std::env::temp_dir().join(format!("3dp-rs-readiness-{}", uuid::Uuid::new_v4()));
    let directory = root.join("project/print/0001-base");
    fs::create_dir_all(&directory).unwrap();
    let executable = root.join("threedp-rs");
    fs::copy(binary(), &executable).unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mesh = directory.join("part.stl");
    let gcode = directory.join("plate_1.gcode");
    fs::write(&mesh, b"controlled mesh").unwrap();
    fs::write(&gcode, "G90\nM83\nT0\nG92 E0\n; support_top_z_distance = 0.2\n; CHANGE_LAYER\n; LAYER_HEIGHT: 0.2\n; LINE_WIDTH: 0.4\n; FEATURE: Outer wall\nG1 X0 Y0 Z0.2\nG1 X2 Y0 E.1\n; CHANGE_LAYER\n; LAYER_HEIGHT: 0.2\n; LINE_WIDTH: 0.4\n; FEATURE: Outer wall\nG1 X0 Y0 Z0.4\nG1 X2 Y0 E.1\n").unwrap();
    let coverage = foundation::audit(
        &gcode,
        &executable,
        &repo.join("profiles/thresholds-default.toml"),
    )
    .unwrap();
    evidence::write_json(&directory.join("support-coverage.json"), &coverage).unwrap();
    let mut summary: Value = serde_json::from_slice(
        &fs::read(repo.join("plugin/skills/_shared/examples/docs/slice-bundle.json")).unwrap(),
    )
    .unwrap();
    summary["gcode"] = json!(evidence::artifact(&gcode).unwrap());
    summary["source_model"] = json!(evidence::artifact(&mesh).unwrap());
    gate_profiles::attach(&directory, &mut summary, false);
    summary["grams"] = json!(1.0);
    summary["time_s"] = json!(30.0);
    summary["time_basis"] = json!("model_only");
    evidence::write_json(&directory.join("summary.json"), &summary).unwrap();
    let original_record = json!({
        "ok":true,
        "input_profiles":summary["input_profiles"],
        "summary":evidence::artifact(&directory.join("summary.json")).unwrap(),
        "support_coverage":evidence::artifact(&directory.join("support-coverage.json")).unwrap(),
        "time_basis":"model_only",
        "gates":[{"id":"fixture_slicer_checks","ok":true}]
    });
    evidence::write_json(&directory.join("slice-record.json"), &original_record).unwrap();

    let (code, current) = run(
        &executable,
        &["assess", "slice", directory.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{current}");
    assert_eq!(current["state"], "pass");
    assert!(
        current["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["ok"] == true)
    );
    assert_eq!(
        current["gcode"]["sha256"],
        evidence::digest(&gcode).unwrap()
    );

    let (code, same) = run(
        &executable,
        &[
            "compare",
            directory.to_str().unwrap(),
            directory.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{same}");
    assert_eq!(same["time_comparable"], true);
    assert_eq!(same["time_delta_s"], 0.0);
    assert_eq!(same["same_model"], true);

    let later = root.join("project/print/0002-next");
    fs::create_dir_all(&later).unwrap();
    for name in [
        "part.stl",
        "plate_1.gcode",
        "support-coverage.json",
        "summary.json",
        "slice-record.json",
    ] {
        fs::copy(directory.join(name), later.join(name)).unwrap();
    }
    let mut later_summary: Value =
        serde_json::from_slice(&fs::read(later.join("summary.json")).unwrap()).unwrap();
    gate_profiles::attach(&later, &mut later_summary, false);
    later_summary["time_basis"] = json!("total_estimated");
    later_summary["time_s"] = json!(35.0);
    later_summary["gcode"] = json!(evidence::artifact(&later.join("plate_1.gcode")).unwrap());
    later_summary["source_model"] = json!(evidence::artifact(&later.join("part.stl")).unwrap());
    fs::write(
        later.join("summary.json"),
        serde_json::to_vec(&later_summary).unwrap(),
    )
    .unwrap();
    let mut later_record: Value =
        serde_json::from_slice(&fs::read(later.join("slice-record.json")).unwrap()).unwrap();
    later_record["time_basis"] = json!("total_estimated");
    later_record["summary"] = json!(evidence::artifact(&later.join("summary.json")).unwrap());
    later_record["support_coverage"] =
        json!(evidence::artifact(&later.join("support-coverage.json")).unwrap());
    fs::write(
        later.join("slice-record.json"),
        serde_json::to_vec(&later_record).unwrap(),
    )
    .unwrap();
    let (code, comparison) = run(
        &executable,
        &[
            "compare",
            directory.to_str().unwrap(),
            later.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{comparison}");
    assert_eq!(comparison["time_comparable"], false);
    assert_eq!(comparison["time_delta_s"], Value::Null);

    let (code, selected) = run(
        &executable,
        &[
            "slice-select",
            gcode.to_str().unwrap(),
            "--reason",
            "Reviewed fixture",
            "--expected-selection",
            "none",
        ],
    );
    assert_eq!(code, 0, "{selected}");
    assert_eq!(selected["selected"]["schema"], "3dp/slice-selection/2");
    assert!(root.join("project/print/selections/000001.json").is_file());

    // A peer changing the choice requires a fresh review of the current record.
    let (code, conflict) = run(
        &executable,
        &[
            "slice-select",
            gcode.to_str().unwrap(),
            "--reason",
            "Stale choice",
            "--expected-selection",
            "none",
        ],
    );
    assert_eq!(code, 5, "{conflict}");
    assert_eq!(conflict["error"]["code"], "selection_conflict");
    assert!(!root.join("project/print/selections/000002.json").exists());
    let (code, selected_again) = run(
        &executable,
        &[
            "slice-select",
            gcode.to_str().unwrap(),
            "--reason",
            "Reviewed current choice",
            "--expected-selection",
            selected["selection"]["sha256"].as_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{selected_again}");
    assert_eq!(
        selected_again["selected"]["previous_selection_sha256"],
        selected["selection"]["sha256"]
    );
    let (code, assessment) = run(
        &executable,
        &["assess", "slice", directory.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{assessment}");
    assert_eq!(
        assessment["selection_state"]["expected_selection"],
        selected_again["selection"]["sha256"]
    );

    // Existing version-one records remain readable; the next write is version two.
    let legacy_path = root.join("project/print/selections/000003.json");
    let mut legacy = selected["selected"].clone();
    legacy["schema"] = json!("3dp/slice-selection/1");
    evidence::write_json(&legacy_path, &legacy).unwrap();
    let legacy_hash = evidence::digest(&legacy_path).unwrap();
    let (code, assessment) = run(
        &executable,
        &["assess", "slice", directory.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{assessment}");
    assert_eq!(
        assessment["selection_state"]["expected_selection"],
        legacy_hash
    );
    assert_eq!(
        assessment["selection_state"]["selected"]["schema"],
        "3dp/slice-selection/1"
    );
    // Run the actual bound executable: calling the library here would compare
    // its checker identity with this test binary rather than the recorded CLI.
    let (code, triaged) = run(
        &executable,
        &[
            "triage",
            "--project",
            root.join("project").to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{triaged}");
    assert!(
        triaged["workspaces"][0]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "selected_slice" && c["state"] == "pass"),
        "{triaged}"
    );
    let (code, selected_current) = run(
        &executable,
        &[
            "slice-select",
            gcode.to_str().unwrap(),
            "--reason",
            "Reviewed legacy selection",
            "--expected-selection",
            &legacy_hash,
        ],
    );
    assert_eq!(code, 0, "{selected_current}");
    assert_eq!(
        selected_current["selected"]["schema"],
        "3dp/slice-selection/2"
    );
    assert_eq!(
        selected_current["selected"]["previous_selection_sha256"],
        legacy_hash
    );

    // Crossing the six-digit filename boundary must not make triage pick an
    // older, different attempt. The append chain still binds every predecessor.
    let mut older_choice = selected_current["selected"].clone();
    older_choice["previous_selection_sha256"] = selected_current["selection"]["sha256"].clone();
    for (key, name) in [
        ("gcode", "plate_1.gcode"),
        ("summary", "summary.json"),
        ("record", "slice-record.json"),
    ] {
        older_choice[key] = json!(evidence::artifact(&later.join(name)).unwrap());
    }
    let older_record = root.join("project/print/selections/999999.json");
    evidence::write_json(&older_record, &older_choice).unwrap();
    let mut numeric_latest = selected_current["selected"].clone();
    numeric_latest["previous_selection_sha256"] = json!(evidence::digest(&older_record).unwrap());
    let latest_record = root.join("project/print/selections/1000000.json");
    evidence::write_json(&latest_record, &numeric_latest).unwrap();
    let current_hash = evidence::digest(&latest_record).unwrap();
    // A later failed attempt with no output must not hide the explicit choice.
    fs::create_dir(root.join("project/print/0003-failed")).unwrap();
    let (code, triaged) = run(
        &executable,
        &[
            "triage",
            "--project",
            root.join("project").to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{triaged}");
    assert_eq!(
        triaged["workspaces"][0]["current_attempt"]["gcode"]["path"],
        gcode.to_str().unwrap()
    );
    assert!(
        triaged["workspaces"][0]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "selected_slice" && c["state"] == "pass"),
        "{triaged}"
    );

    let profile = directory.join("process-1.json");
    let reviewed = fs::read(&profile).unwrap();
    fs::write(&profile, "{}").unwrap();
    let (code, changed) = run(
        &executable,
        &["assess", "slice", directory.to_str().unwrap()],
    );
    assert_ne!(code, 0, "{changed}");
    fs::write(&profile, reviewed).unwrap();

    let mut failed = original_record.clone();
    failed["gates"][0]["ok"] = json!(false);
    fs::write(
        directory.join("slice-record.json"),
        serde_json::to_vec(&failed).unwrap(),
    )
    .unwrap();
    let (code, blocked) = run(
        &executable,
        &["assess", "slice", directory.to_str().unwrap()],
    );
    assert_eq!(code, 1, "{blocked}");
    assert_eq!(blocked["state"], "blocked");
    assert!(
        blocked["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "slice_checks" && row["state"] == "fail")
    );
    let (code, refused) = run(
        &executable,
        &[
            "slice-select",
            gcode.to_str().unwrap(),
            "--reason",
            "Failed gate",
            "--expected-selection",
            &current_hash,
        ],
    );
    assert_eq!(code, 1, "{refused}");
    assert!(refused["error"].is_object());

    fs::write(
        directory.join("slice-record.json"),
        serde_json::to_vec(&original_record).unwrap(),
    )
    .unwrap();
    fs::write(directory.join("part.stl"), b"changed mesh").unwrap();
    let (code, changed) = run(
        &executable,
        &["assess", "slice", directory.to_str().unwrap()],
    );
    assert_eq!(code, 1, "{changed}");
    assert_eq!(changed["state"], "blocked");
    fs::remove_dir_all(root).unwrap();
}
