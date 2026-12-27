use std::fs;
use std::process::Command;

use serde_json::{Value, json};

fn run(args: &[&str]) -> (i32, Value) {
    let result = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let body: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(body["schema"], "3dp/1");
    assert!(body["ok"].is_boolean());
    assert!(body.get("errors").is_none());
    (result.status.code().unwrap(), body)
}

#[test]
fn capture_cli_exposes_archival_actions_and_one_envelope_on_errors() {
    let (code, caps) = run(&["capabilities", "--json"]);
    assert_eq!(code, 0);
    assert!(
        caps["commands"]
            .as_array()
            .unwrap()
            .contains(&json!("capture"))
    );
    assert!(caps["arguments"]["capture"].is_array());
    let (code, help) = run(&["help", "capture"]);
    assert_eq!(code, 0);
    assert_eq!(help["help"]["verb"], "capture");
    let (code, missing) = run(&["capture", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(missing["error"]["code"], "missing_subcommand");
    let (code, wrong) = run(&["capture", "status", "--wrong-flag"]);
    assert_eq!(code, 2);
    assert!(wrong["error"].is_object());
    assert!(wrong["recovery"].as_array().is_some_and(|x| !x.is_empty()));
    let (code, root_missing) = run(&["capture", "status"]);
    assert_eq!(code, 2);
    assert_eq!(root_missing["error"]["code"], "missing_input");
}

#[test]
fn capture_cli_prepares_exact_input_and_reads_native_status() {
    let temp = std::env::temp_dir().join(format!("3dp-capture-cli-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp).unwrap();
    let root = temp.join("archive");
    let gcode = temp.join("part.gcode");
    fs::write(&gcode, b"G1 X10\n").unwrap();
    let context = temp.join("context.json");
    fs::write(
        &context,
        json!({"schema": "3dp/capture-context/1", "project": "useful part",
        "specimens": [{"id": "part"}]})
        .to_string(),
    )
    .unwrap();
    let (code, prepared) = run(&[
        "capture",
        "prepare",
        gcode.to_str().unwrap(),
        "--root",
        root.to_str().unwrap(),
        "--context",
        context.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(prepared["capture"]["schema"], "3dp/capture-input/1");
    let (code, status) = run(&["capture", "status", "--root", root.to_str().unwrap()]);
    assert_eq!(code, 0);
    assert_eq!(status["capture"]["runs"], json!([]));
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn capture_prepare_rejects_support_identity_changed_after_prediction() {
    let temp = std::env::temp_dir().join(format!("3dp-capture-support-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp).unwrap();
    let root = temp.join("archive");
    let gcode = temp.join("part.gcode");
    fs::write(&gcode, b"G1 X10\n").unwrap();
    let prediction = temp.join("simulation.json");
    fs::write(
        &prediction,
        json!({"gcode":{"sha256":threedp_rs::capture::store::sha(&gcode).unwrap()},
            "analysis":{"sacrificial_support_objects":["pin-supports"]},
            "context":{"sacrificial_support_objects":["pin-supports"]}})
        .to_string(),
    )
    .unwrap();
    let context = temp.join("context.json");
    fs::write(
        &context,
        json!({"schema":"3dp/capture-context/1","project":"pin test",
            "specimens":[{"id":"part"}],"sacrificial_support_objects":["other-support"]})
        .to_string(),
    )
    .unwrap();
    let args = [
        "capture",
        "prepare",
        gcode.to_str().unwrap(),
        "--root",
        root.to_str().unwrap(),
        "--context",
        context.to_str().unwrap(),
        "--prediction",
        prediction.to_str().unwrap(),
        "--json",
    ];
    let (code, rejected) = run(&args);
    assert_eq!(code, 5);
    assert_eq!(rejected["error"]["code"], "prediction_context_mismatch");
    fs::write(
        &context,
        json!({"schema":"3dp/capture-context/1","project":"pin test",
            "specimens":[{"id":"part"}]})
        .to_string(),
    )
    .unwrap();
    let (code, accepted) = run(&args);
    assert_eq!(code, 0);
    assert!(accepted["capture"]["prediction_before_print"]["sha256"].is_string());
    fs::remove_dir_all(temp).unwrap();
}
