use serde_json::json;
use std::fs;
use threedp_rs::{capability, evidence};

#[test]
fn named_support_review_requires_bound_physical_evidence() {
    let root = std::env::temp_dir().join(format!("3dp-rs-removal-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let gcode = root.join("part.gcode");
    fs::write(&gcode, b"G90\n").unwrap();
    let evidence_path = root.join("observation.json");
    fs::write(&evidence_path, b"{\"observed\":true}").unwrap();
    let unreviewed = capability::removal_review(None, &gcode).unwrap();
    assert_eq!(unreviewed["state"], "unreviewed");
    assert_eq!(unreviewed["checks"][0]["state"], "unmeasured");
    let review = root.join("review.json");
    let mut body = json!({"schema":"3dp/support-removal-review/1","gcode":evidence::artifact(&gcode).unwrap(),
        "features":[{"name":"petal","severability":{"state":"pass"}}]});
    fs::write(&review, body.to_string()).unwrap();
    let actual = capability::removal_review(Some(&review), &gcode).unwrap_err();
    assert_eq!((actual.exit_code, actual.code), (2, "invalid_input"));
    let observation = evidence::artifact(&evidence_path).unwrap();
    for key in ["severability", "removal_access", "support_stability"] {
        body["features"][0][key] =
            json!({"state":"pass","method":"Fixture observation","evidence":[observation]});
    }
    fs::write(&review, body.to_string()).unwrap();
    let reviewed = capability::removal_review(Some(&review), &gcode).unwrap();
    assert_eq!(reviewed["state"], "pass");
    assert_eq!(reviewed["checks"].as_array().unwrap().len(), 3);
    assert!(
        reviewed["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["ok"] == true)
    );
    fs::write(&evidence_path, b"{\"observed\":false}").unwrap();
    let actual = capability::removal_review(Some(&review), &gcode).unwrap_err();
    assert_eq!((actual.exit_code, actual.code), (5, "artifact_changed"));
    fs::remove_dir_all(root).unwrap();
}
