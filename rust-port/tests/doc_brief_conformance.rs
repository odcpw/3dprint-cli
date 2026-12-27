use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, path: &Path, flags: &[&str]) -> (i32, Value) {
    let output = Command::new(binary)
        .arg("doc")
        .arg("validate")
        .arg(path)
        .args(flags)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut value: Value = serde_json::from_slice(&output.stdout).unwrap();
    value.as_object_mut().unwrap().remove("meta");
    (output.status.code().unwrap(), value)
}

#[test]
fn brief_example_and_gates_match_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let python = repo.join("3dp");
    let dir = std::env::temp_dir().join(format!("3dp-rs-brief-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("brief.json");
    let mut brief: Value =
        serde_json::from_str(include_str!("../assets/doc_examples/brief.json")).unwrap();
    for flags in [vec![], vec!["--strict"]] {
        fs::write(&path, serde_json::to_vec(&brief).unwrap()).unwrap();
        let expected = run(&python, &path, &flags);
        let actual = run(rust, &path, &flags);
        assert_eq!(actual, expected);
    }
    brief["interfaces"][0]["dims"]["board_x"]["confidence"] = json!("unknown");
    brief["interfaces"][0]["dims"]["board_x"]["value"] = Value::Null;
    fs::write(&path, serde_json::to_vec(&brief).unwrap()).unwrap();
    let expected = run(&python, &path, &[]);
    let actual = run(rust, &path, &[]);
    assert_eq!(actual, expected);
    brief["interfaces"][0]["dims"]["board_x"]["value"] = json!(85);
    fs::write(&path, serde_json::to_vec(&brief).unwrap()).unwrap();
    let expected = run(&python, &path, &[]);
    let actual = run(rust, &path, &[]);
    assert_eq!(actual.0, expected.0);
    assert_eq!(actual.1["error"]["code"], expected.1["error"]["code"]);
    assert_eq!(actual.1["error"]["field"], expected.1["error"]["field"]);
    fs::remove_dir_all(&dir).unwrap();
}
