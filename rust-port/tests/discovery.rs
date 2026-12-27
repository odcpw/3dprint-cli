use serde_json::Value;
use std::process::Command;

fn run(args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1700000000")
        .output()
        .unwrap();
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
fn discovery_lists_only_runnable_commands_and_their_actual_flags() {
    let (code, capabilities) = run(&["capabilities", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(capabilities["schema"], "3dp/1");
    assert_eq!(capabilities["command"], "capabilities");
    let names = capabilities["commands"].as_array().unwrap();
    let arguments = capabilities["arguments"].as_object().unwrap();
    assert_eq!(names.len(), arguments.len());
    for name in names {
        assert!(arguments.contains_key(name.as_str().unwrap()));
    }
    assert!(names.contains(&Value::String("doctor".to_owned())));
    assert!(names.contains(&Value::String("fal".to_owned())));
    assert!(!names.contains(&Value::String("generate".to_owned())));
    let (code, help) = run(&["help", "fal"]);
    assert_eq!(code, 0);
    assert_eq!(
        help["help"]["arguments"],
        capabilities["arguments"]["fal"]
    );
    let (code, doctor) = run(&["help", "doctor"]);
    assert_eq!(code, 0);
    assert_eq!(
        doctor["help"]["arguments"],
        capabilities["arguments"]["doctor"]
    );
    let (code, gate) = run(&["gate", "render", "--self-test"]);
    assert_eq!(code, 0);
    assert_eq!(gate["self_test"]["checks"], 9);
    assert_eq!(gate["self_test"]["failed"], serde_json::json!([]));
    let (code, unknown) = run(&["help", "nonexistent"]);
    assert_eq!(code, 2);
    assert_eq!(unknown["error"]["code"], "unknown_verb");
    assert!(!unknown["recovery"].as_array().unwrap().is_empty());

    // A caller can recover from a typo by following read-only help and obtain
    // the same flags as a direct lookup, without executing a command.
    let (code, bad) = run(&["gate", "render", "--not-an-option"]);
    assert_eq!(code, 2);
    let recovery = &bad["recovery"][0]["argv"];
    assert_eq!(&recovery.as_array().unwrap()[1..], &["help", "gate", "render"]);
    let (code, gate) = run(&["help", "gate", "render"]);
    assert_eq!(code, 0);
    assert!(gate["help"]["arguments"].as_array().unwrap().iter().any(|arg| {
        arg["flags"].as_array().unwrap().contains(&Value::from("--rehearsal"))
    }));
    let (code, cad) = run(&["help", "cad", "record"]);
    assert_eq!(code, 0);
    assert!(cad["help"]["arguments"].as_array().unwrap().iter().any(|arg| {
        arg["required"] == true && arg["flags"].as_array().unwrap().contains(&Value::from("--from"))
    }));

    let (code, index) = run(&["capabilities", "--compact"]);
    assert_eq!(code, 0);
    assert_eq!(index["commands"], capabilities["commands"]);
    assert!(index.get("native_model").is_none() && index.get("arguments").is_none());
    let (code, slicing) = run(&["capabilities", "--workflow", "slicing", "--available"]);
    assert_eq!(code, 0);
    assert!(slicing["availability"]["engines"]["prusa_slicer"].is_boolean());
    assert_eq!(slicing["arguments"]["slice"], capabilities["arguments"]["slice"]);
    assert!(slicing["commands"].as_array().unwrap().contains(&Value::from("assess")));
    assert!(slicing["arguments"].get("slice-native").is_none());
    let (code, bad) = run(&["capabilities", "--workflow", "invalid-workflow"]);
    assert_eq!(code, 2);
    assert_eq!(bad["error"]["code"], "invalid_arguments");
}
