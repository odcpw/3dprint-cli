use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use threedp_rs::capture::learning;
use threedp_rs::capture::store::{Store, read, resolve_ref, sha, stamp, write};

fn fixture() -> (PathBuf, Store, PathBuf, PathBuf) {
    let temp = std::env::temp_dir().join(format!("3dp-capture-store-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp).unwrap();
    let store = Store::new(temp.join("archive")).unwrap();
    let gcode = temp.join("part.gcode");
    fs::write(&gcode, b"G1 X10 Y20\n").unwrap();
    let context = temp.join("context.json");
    write(
        &context,
        &json!({"schema": "3dp/capture-context/1", "project": "production-part",
        "specimens": [{"id": "part-01"}], "material": {"lot": null}}),
    )
    .unwrap();
    (temp, store, gcode, context)
}

fn run_record(store: &Store, gcode: &Path, prepared: Option<&Value>) -> String {
    let id = "run-test";
    let record = json!({"schema": "3dp/capture-run/1", "id": id, "state": "captured", "outcome": "complete",
        "gcode": store.blob(gcode).unwrap(), "input_matches": prepared.map_or(vec![], |p| vec![p["record"].clone()]),
        "quality": {}, "meta": {"first_seen": stamp()}});
    write(&store.root.join("runs").join(id).join("run.json"), &record).unwrap();
    id.into()
}

#[test]
fn originals_are_hash_bound_and_observations_match_specimen() {
    let (temp, store, gcode, context) = fixture();
    let prepared = store.prepare(&gcode, &context, &[], None).unwrap();
    let run = run_record(&store, &gcode, Some(&prepared));
    let photo = temp.join("photo.heic");
    fs::write(&photo, b"original EXIF bytes, never decoded or resized").unwrap();
    let records = store
        .attach(
            &run,
            "part-01",
            "on-bed",
            "overview",
            std::slice::from_ref(&photo),
            "",
        )
        .unwrap();
    assert_eq!(records[0]["original"]["sha256"], sha(&photo).unwrap());
    assert_eq!(
        store
            .attach(&run, "wrong-object", "on-bed", "top", &[photo], "")
            .unwrap_err()
            .code,
        "specimen_mismatch"
    );
    let observation = temp.join("measure.json");
    write(
        &observation,
        &json!({"schema": "3dp/print-observation/1", "observations": [{
        "feature": "wall width", "kind": "dimension", "method": "caliper", "value": 10.03,
        "unit": "mm", "uncertainty": 0.02, "photos": [records[0]["id"]]}]}),
    )
    .unwrap();
    store.observe(&run, "part-01", &observation).unwrap();
    let dataset = store.dataset().unwrap();
    assert_eq!(dataset["rows"][0]["validation_group"], "production-part");
    assert_eq!(dataset["rows"].as_array().unwrap().len(), 1);
    let blob = resolve_ref(&records[0]["original"], &store.root).unwrap();
    fs::write(blob, b"changed").unwrap();
    assert_eq!(
        store.verify_run(&run).unwrap_err().code,
        "capture_artifact_changed"
    );
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn prepared_inputs_follow_hashed_assets_and_selection_is_explicit() {
    let (temp, store, gcode, context) = fixture();
    let asset = temp.join("model.stl");
    fs::write(&asset, b"model").unwrap();
    write(
        &temp.join("slice-record.json"),
        &json!({"model": {"path": "model.stl", "sha256": sha(&asset).unwrap()},
        "absent": {"path": "absent.3mf", "sha256": "a".repeat(64)}}),
    )
    .unwrap();
    let first = store.prepare(&gcode, &context, &[], None).unwrap();
    assert_eq!(first["assets"].as_array().unwrap().len(), 2);
    assert_eq!(
        first["unavailable_referenced_assets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let second = store.prepare(&gcode, &context, &[], None).unwrap();
    let run = run_record(&store, &gcode, Some(&first));
    let run_path = store.run_path(&run).unwrap().join("run.json");
    let mut record = read(&run_path).unwrap();
    record["input_matches"] = json!([first["record"], second["record"]]);
    write(&run_path, &record).unwrap();
    assert!(store.context(&run).unwrap().is_none());
    store.bind(&run, second["id"].as_str().unwrap()).unwrap();
    assert_eq!(
        store.context(&run).unwrap().unwrap()["project"],
        "production-part"
    );
    assert_eq!(
        store
            .bind(&run, first["id"].as_str().unwrap())
            .unwrap_err()
            .code,
        "input_already_selected"
    );
    fs::write(&asset, b"different model").unwrap();
    assert_eq!(
        store.prepare(&gcode, &context, &[], None).unwrap_err().code,
        "input_changed"
    );
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn prospective_prediction_comparison_refuses_retroactive_registration() {
    let (temp, store, gcode, context) = fixture();
    let report = temp.join("simulation.json");
    write(
        &report,
        &json!({"gcode": {"sha256": sha(&gcode).unwrap()}, "dimensions": {"warp_mm": 0.4}}),
    )
    .unwrap();
    let prepared = store.prepare(&gcode, &context, &[], Some(&report)).unwrap();
    let run = run_record(&store, &gcode, Some(&prepared));
    let observation = temp.join("measure.json");
    write(
        &observation,
        &json!({"schema": "3dp/print-observation/1", "observations": [{
        "feature": "base lift", "kind": "warp", "method": "scaled photo", "value": 0.6,
        "unit": "mm", "uncertainty": 0.1,
        "prediction": {"pointer": "/dimensions/warp_mm", "unit": "mm"}}]}),
    )
    .unwrap();
    store.observe(&run, "part-01", &observation).unwrap();
    let compared = learning::compare(&store, &run, None).unwrap();
    assert!((compared["rows"][0]["baseline_residual"].as_f64().unwrap() + 0.2).abs() < 1e-10);
    let path = store.run_path(&run).unwrap().join("run.json");
    let mut record = read(&path).unwrap();
    record["meta"]["first_seen"]["unix_ns"] = json!(0);
    write(&path, &record).unwrap();
    assert_eq!(
        learning::compare(&store, &run, None).unwrap_err().code,
        "retrospective_prediction"
    );
    fs::remove_dir_all(temp).unwrap();
}
