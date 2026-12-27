use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, topic: Option<&str>) -> (i32, Value) {
    let mut command = Command::new(binary);
    command.arg("robot-docs");
    if let Some(topic) = topic {
        command.arg(topic);
    }
    let output = command.arg("--json").output().unwrap();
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
fn all_robot_docs_topics_match_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    for topic in [
        None,
        Some("guide"),
        Some("envelope"),
        Some("exit-codes"),
        Some("discovery"),
        Some("errors"),
        Some("safety"),
        Some("determinism"),
        Some("workflows"),
        Some("doctor"),
        Some("exit-code"),
        Some("missing"),
    ] {
        let expected = run(&python, topic);
        let actual = run(rust, topic);
        assert_eq!(actual, expected, "{topic:?}");
    }
}
