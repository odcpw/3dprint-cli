use std::path::PathBuf;

use serde_json::{Value, json};
use threedp_rs::evidence::{self, Artifact, artifact, verify};
use threedp_rs::sim_engine::run::{SimOptions, run};
use threedp_rs::sim_engine::study_command::{
    convergence_command, study_command, uncertainty_command,
};
use threedp_rs::sim_engine::{input, run as sim_run};
use threedp_rs::simulation::study;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sim_simple.gcode")
}

fn fresh_directory() -> PathBuf {
    std::env::temp_dir().join(format!("3dp-study-{}", uuid::Uuid::new_v4()))
}

fn check_reference(value: &Value) -> Value {
    let reference: Artifact = serde_json::from_value(value.clone()).unwrap();
    let path = verify(&reference).unwrap();
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn convergence_saves_three_verified_physical_runs_and_refuses_overwrite() {
    let output = fresh_directory();
    let options = SimOptions {
        ambient_c: Some(35.0),
        ..SimOptions::default()
    };
    let result = convergence_command(&fixture(), &output, &options, 2).unwrap();
    let saved = check_reference(&result["report"]);
    assert_eq!(saved["schema"], "3dp/sim-convergence/1");
    let serial_output = fresh_directory();
    let serial = convergence_command(&fixture(), &serial_output, &options, 1).unwrap();
    let serial = check_reference(&serial["report"]);
    assert_eq!(saved["runs"], serial["runs"]);
    assert_eq!(saved["comparison"], serial["comparison"]);
    std::fs::remove_dir_all(serial_output).unwrap();
    assert_eq!(saved["runs"].as_array().unwrap().len(), 3);
    assert_eq!(saved["runs"][0]["factor"], 2.0);
    assert_eq!(saved["runs"][2]["factor"], 0.5);
    assert_eq!(
        saved["comparison"].as_array().unwrap().len(),
        result["comparison"].as_array().unwrap().len()
    );
    assert_eq!(
        saved["comparison"][0]["feature"],
        result["comparison"][0]["feature"]
    );
    assert_eq!(
        convergence_command(&fixture(), &output, &options, 2)
            .unwrap_err()
            .code,
        "output_exists"
    );
    std::fs::remove_dir_all(output).unwrap();
}

#[test]
fn uncertainty_saves_hash_seeded_scenarios_and_feature_ranges() {
    let output = fresh_directory();
    let options = SimOptions {
        ambient_c: Some(35.0),
        ..SimOptions::default()
    };
    let parameters = json!({"parameters":["material.expansion.cte_per_k"],"joint_samples":0});
    let result = uncertainty_command(&fixture(), &parameters, &output, &options, 2).unwrap();
    let saved = check_reference(&result["report"]);
    assert_eq!(saved["schema"], "3dp/sim-uncertainty/1");
    let serial_output = fresh_directory();
    let serial = uncertainty_command(&fixture(), &parameters, &serial_output, &options, 1).unwrap();
    let serial = check_reference(&serial["report"]);
    assert_eq!(saved["runs"], serial["runs"]);
    assert_eq!(saved["features"], serial["features"]);
    std::fs::remove_dir_all(serial_output).unwrap();
    assert_eq!(saved["runs"].as_array().unwrap().len(), 3);
    assert_eq!(result["simulations"], 3);
    assert_eq!(
        result["features"].as_array().unwrap().len(),
        saved["features"].as_array().unwrap().len()
    );
    assert!(
        saved["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|feature| feature["scenario_min"] != feature["scenario_max"])
    );
    assert_eq!(
        uncertainty_command(&fixture(), &parameters, &output, &options, 2)
            .unwrap_err()
            .code,
        "output_exists"
    );
    std::fs::remove_dir_all(output).unwrap();
}

#[test]
fn study_writes_unadopted_hash_bound_calibration_and_validation() {
    let output = fresh_directory();
    let work = fresh_directory();
    std::fs::create_dir_all(&work).unwrap();
    let source = work.join("study.gcode");
    std::fs::copy(fixture(), &source).unwrap();
    let thresholds_path = work.join("thresholds.toml");
    std::fs::copy(
        SimOptions::default()
            .root
            .join("profiles/thresholds-default.toml"),
        &thresholds_path,
    )
    .unwrap();
    let options = SimOptions {
        ambient_c: Some(35.0),
        thresholds: Some(thresholds_path.clone()),
        ..SimOptions::default()
    };
    let baseline = run(&source, &options).unwrap();
    let feature = &baseline.report["features"]["features"][0];
    let gcode = artifact(&source).unwrap();
    let write_doc = |name: &str, value: &Value| {
        let path = work.join(name);
        std::fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        serde_json::to_value(artifact(&path).unwrap()).unwrap()
    };
    let before = write_doc("before.json", &baseline.report);
    let prepared = write_doc(
        "prepared.json",
        &json!({"gcode":gcode,
        "prediction_before_print":before,"meta":{"unix_ns":1}}),
    );
    let cases = ["fit-a", "fit-b", "validation-a", "validation-b"]
        .into_iter()
        .enumerate()
        .map(|(index, group)| {
            let run_id = format!("run-{index}");
            let run_dir = work.join("capture/runs").join(&run_id);
            std::fs::create_dir_all(run_dir.join("telemetry")).unwrap();
            let telemetry = run_dir.join("telemetry/events.jsonl");
            std::fs::write(&telemetry, b"{\"schema\":\"3dp/capture-event/1\"}\n").unwrap();
            let telemetry_ref = json!({"path":format!("runs/{run_id}/telemetry/events.jsonl"),
                "sha256":evidence::digest(&telemetry).unwrap(),
                "bytes":std::fs::metadata(&telemetry).unwrap().len()});
            let capture_path = run_dir.join("run.json");
            std::fs::write(
                &capture_path,
                serde_json::to_vec(&json!({
                    "schema":"3dp/capture-run/1","id":run_id,"state":"captured",
                    "gcode":gcode,"telemetry":[telemetry_ref],
                    "quality":{"complete_telemetry":true,"invalid_journal_lines":[]},
                    "meta":{"first_seen":{"unix_ns":2}}
                }))
                .unwrap(),
            )
            .unwrap();
            let capture = serde_json::to_value(artifact(&capture_path).unwrap()).unwrap();
            let observation = write_doc(
                &format!("observation-{index}.json"),
                &json!({
                    "schema":"3dp/capture-observation/1","run":run_id,
                    "data":{"schema":"3dp/print-observation/1","observations":[{
                        "feature":feature["id"],"value":feature["value"],
                        "unit":feature["unit"],"uncertainty":0.00001,
                        "photos":[format!("photo-{index}")]
                    }]}
                }),
            );
            json!({"gcode":gcode,"group":group,"split":if index < 2 {"fit"} else {"validation"},
            "context":{},"observations":[{"feature":feature["id"],"unit":feature["unit"],
                "value":feature["value"],"uncertainty":0.00001}],
            "evidence":[observation],"capture_record":capture,
            "prepared_input":prepared,"before_print_prediction":before})
        })
        .collect::<Vec<_>>();
    let spec = json!({"schema":"3dp/sim-study/1","parameters":[{"path":"material.expansion.cte_per_k"}],
        "cases":cases,"simulation":{"ambient_c":35.0},"iterations":1});
    let spec_path = work.join("study-spec.json");
    std::fs::write(&spec_path, serde_json::to_vec(&spec).unwrap()).unwrap();
    let response = study_command(&spec_path, &output, &options).unwrap();
    let study = check_reference(&response["study"]);
    let calibration = check_reference(&response["calibration"]);
    assert_eq!(study["schema"], "3dp/sim-study-result/1");
    assert_eq!(
        study["input"]["sha256"],
        artifact(&output.join("study-input.json")).unwrap().sha256
    );
    assert_eq!(study["status"], "candidate_unvalidated");
    assert_eq!(study["adopted"], false);
    assert_eq!(
        calibration["model"],
        baseline.report["model"]["sources"]["model"]
    );
    assert_eq!(
        calibration["validation"]["sha256"],
        response["study"]["sha256"]
    );
    assert_eq!(response["adopted"], false);
    assert_eq!(study["replay"]["schema"], "3dp/sim-study-replay/1");
    assert_eq!(study["replay"]["cases"].as_array().unwrap().len(), 4);
    assert_eq!(study["replay"]["options"]["ambient_c"], 35.0);
    assert!(study["replay"]["options"].get("max_elements").is_some());
    assert!(study["replay"]["options"].get("max_lines").is_some());
    assert!(
        study["replay"]["cases"]
            .as_array()
            .unwrap()
            .iter()
            .all(|case| {
                check_reference(&case["baseline_report"])["schema"] == "3dp/sim-study-case-report/1"
                    && check_reference(&case["candidate_report"])["schema"]
                        == "3dp/sim-study-case-report/1"
            })
    );
    let policy = sim_run::calibration_policy(&options.root).unwrap();
    assert_eq!(study["evaluations"], study["fit_model_evaluations"]);
    assert_eq!(study["replay_case_simulations"], 8);
    assert_eq!(
        study["fit_case_simulations"].as_u64().unwrap(),
        study["fit_model_evaluations"].as_u64().unwrap() * 4
    );
    assert_eq!(
        study["total_case_simulations"].as_u64().unwrap(),
        study["fit_case_simulations"].as_u64().unwrap() + 8
    );
    assert_eq!(
        study["case_simulation_ceiling"].as_u64().unwrap(),
        policy["max_evaluations"].as_u64().unwrap() * 4
    );
    assert!(
        study["total_case_simulations"].as_u64().unwrap()
            <= study["case_simulation_ceiling"].as_u64().unwrap()
    );
    let base_model = input::load_model(
        &options.root,
        None,
        None,
        &json!({}),
        &sim_run::implementation_signature(),
        &policy,
    )
    .unwrap();
    let mut candidate_model = base_model.clone();
    for item in study["parameters"].as_array().unwrap() {
        study::put(
            &mut candidate_model,
            item["path"].as_str().unwrap(),
            item["value"].clone(),
        )
        .unwrap();
    }
    let original_input = check_reference(&study["input"]);
    assert_eq!(
        study::verify_study_engine_replay(
            &study,
            &original_input,
            &policy,
            &study["evaluated_baseline_model"],
            &candidate_model
        )
        .unwrap()["verified"],
        true
    );
    let candidate = input::load_model(
        &options.root,
        None,
        Some(&output.join("calibration.json")),
        &json!({}),
        &sim_run::implementation_signature(),
        &sim_run::calibration_policy(&options.root).unwrap(),
    )
    .unwrap();
    assert_eq!(candidate["calibrated"], false);
    assert_eq!(
        candidate["_validation"]["software_replay"]["rows_match_archived_reports"],
        true
    );
    assert_eq!(
        candidate["_validation"]["software_replay"]["physical_measurement_verified"],
        false
    );
    assert!(
        !candidate["_validation"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("verified_observation_lineage_missing"))
    );
    assert!(
        !candidate["_validation"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("validation_rows_not_rederived"))
    );
    assert!(
        candidate["_validation"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("physical_measurement_review_missing"))
    );
    assert_eq!(
        candidate["_overridden"]["material.expansion.cte_per_k"],
        calibration["parameters"]["material.expansion.cte_per_k"]
    );
    let admitted = run(
        &source,
        &SimOptions {
            calibration: Some(output.join("calibration.json")),
            ..options.clone()
        },
    )
    .unwrap()
    .report;
    assert_eq!(admitted["optimizer_eligibility"]["eligible"], false);
    assert_eq!(admitted["model"]["calibrated"], false);
    assert!(
        admitted["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .all(|cap| cap["level"] != "L3 calibrated")
    );
    assert_eq!(
        study_command(&spec_path, &output, &options)
            .unwrap_err()
            .code,
        "output_exists"
    );
    let study_path = output.join("study.json");
    let calibration_path = output.join("calibration.json");
    let original_study_bytes = std::fs::read(&study_path).unwrap();
    let original_calibration_bytes = std::fs::read(&calibration_path).unwrap();
    // A self-consistent forged report and row can match the archived documents,
    // but explicit engine replay must reject it; neither state earns L3.
    let candidate_report_path = PathBuf::from(
        study["replay"]["cases"][0]["candidate_report"]["path"]
            .as_str()
            .unwrap(),
    );
    let original_report_bytes = std::fs::read(&candidate_report_path).unwrap();
    let mut forged_report = check_reference(&study["replay"]["cases"][0]["candidate_report"]);
    forged_report["features"]["features"][0]["value"] = json!(1234.0);
    std::fs::write(
        &candidate_report_path,
        serde_json::to_vec(&forged_report).unwrap(),
    )
    .unwrap();
    let mut consistent = study.clone();
    consistent["replay"]["cases"][0]["candidate_report"] =
        json!(artifact(&candidate_report_path).unwrap());
    consistent["rows"][0]["predicted"] = json!(1234.0);
    std::fs::write(&study_path, serde_json::to_vec(&consistent).unwrap()).unwrap();
    let mut rebound = calibration.clone();
    rebound["validation"] = json!(artifact(&study_path).unwrap());
    std::fs::write(&calibration_path, serde_json::to_vec(&rebound).unwrap()).unwrap();
    let forged_candidate = input::load_model(
        &options.root,
        None,
        Some(&calibration_path),
        &json!({}),
        &sim_run::implementation_signature(),
        &policy,
    )
    .unwrap();
    assert_eq!(
        forged_candidate["_validation"]["software_replay"]["rows_match_archived_reports"],
        true
    );
    assert_eq!(forged_candidate["calibrated"], false);
    assert_eq!(
        study::verify_study_engine_replay(
            &consistent,
            &original_input,
            &policy,
            &consistent["evaluated_baseline_model"],
            &candidate_model
        )
        .unwrap_err()
        .code,
        "calibration_evidence_mismatch"
    );
    std::fs::write(&candidate_report_path, &original_report_bytes).unwrap();
    std::fs::write(&study_path, &original_study_bytes).unwrap();
    std::fs::write(&calibration_path, &original_calibration_bytes).unwrap();
    let thresholds_bytes = std::fs::read(&thresholds_path).unwrap();
    let mut changed_thresholds = thresholds_bytes.clone();
    changed_thresholds.extend_from_slice(b"\n# changed after study\n");
    std::fs::write(&thresholds_path, changed_thresholds).unwrap();
    assert_eq!(
        input::load_model(
            &options.root,
            None,
            Some(&calibration_path),
            &json!({}),
            &sim_run::implementation_signature(),
            &policy
        )
        .unwrap_err()
        .code,
        "artifact_changed"
    );
    std::fs::write(&thresholds_path, thresholds_bytes).unwrap();
    let mut incomplete_report = check_reference(&study["replay"]["cases"][0]["candidate_report"]);
    incomplete_report["execution_scope"]["complete"] = json!(false);
    std::fs::write(
        &candidate_report_path,
        serde_json::to_vec(&incomplete_report).unwrap(),
    )
    .unwrap();
    let mut incomplete_study = study.clone();
    incomplete_study["replay"]["cases"][0]["candidate_report"] =
        json!(artifact(&candidate_report_path).unwrap());
    std::fs::write(&study_path, serde_json::to_vec(&incomplete_study).unwrap()).unwrap();
    let mut rebound = calibration.clone();
    rebound["validation"] = json!(artifact(&study_path).unwrap());
    std::fs::write(&calibration_path, serde_json::to_vec(&rebound).unwrap()).unwrap();
    assert_eq!(
        input::load_model(
            &options.root,
            None,
            Some(&calibration_path),
            &json!({}),
            &sim_run::implementation_signature(),
            &policy
        )
        .unwrap_err()
        .code,
        "calibration_evidence_mismatch"
    );
    std::fs::write(&candidate_report_path, &original_report_bytes).unwrap();
    std::fs::write(&study_path, &original_study_bytes).unwrap();
    std::fs::write(&calibration_path, &original_calibration_bytes).unwrap();
    let alternate_gcode = work.join("other.gcode");
    let mut alternate_bytes = std::fs::read(&source).unwrap();
    alternate_bytes.extend_from_slice(b"\n; different replay source\n");
    std::fs::write(&alternate_gcode, alternate_bytes).unwrap();
    let mut mismatched_entry = study.clone();
    mismatched_entry["replay"]["cases"][0]["gcode"] = json!(artifact(&alternate_gcode).unwrap());
    std::fs::write(&study_path, serde_json::to_vec(&mismatched_entry).unwrap()).unwrap();
    let mut rebound = calibration.clone();
    rebound["validation"] = json!(artifact(&study_path).unwrap());
    std::fs::write(&calibration_path, serde_json::to_vec(&rebound).unwrap()).unwrap();
    assert_eq!(
        input::load_model(
            &options.root,
            None,
            Some(&calibration_path),
            &json!({}),
            &sim_run::implementation_signature(),
            &policy
        )
        .unwrap_err()
        .code,
        "calibration_evidence_mismatch"
    );
    std::fs::write(&study_path, &original_study_bytes).unwrap();
    std::fs::write(&calibration_path, &original_calibration_bytes).unwrap();
    let mut forged = study.clone();
    forged["rows"][0]["predicted"] = json!(1234.0);
    std::fs::write(&study_path, serde_json::to_vec(&forged).unwrap()).unwrap();
    let mut rebound = calibration.clone();
    rebound["validation"] = json!(artifact(&study_path).unwrap());
    std::fs::write(&calibration_path, serde_json::to_vec(&rebound).unwrap()).unwrap();
    assert_eq!(
        input::load_model(
            &options.root,
            None,
            Some(&calibration_path),
            &json!({}),
            &sim_run::implementation_signature(),
            &policy
        )
        .unwrap_err()
        .code,
        "calibration_evidence_mismatch"
    );
    std::fs::write(&study_path, original_study_bytes).unwrap();
    std::fs::write(&calibration_path, original_calibration_bytes).unwrap();
    std::fs::write(&source, b"G90\nchanged source\n").unwrap();
    assert_eq!(
        input::load_model(
            &options.root,
            None,
            Some(&calibration_path),
            &json!({}),
            &sim_run::implementation_signature(),
            &policy
        )
        .unwrap_err()
        .code,
        "artifact_changed"
    );
    std::fs::remove_dir_all(work).unwrap();
    std::fs::remove_dir_all(output).unwrap();
}
