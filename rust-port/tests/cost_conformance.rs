use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use threedp_rs::cost::{CostRequest, Rates, analyse_qidi, report, request_for_fixture};

fn rebase_expected_cost_sources(expected: &mut Value, root: &Path) {
    for (group, index, name) in [("candidate", 0, "part.json"),
                                 ("candidate", 1, "part2.json"),
                                 ("baseline", 0, "multi.json")] {
        expected[group]["reports"][index]["source"]["path"] =
            json!(root.join(name).canonicalize().unwrap());
    }
}

#[test]
fn matches_python_cost_report_for_multiple_jobs_and_baseline() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cost");
    let mut expected: Value =
        serde_json::from_str(include_str!("fixtures/cost/expected.json")).unwrap();
    rebase_expected_cost_sources(&mut expected, &root);
    let (actual, warnings) = report(&request_for_fixture(&root)).unwrap();
    for key in ["rates", "candidate", "baseline", "comparison"] {
        assert_eq!(actual[key], expected[key], "{key}");
    }
    assert_eq!(json!(warnings), expected["warnings"]);
}

#[test]
fn rejects_failed_and_inconsistent_qidi_results() {
    assert!(analyse_qidi(&json!({"return_code": 1})).is_err());
    assert!(analyse_qidi(&json!({"return_code": 0, "sliced_plates": []})).is_err());
    assert!(
        analyse_qidi(&json!({"return_code": 0, "sliced_plates": [{
            "filaments": [{"id": 1, "total_used_g": 10, "main_used_g": 11}],
            "total_predication": 100
        }]}))
        .is_err()
    );
}

#[test]
fn missing_measurements_match_python() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cost");
    for (path, expected_text) in [
        (
            root.join("edge-input.json"),
            include_str!("fixtures/cost/edge-analysis.json"),
        ),
    ] {
        let request = CostRequest {
            results: vec![path],
            baseline: Vec::new(),
            rates: Rates {
                price_per_kg: None,
                machine_hourly: None,
                labor_hourly: None,
                currency: None,
            },
            assembly_minutes: None,
            baseline_assembly_minutes: None,
        };
        let (public, _) = report(&request).unwrap();
        let mut actual = public["candidate"]["reports"][0].clone();
        actual.as_object_mut().unwrap().remove("source");
        let expected: Value = serde_json::from_str(expected_text).unwrap();
        assert_eq!(actual, expected);
    }
}

#[cfg(threedp_private_regressions)]
include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/cost-conformance-regression.rs"));

#[test]
fn cost_cli_matches_python_envelope() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cost");
    let mut expected: Value =
        serde_json::from_str(include_str!("fixtures/cost/expected.json")).unwrap();
    rebase_expected_cost_sources(&mut expected, &root);
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("SOURCE_DATE_EPOCH", "1700000000")
        .arg("cost")
        .arg("tests/fixtures/cost/part.json")
        .arg("tests/fixtures/cost/part2.json")
        .arg("--baseline")
        .arg("tests/fixtures/cost/multi.json")
        .args([
            "--price-per-kg",
            "20",
            "--currency",
            "CHF",
            "--machine-hourly",
            "2",
            "--labor-hourly",
            "30",
            "--assembly-minutes",
            "3",
            "--baseline-assembly-minutes",
            "0",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let actual: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn cost_cli_refuses_to_overwrite_report() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cost");
    let output_dir =
        std::env::temp_dir().join(format!("3dp-rs-cost-output-{}", std::process::id()));
    std::fs::create_dir_all(&output_dir).unwrap();
    let destination = output_dir.join("cost.json");
    let call = || {
        Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
            .env("SOURCE_DATE_EPOCH", "1700000000")
            .arg("cost")
            .arg(root.join("part.json"))
            .arg("--output")
            .arg(&destination)
            .output()
            .unwrap()
    };
    let first = call();
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&destination).unwrap()).unwrap();
    let shown: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(saved, shown);
    let before = std::fs::read(&destination).unwrap();
    let second = call();
    assert_eq!(second.status.code(), Some(5));
    let second_body: Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second_body["error"]["code"], "output_exists");
    assert_eq!(std::fs::read(&destination).unwrap(), before);
    std::fs::remove_dir_all(output_dir).unwrap();
}
