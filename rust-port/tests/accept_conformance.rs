#[path = "fixtures/decision_case.rs"]
mod decision_case;

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn accept_records_scoped_verdict_and_blocks_unchecked_features() {
    let binary = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let base = std::env::temp_dir().join(format!("3dp-rs-accept-{}", uuid::Uuid::new_v4()));
    for mode in ["accepted", "blocked", "rejected"] {
        let case = decision_case::prepare(&base.join(mode));
        assert_eq!(case.spec["height_mm"], 20);
        assert_eq!(case.candidate["checks_passed"], true);
        assert_eq!(case.review["review_geometry"], case.candidate["mesh"]);
        assert_eq!(case.spec["references"]["front"], case.image);
        let verdict = if mode == "rejected" {
            "rejected"
        } else {
            "accepted"
        };
        let feature = if mode == "blocked" {
            "unchecked"
        } else {
            "accepted"
        };
        let request = case.save_request(mode, verdict, feature);
        let output = Command::new(binary)
            .arg("accept")
            .arg(&case.root)
            .arg("--decision")
            .arg(request["path"].as_str().unwrap())
            .output()
            .unwrap();
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        let blocked = mode == "blocked";
        assert_eq!(
            output.status.code(),
            Some(if blocked { 2 } else { 0 }),
            "{mode}: {body}"
        );
        let record: Value = serde_json::from_slice(
            &fs::read(case.root.join("attempts/0003-accept/result.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            record["state"],
            if blocked { "failed" } else { "completed" }
        );
        assert_eq!(record["decision_scope"], "shape");
        assert_eq!(record["parameters"]["version"], false);
        if blocked {
            assert_eq!(body["error"]["code"], "acceptance_blocked");
            assert_eq!(record["error"]["code"], "acceptance_blocked");
            assert!(
                !case
                    .root
                    .join("attempts/0003-accept/decision.json")
                    .exists()
            );
            continue;
        }
        assert_eq!(body["decision"], record["decision"]);
        let saved: Value = serde_json::from_slice(
            &fs::read(case.root.join("attempts/0003-accept/decision.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved["schema"], "3dp/scoped-review/1");
        assert_eq!(saved["verdict"], verdict);
        assert_eq!(saved["dependencies"]["schema"], "3dp/dependencies/1");
        if mode == "accepted" {
            assert_eq!(saved["evidence_gaps"], serde_json::json!([]));
        }
        let status = Command::new(binary)
            .arg("status")
            .arg(&case.root)
            .output()
            .unwrap();
        assert_eq!(
            status.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&status.stdout)
        );
        let status: Value = serde_json::from_slice(&status.stdout).unwrap();
        assert_eq!(status["decisions"]["shape"]["state"], verdict);
    }
    fs::remove_dir_all(base).unwrap();
}
