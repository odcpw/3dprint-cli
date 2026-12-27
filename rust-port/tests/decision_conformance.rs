#[path = "fixtures/decision_case.rs"]
mod decision_case;

use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;
use threedp_rs::{decision, evidence};

fn review_record(case: &decision_case::Case) -> Value {
    assert_eq!(case.review["review_geometry"], case.candidate["mesh"]);
    serde_json::from_slice(&fs::read(case.root.join("attempts/0002-review/result.json")).unwrap())
        .unwrap()
}

fn decide(case: &decision_case::Case, history: &[Value], verdict: &str, number: usize) -> Value {
    let request = case.save_request(&format!("decision-{number}"), verdict, "accepted");
    let path = Path::new(request["path"].as_str().unwrap());
    let (body, binding) = decision::validate_request(path).unwrap();
    let directory = case.root.join(format!("decision-{number}"));
    fs::create_dir_all(&directory).unwrap();
    let item = decision::decide_validated(
        (&body, &binding),
        &case.spec,
        &case.candidate,
        None,
        history,
        None,
        &directory,
    )
    .unwrap();
    json!({"decision_scope":"shape","decision":serde_json::to_value(item).unwrap()})
}

#[test]
fn accepted_shape_becomes_stale_when_reference_changes() {
    let base = std::env::temp_dir().join(format!("3dp-rs-decision-{}", uuid::Uuid::new_v4()));
    let case = decision_case::prepare(&base);
    let mut history = vec![review_record(&case)];
    history.push(decide(&case, &history, "accepted", 1));
    assert_eq!(
        decision::summaries(&case.spec, &case.candidate, None, &history, None)["shape"]["state"],
        "accepted"
    );
    fs::write(case.image["path"].as_str().unwrap(), b"changed reference").unwrap();
    assert_eq!(
        decision::summaries(&case.spec, &case.candidate, None, &history, None)["shape"]["state"],
        "stale"
    );
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn newest_decision_controls_scope_even_if_its_artifact_is_damaged() {
    let base = std::env::temp_dir().join(format!("3dp-rs-decision-{}", uuid::Uuid::new_v4()));
    let case = decision_case::prepare(&base);
    let mut history = vec![review_record(&case)];
    history.push(decide(&case, &history, "accepted", 1));
    history.push(decide(&case, &history, "rejected", 2));
    assert_eq!(
        decision::summaries(&case.spec, &case.candidate, None, &history, None)["shape"]["state"],
        "rejected"
    );
    fs::write(history[2]["decision"]["path"].as_str().unwrap(), b"changed").unwrap();
    assert_eq!(
        decision::summaries(&case.spec, &case.candidate, None, &history, None)["shape"]["state"],
        "stale"
    );
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn status_reports_saved_decision_and_detects_changed_evidence() {
    let base = std::env::temp_dir().join(format!("3dp-rs-decision-{}", uuid::Uuid::new_v4()));
    let case = decision_case::prepare(&base);
    let history = vec![review_record(&case)];
    let saved = decide(&case, &history, "accepted", 1);
    let dir = case.root.join("attempts/0003-accept");
    fs::create_dir_all(&dir).unwrap();
    let job_spec: Value = serde_json::from_slice(
        &fs::read(case.root.join("attempts/0001-import/result.json")).unwrap(),
    )
    .unwrap();
    let record = json!({"schema":"3dp/attempt/1","attempt":"0003-accept",
        "command":"accept","parameters":{},"ok":true,"state":"completed",
        "job_spec":job_spec["job_spec"],"decision_scope":"shape",
        "decision":saved["decision"]});
    fs::write(
        dir.join("result.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    for expected in ["accepted", "stale"] {
        let output = Command::new(binary)
            .arg("status")
            .arg(&case.root)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(body["decisions"]["shape"]["state"], expected);
        if expected == "accepted" {
            fs::write(case.image["path"].as_str().unwrap(), b"changed reference").unwrap();
        }
    }
    let item = evidence::artifact(&dir.join("result.json")).unwrap();
    assert!(!item.sha256.is_empty());
    fs::remove_dir_all(base).unwrap();
}
