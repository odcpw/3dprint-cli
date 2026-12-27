use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

fn invoke(arguments: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(arguments)
        .output()
        .unwrap();
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "{} produced non-JSON stdout: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(body["schema"], "3dp/1");
    assert_eq!(body["ok"], output.status.success());
    (output.status.code().unwrap(), body)
}

#[test]
fn engineered_skill_self_tests_keep_their_documented_invocations() {
    for (arguments, command) in [
        (vec!["cad", "self-test"], "cad self-test"),
        (vec!["board", "handoff", "--self-test"], "board handoff"),
        (vec!["doc", "self-test"], "doc self-test"),
        (vec!["qa", "fit", "--self-test"], "qa fit"),
        (vec!["gate", "render", "--self-test"], "gate render"),
    ] {
        let (code, body) = invoke(&arguments);
        assert_eq!(code, 0, "{}: {body}", arguments.join(" "));
        assert_eq!(body["command"], command);
        assert_eq!(body["self_test"]["failed"], serde_json::json!([]));
        assert!(body["self_test"]["checks"].as_u64().unwrap() > 0);
    }
}

#[test]
fn brief_and_qa_skill_examples_run_through_native_cli() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let scratch = std::env::temp_dir().join(format!("3dp-skill-cli-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&scratch).unwrap();
    let base = scratch.to_str().unwrap();
    let reference = format!(
        "{}@-Y@photo",
        repo.join("plugin/skills/_shared/examples/docs/assets/front.png")
            .display()
    );
    let (code, body) = invoke(&[
        "brief",
        "init",
        "--name",
        "desk-cable-clip",
        "--intent",
        "A clip under the desk lip that grips a USB-C bundle.",
        "--ref",
        &reference,
        "--base",
        base,
    ]);
    assert_eq!(code, 0, "{body}");
    let brief = scratch.join("desk-cable-clip/brief/brief.md");
    assert!(brief.is_file());
    let (code, body) = invoke(&[
        "brief",
        "validate",
        brief.to_str().unwrap(),
        "--require-artifacts",
        "--strict",
    ]);
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "gates_unmet");
    assert!(
        body["gates_unmet"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "no_unknown_dimensions")
    );

    let measurement = repo.join("plugin/skills/_shared/examples/docs/measurement.json");
    let (code, body) = invoke(&[
        "doc",
        "validate",
        measurement.to_str().unwrap(),
        "--require-artifacts",
    ]);
    assert_eq!(code, 0, "{body}");
    assert_eq!(body["document"], "3dp/measurement/1");
    let (code, body) = invoke(&[
        "qa",
        "fit",
        measurement.to_str().unwrap(),
        "--route",
        "qidi_studio",
    ]);
    assert_eq!(code, 0, "{body}");
    assert!(
        body["proposals"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    fs::remove_dir_all(scratch).unwrap();
}
