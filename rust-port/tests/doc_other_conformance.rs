use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, file: &Path, strict: bool) -> (i32, Value) {
    let mut cmd = Command::new(binary);
    cmd.args(["doc", "validate"]).arg(file);
    if strict {
        cmd.arg("--strict");
    }
    let output = cmd.arg("--json").output().unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut result: Value = serde_json::from_slice(&output.stdout).unwrap();
    result.as_object_mut().unwrap().remove("meta");
    (output.status.code().unwrap(), result)
}

#[test]
fn measurement_calibration_and_iteration_match_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let py = repo.join("3dp");
    let rs = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let dir = std::env::temp_dir().join(format!("3dp-rs-doc-other-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    for (name, source) in [
        (
            "measurement",
            include_str!("../assets/doc_examples/measurement.json"),
        ),
        (
            "calibration",
            include_str!("../assets/doc_examples/calibration.json"),
        ),
        (
            "iteration",
            include_str!("../assets/doc_examples/iteration.json"),
        ),
    ] {
        let file = dir.join(format!("{name}.json"));
        let mut value: Value = serde_json::from_str(source).unwrap();
        fs::write(&file, serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(run(&py, &file, false), run(rs, &file, false));
        assert_eq!(run(&py, &file, true), run(rs, &file, true));
        match name {
            "measurement" => value["features"][0]["measured_mm"] = json!([20.14]),
            "calibration" => value["slicer"]["route"] = json!("prusaslicer"),
            _ => value["changes"][0]["to"] = value["changes"][0]["from"].clone(),
        }
        fs::write(&file, serde_json::to_vec(&value).unwrap()).unwrap();
        let expected = run(&py, &file, false);
        let actual = run(rs, &file, false);
        assert_eq!(actual.0, expected.0);
        assert_eq!(actual.1["error"]["code"], expected.1["error"]["code"]);
        assert_eq!(actual.1["error"]["field"], expected.1["error"]["field"]);
    }
    let mut first: Value =
        serde_json::from_str(include_str!("../assets/doc_examples/iteration.json")).unwrap();
    let mut second = first.clone();
    second["seq"] = json!(2);
    second["rule"] = json!("pass");
    second["verdict"] = json!("accept");
    second["changes"] = json!([]);
    let log = dir.join("iterations.jsonl");
    fs::write(&log, format!("{}\n{}\n", first, second)).unwrap();
    assert_eq!(run(&py, &log, false), run(rs, &log, false));
    first["seq"] = json!(4);
    fs::write(&log, format!("{}\n{}\n", first, second)).unwrap();
    let expected = run(&py, &log, false);
    let actual = run(rs, &log, false);
    assert_eq!(actual.0, expected.0);
    assert_eq!(actual.1["error"]["code"], expected.1["error"]["code"]);
    assert_eq!(actual.1["error"]["field"], expected.1["error"]["field"]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn native_document_self_test_exercises_its_contract() {
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let output = Command::new(rust)
        .args(["doc", "self-test", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["self_test"]["failed"], json!([]));
    assert!(result["self_test"]["checks"].as_u64().unwrap() >= 20);
}
