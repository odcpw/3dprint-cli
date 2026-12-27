use std::fs;

use serde_json::{Value, json};
use threedp_rs::capture::agent::{Recorder, RecorderOptions};
use threedp_rs::capture::journal::{JournalLines, paths};
use threedp_rs::capture::store::read;

#[test]
fn active_events_are_written_once_and_finalized_journals_verify() {
    let root = std::env::temp_dir().join(format!("3dp-capture-recorder-{}", uuid::Uuid::new_v4()));
    let options = RecorderOptions {
        root: root.clone(),
        printer: "http://127.0.0.1:7125".into(),
        camera_origin: None,
        cooldown_s: 0.0,
        camera_interval_s: 0.0,
        min_free_bytes: 0,
        reconnect_s: 0.01,
        anchor_s: 30.0,
        motion_trace: false,
        api_key: None,
    };
    let mut recorder = Recorder::new(options).unwrap();
    recorder
        .status_update(
            json!({"print_stats": {"state": "printing", "filename": "test.gcode",
        "print_duration": 0, "total_duration": 0}}),
            Some(10.0),
            false,
            false,
        )
        .unwrap();
    let id = recorder.run.as_ref().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    recorder
        .status_update(
            json!({"extruder": {"temperature": 200.00149}}),
            Some(10.1),
            false,
            false,
        )
        .unwrap();
    recorder
        .status_update(
            json!({"print_stats": {"state": "complete", "total_duration": 10}}),
            Some(20.0),
            false,
            false,
        )
        .unwrap();
    let mut finalized = recorder.housekeeping().unwrap().unwrap();
    recorder.finalize_journals(&mut finalized).unwrap();
    let run_path = root.join("runs").join(&id);
    let record = read(&run_path.join("run.json")).unwrap();
    assert_eq!(record["state"], "captured");
    assert_eq!(record["quality"]["invalid_journal_lines"], json!([]));
    let mut rows = Vec::<Value>::new();
    for path in paths(&run_path.join("telemetry")).unwrap() {
        for line in JournalLines::open(&path).unwrap() {
            rows.push(serde_json::from_slice(&line.unwrap()).unwrap());
        }
    }
    assert_eq!(
        rows.iter()
            .filter(|row| row["kind"] == "status_delta" && row["payload"]["extruder"].is_object())
            .count(),
        1
    );
    assert_eq!(
        rows.iter().filter(|row| row["kind"] == "run_start").count(),
        1
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["kind"] == "capture_end")
            .count(),
        1
    );
    assert_eq!(record["telemetry"].as_array().unwrap().len(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn recorder_refuses_non_origin_urls_and_negative_intervals() {
    let root = std::env::temp_dir().join(format!("3dp-capture-url-{}", uuid::Uuid::new_v4()));
    let mut options = RecorderOptions {
        root,
        printer: "http://printer:7125/printer/objects/query".into(),
        camera_origin: None,
        cooldown_s: 600.0,
        camera_interval_s: 5.0,
        min_free_bytes: 0,
        reconnect_s: 10.0,
        anchor_s: 30.0,
        motion_trace: false,
        api_key: None,
    };
    assert_eq!(options.validate().unwrap_err().code, "invalid_printer_url");
    options.printer = "http://printer:7125".into();
    options.camera_interval_s = -1.0;
    assert_eq!(options.validate().unwrap_err().code, "invalid_interval");
    options.camera_interval_s = 5.0;
    options.camera_origin = Some("http://different:80".into());
    assert_eq!(
        options.validate().unwrap_err().code,
        "invalid_camera_origin"
    );
}
