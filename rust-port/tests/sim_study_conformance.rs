use serde_json::{Value, json};
use threedp_rs::evidence;
use threedp_rs::simulation::study;

#[test]
fn prospective_capture_requires_its_own_hash_bound_raw_telemetry() {
    let root = std::env::temp_dir().join(format!("3dp-study-lineage-{}", uuid::Uuid::new_v4()));
    let run = root.join("runs/run-1");
    std::fs::create_dir_all(run.join("telemetry")).unwrap();
    let write = |path: &std::path::Path, doc: &Value| {
        std::fs::write(path, serde_json::to_vec(doc).unwrap()).unwrap();
        json!(evidence::artifact(path).unwrap())
    };
    let telemetry = run.join("telemetry/events.jsonl");
    std::fs::write(&telemetry, b"{\"schema\":\"3dp/capture-event/1\"}\n").unwrap();
    let telemetry_ref = json!({"path":"runs/run-1/telemetry/events.jsonl",
        "sha256":evidence::digest(&telemetry).unwrap(),
        "bytes":std::fs::metadata(&telemetry).unwrap().len()});
    let gcode = root.join("source.gcode");
    std::fs::write(&gcode, b"G90\n").unwrap();
    let gcode_ref = json!(evidence::artifact(&gcode).unwrap());
    let baseline = write(
        &root.join("baseline.json"),
        &json!({
        "gcode":gcode_ref,"prediction_kind":"prospective_model"}),
    );
    let prepared = write(
        &root.join("prepared.json"),
        &json!({
        "gcode":gcode_ref,"prediction_before_print":baseline,"meta":{"unix_ns":1}}),
    );
    let capture_path = run.join("run.json");
    let mut captured = json!({"schema":"3dp/capture-run/1","id":"run-1",
        "state":"captured","gcode":gcode_ref,"telemetry":[telemetry_ref],
        "quality":{"complete_telemetry":true,"invalid_journal_lines":[]},
        "meta":{"first_seen":{"unix_ns":2}}});
    let mut capture = write(&capture_path, &captured);
    let mut case = json!({"gcode":gcode_ref,"capture_record":capture,
        "prepared_input":prepared,"before_print_prediction":baseline,"context":{}});
    assert!(study::prospective_case(&case));

    captured["telemetry"] = json!([]);
    capture = write(&capture_path, &captured);
    case["capture_record"] = capture;
    assert!(!study::prospective_case(&case));

    captured["telemetry"] = json!([telemetry_ref]);
    std::fs::write(&telemetry, b"changed\n").unwrap();
    case["capture_record"] = write(&capture_path, &captured);
    assert!(!study::prospective_case(&case));
    std::fs::remove_dir_all(root).unwrap();
}

fn fixture() -> (Value, Value, Value) {
    let base = json!({"material":{"expansion":{"cte_per_k":0.00008}},"bounds":{"material.expansion.cte_per_k":[0.00006,0.00012]}});
    let cases = (0..4)
        .map(|i| {
            let factor = (i + 1) as f64;
            json!({"gcode":{"path":format!("fixture-{i}.gcode"),"sha256":"fixture"},
            "features":[{"id":"width","kind":"extent","axis":0}],
            "context":{"printer":"qidi-q2","material":"pla","spool":"synthetic","nozzle_mm":0.4},
            "group":format!("family-{i}"),"split":if i<2{"fit"}else{"validation"},
            "observations":[{"feature":"width","value":10.0+1000.0*0.00011*factor,
                "uncertainty":0.002,"unit":"mm"}]})
        })
        .collect::<Vec<_>>();
    let spec = json!({"schema":"3dp/sim-study/1",
        "parameters":[{"path":"material.expansion.cte_per_k","bounds":[0.00006,0.00012]}],
        "cases":cases,"iterations":3});
    let policy = json!({"max_parameters":8,"max_cases":32,"max_iterations":8,"max_evaluations":180,
        "min_fit_families":2,"min_validation_families":2,"max_validation_weighted_rmse":2,
        "max_validation_regression":0,"max_feature_standardized_error":3});
    (spec, base, policy)
}

fn simulate(model: &Value, case: &Value) -> Result<Value, threedp_rs::simulation::SimFailure> {
    let factor = case["group"]
        .as_str()
        .unwrap()
        .rsplit('-')
        .next()
        .unwrap()
        .parse::<f64>()
        .unwrap()
        + 1.0;
    let parameter = model["material"]["expansion"]["cte_per_k"]
        .as_f64()
        .unwrap();
    Ok(
        json!({"features":{"features":[{"id":"width","unit":"mm","value":10.0+1000.0*parameter*factor,
        "selector":{"kind":"extent","axis":0}}]},
        "operating_envelope":{"nozzle_c":[220.0,220.0]},
        "numerical_mode":{"thermal":"lumped","dynamics":false}}),
    )
}

#[test]
fn fit_recovers_parameter_without_claiming_physical_validation() {
    let (spec, base, policy) = fixture();
    let result = study::fit(&spec, &base, &policy, simulate, |_| false).unwrap();
    assert_eq!(result["status"], "candidate_unvalidated");
    assert!(
        result["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("prospective_evidence_missing"))
    );
    assert!((result["parameters"][0]["value"].as_f64().unwrap() - 0.00011).abs() < 1e-10);
    assert!(
        result["candidate_validation"]["weighted_rmse"]
            .as_f64()
            .unwrap()
            < 1e-6
    );
    assert!(!result["adopted"].as_bool().unwrap());
}

#[test]
fn study_refuses_family_leakage_and_unidentifiable_fit() {
    let (mut spec, base, policy) = fixture();
    spec["cases"][2]["group"] = json!("family-0");
    assert_eq!(
        study::fit(&spec, &base, &policy, simulate, |_| false)
            .unwrap_err()
            .code,
        "validation_leakage"
    );
    spec["cases"][2]["group"] = json!("family-2");
    let no_sensitivity = |_model: &Value, case: &Value| {
        let factor = case["group"]
            .as_str()
            .unwrap()
            .rsplit('-')
            .next()
            .unwrap()
            .parse::<f64>()
            .unwrap()
            + 1.0;
        Ok(
            json!({"features":{"features":[{"id":"width","unit":"mm","value":10.0+0.1*factor,
            "selector":{"kind":"extent","axis":0}}]},
            "operating_envelope":{"nozzle_c":[220.0,220.0]},"numerical_mode":{"thermal":"lumped"}}),
        )
    };
    assert_eq!(
        study::fit(&spec, &base, &policy, no_sensitivity, |_| false)
            .unwrap_err()
            .code,
        "unidentifiable_parameters"
    );
    spec["iterations"] = json!(-1);
    assert_eq!(
        study::fit(&spec, &base, &policy, simulate, |_| false)
            .unwrap_err()
            .code,
        "invalid_argument"
    );
}

#[test]
fn dotted_nozzle_keys_use_longest_existing_segment() {
    let mut model = json!({"nozzle":{"0.4":{"land_diameter_mm":1.0}}});
    assert_eq!(
        study::get(&model, "nozzle.0.4.land_diameter_mm").unwrap(),
        &json!(1.0)
    );
    study::put(&mut model, "nozzle.0.4.land_diameter_mm", json!(1.2)).unwrap();
    assert_eq!(model["nozzle"]["0.4"]["land_diameter_mm"], json!(1.2));
    assert_eq!(
        study::get(&model, "nozzle.0.6.land_diameter_mm")
            .unwrap_err()
            .code,
        "unknown_parameter"
    );
}

#[test]
fn uncertainty_scenarios_match_python_random_and_boundaries() {
    let base = json!({"machine":{"thermal_cell_mm":0.2},"nozzle_mm":0.4,
        "material":{"expansion":{"cte_per_k":0.5}},
        "bounds":{"material.expansion.cte_per_k":[0.0,1.0]}});
    let spec = json!({"parameters":["material.expansion.cte_per_k"],"joint_samples":4});
    let policy = json!({"max_parameters":8});
    let report = study::uncertainty(&base, &spec, &policy, 0x123456789abcdef0, 3, |model| {
        let p = model["material"]["expansion"]["cte_per_k"].clone();
        Ok(json!({"features":{"features":[{"id":"x","unit":"mm","value":p}]}}))
    })
    .unwrap();
    let samples = report["runs"].as_array().unwrap();
    assert_eq!(samples.len(), 7);
    let expected = [
        0.5,
        0.0,
        1.0,
        0.8668841483961933,
        0.2122658408945765,
        0.49123359081952245,
        0.7215299149508153,
    ];
    for (actual, &reference) in samples.iter().zip(&expected) {
        assert!(
            (actual["parameters"]["material.expansion.cte_per_k"]
                .as_f64()
                .unwrap()
                - reference)
                .abs()
                < 1e-14
        );
    }
    assert_eq!(report["features"][0]["scenario_min"], json!(0.0));
    assert_eq!(report["features"][0]["scenario_max"], json!(1.0));
}

#[test]
fn convergence_uses_coarse_medium_and_fine_resolutions() {
    let base = json!({"machine":{"thermal_cell_mm":0.2},"nozzle_mm":0.4});
    let report = study::convergence(&base, 3, |model, element, raster| {
        let value = model["machine"]["thermal_cell_mm"].as_f64().unwrap() + element + raster;
        Ok(
            json!({"features":{"features":[{"id":"x","unit":"mm","value":value}]},
            "summary":{"elements":1}}),
        )
    })
    .unwrap();
    assert_eq!(report["runs"].as_array().unwrap().len(), 3);
    assert_eq!(report["runs"][0]["factor"], json!(2.0));
    assert_eq!(report["runs"][1]["factor"], json!(1.0));
    assert_eq!(report["runs"][2]["factor"], json!(0.5));
    assert!((report["comparison"][0]["absolute_change"].as_f64().unwrap() - 0.4).abs() < 1e-12);
}

#[test]
fn calibration_status_is_rechecked_from_bound_evidence() {
    let dir = std::env::temp_dir().join(format!("3dp-study-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let write = |name: &str, data: Vec<u8>| {
        let path = dir.join(name);
        std::fs::write(&path, data).unwrap();
        serde_json::to_value(evidence::artifact(&path).unwrap()).unwrap()
    };
    let model_ref = write("base.toml", b"schema = '3dp/sim-model/1'\n".to_vec());
    let input_ref = write(
        "study-input.json",
        serde_json::to_vec(&json!({"cases":[{}]})).unwrap(),
    );
    let identity =
        json!({"printer":"qidi-q2","material":"pla","spool":"synthetic","nozzle_mm":0.4});
    let rows = ["fit-a", "fit-b", "validation-a", "validation-b"]
        .iter()
        .map(|group| {
            json!({"group":group,"split":if group.starts_with("fit"){"fit"}else{"validation"},
            "predicted":10.0,"measured":10.0,"uncertainty":0.1})
        })
        .collect::<Vec<_>>();
    let implementation = json!({"rust-sim-engine":"fixture-hash"});
    let validation = json!({"status":"validated_candidate","scope":identity,
        "input":input_ref,"evidence":[],"reasons":[],"implementation":implementation,
        "physics_profiles":[],"parameters":[{"path":"material.expansion.cte_per_k","value":0.00011,"at_bound":false}],
        "rows":rows,"baseline_rows":rows,"feature_validation":{},
        "operating_envelope":{"nozzle_c":[220,220]},"numerical_mode":{"thermal":"lumped"},
        "feature_definitions":{}});
    let validation_ref = write("study.json", serde_json::to_vec(&validation).unwrap());
    let calibration = json!({"schema":"3dp/sim-calibration/1","scope":identity,"model":model_ref,
        "validation":validation_ref,"parameters":{"material.expansion.cte_per_k":0.00011}});
    let path = dir.join("calibration.json");
    std::fs::write(&path, serde_json::to_vec(&calibration).unwrap()).unwrap();
    let context = json!({"printer":"qidi-q2","material":"pla","spool":"synthetic","nozzle_mm":0.4});
    let policy = json!({"min_fit_families":2,"min_validation_families":2,
        "max_validation_weighted_rmse":2,"max_validation_regression":0,"max_feature_standardized_error":3});
    let mut model =
        json!({"material":{"expansion":{"cte_per_k":0.00008}},"_sources":{"model":model_ref}});
    let (status, overrides) =
        study::checked_calibration(&path, &mut model, &context, &implementation, &policy).unwrap();
    assert_eq!(model["material"]["expansion"]["cte_per_k"], json!(0.00011));
    assert_eq!(overrides["material.expansion.cte_per_k"], json!(0.00011));
    assert_eq!(status["validated"], false);
    assert!(
        status["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("prospective_evidence_missing"))
    );
    assert!(
        status["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("verified_observation_lineage_missing"))
    );
    assert!(
        status["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("validation_rows_not_rederived"))
    );
    let mut edited = calibration;
    edited["parameters"]["material.expansion.cte_per_k"] = json!(0.00009);
    std::fs::write(&path, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert_eq!(
        study::checked_calibration(&path, &mut model, &context, &implementation, &policy)
            .unwrap_err()
            .code,
        "calibration_evidence_mismatch"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
