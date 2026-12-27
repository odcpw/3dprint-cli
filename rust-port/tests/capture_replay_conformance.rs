use std::fs;

use serde_json::{Value, json};
use threedp_rs::capture::journal::Journal;
use threedp_rs::capture::replay::ReplayTimeline;
use threedp_rs::capture::replay::replay;
use threedp_rs::capture::store::{Store, reference, stamp, write};

#[test]
fn native_timeline_matches_saved_python_eventtime_reference() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/capture/replay_timeline.json")).unwrap();
    let root = std::env::temp_dir().join(format!("3dp-capture-timeline-{}", uuid::Uuid::new_v4()));
    let store = Store::new(&root).unwrap();
    let source = root.join("part.gcode");
    fs::write(&source, fixture["gcode"].as_str().unwrap()).unwrap();
    let run = "run-reference";
    let base = store.root.join("runs").join(run);
    let mut journal = Journal::new(base.join("telemetry")).unwrap();
    for (index, event) in fixture["events"].as_array().unwrap().iter().enumerate() {
        let mut meta = json!({});
        if let Some(clock) = event.get("printer_eventtime_s").filter(|v| !v.is_null()) {
            meta["printer_eventtime_s"] = clock.clone();
        }
        journal
            .append(
                &json!({"schema": "3dp/capture-event/1", "session": "session-reference",
            "seq": index + 1, "kind": event["kind"], "payload": event["payload"], "meta": meta}),
            )
            .unwrap();
    }
    journal.close().unwrap();
    let telemetry = journal
        .created_paths()
        .iter()
        .map(|path| reference(path, &store.root).unwrap())
        .collect::<Vec<_>>();
    write(&base.join("run.json"), &json!({"schema": "3dp/capture-run/1", "id": run,
        "state": "captured", "outcome": "complete", "gcode": store.blob(&source).unwrap(),
        "input_matches": [], "telemetry": telemetry, "quality": {}, "meta": {"first_seen": stamp()}})).unwrap();
    let timeline = ReplayTimeline::load(&store, run).unwrap();
    let rows: Vec<_> = timeline
        .rows
        .iter()
        .map(|r| {
            json!({"time_s": r.time_s, "values": r.values,
        "state": r.state, "layer": r.layer, "session": r.session, "seq": r.seq})
        })
        .collect();
    let anchors: Vec<_> = timeline
        .anchors
        .iter()
        .map(|a| json!({"byte": a.byte, "time_s": a.time_s}))
        .collect();
    assert_eq!(json!(rows), fixture["expected"]["rows"]);
    assert_eq!(json!(anchors), fixture["expected"]["anchors"]);
    assert_eq!(json!(timeline.pauses), fixture["expected"]["pauses"]);
    assert_eq!(json!(timeline.gaps), fixture["expected"]["gaps"]);
    assert_eq!(timeline.configuration, fixture["expected"]["configuration"]);
    let mut report = timeline.report();
    report.as_object_mut().unwrap().remove("gcode");
    report.as_object_mut().unwrap().remove("telemetry");
    assert_eq!(report, fixture["expected"]["report"]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn completed_capture_replays_deposited_toolpath_with_observed_conditions() {
    let root = std::env::temp_dir().join(format!("3dp-capture-sim-{}", uuid::Uuid::new_v4()));
    let store = Store::new(&root).unwrap();
    let gcode = "G90\nM83\nT0\nG92 E0\n; support_top_z_distance = 0.2\n; CHANGE_LAYER\n; LAYER_HEIGHT: 0.2\n; LINE_WIDTH: 0.4\n; FEATURE: Outer wall\nG1 X0 Y0 Z0.2 F600\nG1 X10 Y0 E0.4 F600\nG1 X10 Y10 E0.4\nG1 X0 Y10 E0.4\nG1 X0 Y0 E0.4\n";
    let source = root.join("print.gcode");
    fs::write(&source, gcode).unwrap();
    let run = "deposited-run";
    let base = store.root.join("runs").join(run);
    let mut journal = Journal::new(base.join("telemetry")).unwrap();
    let events = [
        json!({"print_stats": {"state": "printing"}, "virtual_sdcard": {"file_position": 0},
            "extruder": {"temperature": 210.0, "pressure_advance": 0.02},
            "heater_bed": {"temperature": 60.0}, "fan": {"speed": 0.2},
            "gcode_move": {"speed_factor": 1.0, "extrude_factor": 1.0}}),
        json!({"print_stats": {"state": "printing"}, "virtual_sdcard": {"file_position": gcode.len()/2},
            "extruder": {"temperature": 208.0}, "fan": {"speed": 0.4}}),
        json!({"print_stats": {"state": "complete"}, "virtual_sdcard": {"file_position": gcode.len()},
            "extruder": {"temperature": 205.0}}),
    ];
    for (index, payload) in events.into_iter().enumerate() {
        journal
            .append(&json!({"schema": "3dp/capture-event/1", "session": "one",
            "seq": index+1, "kind": "status_snapshot", "payload": payload,
            "meta": {"printer_eventtime_s": 100.0 + index as f64}}))
            .unwrap();
    }
    journal.close().unwrap();
    let telemetry = journal
        .created_paths()
        .iter()
        .map(|path| reference(path, &store.root).unwrap())
        .collect::<Vec<_>>();
    write(&base.join("run.json"), &json!({"schema": "3dp/capture-run/1", "id": run,
        "state": "captured", "outcome": "complete", "gcode": store.blob(&source).unwrap(),
        "input_matches": [], "telemetry": telemetry, "quality": {}, "meta": {"first_seen": stamp()}})).unwrap();
    let output = root.join("replay-output");
    let payload = replay(&store, run, &output, None, None, "field").unwrap();
    assert_eq!(payload["purpose"], "retrospective_diagnosis");
    let report: Value =
        serde_json::from_slice(&fs::read(output.join("simulation.json")).unwrap()).unwrap();
    assert_eq!(report["prediction_kind"], "retrospective_replay");
    assert!(
        report["observed_condition_usage"]
            .as_object()
            .is_some_and(|uses| !uses.is_empty())
    );
    assert_eq!(report["replay"]["run"], run);
    assert!(output.join("replay.json").is_file());
    assert_eq!(
        replay(&store, run, &output, None, None, "field")
            .unwrap_err()
            .code,
        "output_exists"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn replay_preserves_m400_zero_additional_time_and_finite_feed() {
    use threedp_rs::sim_engine::process::{Kind, MotionMachine, Parser, timed};
    let root = std::env::temp_dir().join(format!("3dp-m400-replay-{}", uuid::Uuid::new_v4()));
    let store = Store::new(&root).unwrap();
    let gcode =
        "G90\nM83\nT0\n; FEATURE: Outer wall\nG1 X0 Y0 Z0.2 F600\nG1 X10 E0.4\nM400\nG1 X20 E0.4\n";
    let source = root.join("barrier.gcode");
    fs::write(&source, gcode).unwrap();
    let run = "barrier-run";
    let base = store.root.join("runs").join(run);
    let mut journal = Journal::new(base.join("telemetry")).unwrap();
    for (i, (byte, time, state)) in [(0, 100., "printing"), (gcode.len(), 108., "complete")]
        .into_iter()
        .enumerate()
    {
        journal.append(&json!({"schema":"3dp/capture-event/1","session":"barrier","seq":i+1,"kind":"status_snapshot","payload":{"print_stats":{"state":state},"virtual_sdcard":{"file_position":byte},"extruder":{"temperature":220.}},"meta":{"printer_eventtime_s":time}})).unwrap();
    }
    journal.close().unwrap();
    let telemetry = journal
        .created_paths()
        .iter()
        .map(|p| reference(p, &store.root).unwrap())
        .collect::<Vec<_>>();
    write(&base.join("run.json"), &json!({"schema":"3dp/capture-run/1","id":run,"state":"captured","outcome":"complete","gcode":store.blob(&source).unwrap(),"input_matches":[],"telemetry":telemetry,"quality":{},"meta":{"first_seen":stamp()}})).unwrap();
    let mut timeline = ReplayTimeline::load(&store, run).unwrap();
    let mut parser = Parser::new(1., 0.01, 100).unwrap();
    let mut moves = vec![];
    for (i, line) in gcode.lines().enumerate() {
        moves.extend(parser.consume(i + 1, line).unwrap());
    }
    let machine = MotionMachine {
        square_corner_velocity_mm_s: 5.,
        default_accel_mm_s2: 10.,
        max_accel_mm_s2: Some(10.),
        max_velocity_mm_s: Some(10.),
        minimum_cruise_ratio: 0.,
        macro_seconds: Default::default(),
    };
    let moves = timed(moves, &machine);
    timeline.bind(&moves).unwrap();
    let aligned = timeline.align(&moves).unwrap();
    assert_eq!(aligned.len(), moves.len());
    let barrier = aligned
        .iter()
        .find(|m| m.move_data.kind == Kind::Barrier)
        .unwrap();
    assert_eq!(barrier.duration_s, 0.);
    assert_eq!(barrier.profile_scale, 0.);
    assert!(barrier.move_data.feed_mm_s.is_some_and(f64::is_finite));
    assert!(aligned.iter().all(|m| m.started_s.is_finite()
        && m.duration_s.is_finite()
        && m.profile_scale.is_finite()));
    assert!(
        (aligned
            .iter()
            .map(|m| m.move_data.extrusion_mm)
            .sum::<f64>()
            - 0.8)
            .abs()
            < 1e-12
    );
    fs::remove_dir_all(root).unwrap();
}
