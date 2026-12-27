use serde_json::{Map, Value, json};
use std::process::Command;
use threedp_rs::envelope::{EnvelopeInput, ErrorObject, envelope};

fn input<'a>(argv: &'a [String], bin: &'a str, code: i32) -> EnvelopeInput<'a> {
    let mut payload = Map::new();
    payload.insert("value".to_owned(), json!(7));
    EnvelopeInput {
        command: Some("example"),
        payload,
        exit_code: code,
        error: (code != 0).then(|| ErrorObject {
            code: "invalid_arguments".to_owned(),
            message: "bad input".to_owned(),
            field: Some("--value".to_owned()),
            hint: Some("fix it".to_owned()),
        }),
        warnings: Vec::new(),
        recovery: Vec::new(),
        argv,
        recovery_bin: bin,
        source_date_epoch: Some("1700000000"),
    }
}

#[test]
fn matches_python_reference_with_explicit_empty_warnings() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/envelope.json")).unwrap();
    let bin = fixture["failure"]["recovery"][0]["argv"][0]
        .as_str()
        .unwrap();
    let argv = vec!["example".to_owned(), "--json".to_owned()];
    // Legacy Python snapshots omitted empty warnings. The current contract
    // always emits the array; all other reference fields remain unchanged.
    for (name, code) in [("success", 0), ("failure", 2)] {
        let mut expected = fixture[name].clone();
        expected["warnings"] = json!([]);
        assert_eq!(envelope(input(&argv, bin, code)).unwrap(), expected);
    }
}

#[test]
fn cli_help_and_argument_errors_keep_one_json_envelope() {
    for args in [
        vec!["--help"],
        vec!["capability", "--help"],
        vec!["colour", "check", "--help"],
        vec!["reference", "--help"],
        vec!["reference"],
        vec!["reference", "--unexpected"],
        vec!["fal", "--help"],
        vec!["fal", "submit", "--help"],
        vec!["fal", "submit"],
        vec!["viewer", "--unexpected"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
            .env("SOURCE_DATE_EPOCH", "1700000000")
            .args(&args)
            .output()
            .unwrap();
        assert!(output.stderr.is_empty(), "{args:?}");
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(body["schema"], "3dp/1", "{args:?}");
        assert_eq!(body["contract_version"], "1.1", "{args:?}");
        assert_eq!(body["ok"], output.status.success(), "{args:?}");
        if !output.status.success() {
            assert!(body["error"].is_object());
            assert!(body["recovery"].as_array().is_some_and(|v| !v.is_empty()));
        }
    }
}
