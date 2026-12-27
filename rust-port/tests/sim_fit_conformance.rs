use serde_json::{Value, json};
use threedp_rs::simulation::study;

#[test]
fn photo_observation_fit_matches_python_reference() {
    let fixture: Value = serde_json::from_str(include_str!("sim_fit_fixture.json")).unwrap();
    let actual = study::fit_observations(&fixture["report"], &fixture["measured"]).unwrap();
    let expected = &fixture["expected"];
    assert_eq!(actual["compared"], expected["compared"]);
    assert_eq!(actual["warnings"], expected["warnings"]);
    assert_eq!(actual["photos"], expected["photos"]);
    for (key, value) in expected["fitted"].as_object().unwrap() {
        let a = actual["fitted"][key].as_f64().unwrap();
        assert!((a - value.as_f64().unwrap()).abs() < 1e-7, "fitted {key}");
    }
    assert_eq!(actual["details"]["bridge_sag"]["matched"], 3);
    assert_eq!(actual["details"]["bridge_sag"]["unmatched"], 0);
    for (a, b) in actual["details"]["bridge_sag"]["residuals"]
        .as_array()
        .unwrap()
        .iter()
        .zip(
            expected["details"]["bridge_sag"]["residuals"]
                .as_array()
                .unwrap(),
        )
    {
        for key in [
            "span_mm",
            "measured_sag_mm",
            "predicted_sag_mm",
            "uncalibrated_sag_mm",
            "strands",
        ] {
            assert!(
                (a[key].as_f64().unwrap() - b[key].as_f64().unwrap()).abs() < 1e-7,
                "residual {key}"
            );
        }
    }
}

#[test]
fn fitter_rejects_unknown_kind_and_unmatched_bridges() {
    let fixture: Value = serde_json::from_str(include_str!("sim_fit_fixture.json")).unwrap();
    let mut unknown = fixture["measured"].clone();
    unknown["observations"][0]["kind"] = json!("fake");
    assert_eq!(
        study::fit_observations(&fixture["report"], &unknown)
            .unwrap_err()
            .code,
        "invalid_measurements"
    );
    let unmatched = json!({"schema":"3dp/sim-observation/1","observations":[
        {"kind":"bridge_sag","span_mm":999,"sag_mm":1.0}]});
    assert_eq!(
        study::fit_observations(&fixture["report"], &unmatched)
            .unwrap_err()
            .code,
        "no_matching_bridges"
    );
    let bad_ring = json!({"schema":"3dp/sim-observation/1","observations":[
        {"kind":"ringing","axis":"x","speed_mm_s":50,"wavelength_mm":0}]});
    assert_eq!(
        study::fit_observations(&fixture["report"], &bad_ring)
            .unwrap_err()
            .code,
        "invalid_measurements"
    );
}

#[test]
fn legacy_bridge_rows_still_fit_same_compliance() {
    let fixture: Value = serde_json::from_str(include_str!("sim_fit_fixture.json")).unwrap();
    let rows = fixture["measured"]["observations"]
        .as_array()
        .unwrap()
        .iter()
        .take(3)
        .map(|r| json!({"span_mm":r["span_mm"],"sag_mm":r["sag_mm"]}))
        .collect::<Vec<_>>();
    let legacy = study::fit_observations(&fixture["report"], &json!(rows)).unwrap();
    assert_eq!(
        legacy["fitted"]["compliance_scale"],
        fixture["expected"]["fitted"]["compliance_scale"]
    );
    assert!(legacy["compared"].as_array().unwrap().is_empty());
}
