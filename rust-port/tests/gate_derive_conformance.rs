use serde_json::Value;
use std::fs;

#[test]
fn qidi_total_weight_includes_exchange_waste_and_beats_used_footer() {
    let root = std::env::temp_dir().join(format!("3dp-qidi-mass-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let total = "; total filament weight [g] : 39.30,0.90,0.50\n";
    let used = "; total filament used [g] = 38.03, 0, 0.44, 0.14\n";
    for body in [format!("{total}{used}"), format!("{used}{total}")] {
        let file = root.join("mass.gcode");
        fs::write(&file, body).unwrap();
        let actual = threedp_rs::gate_derive::derive(&file).unwrap();
        assert!((actual["grams"].as_f64().unwrap() - 40.7).abs() < 1e-9);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn gate_rederivation_matches_saved_gcode_and_motion_modes() {
    let root = std::env::temp_dir().join(format!("3dp-rs-gate-derive-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let fixture: Value = serde_json::from_str(include_str!("fixtures/gate_derive.json")).unwrap();
    for (name, value) in fixture.as_object().unwrap() {
        fs::write(
            root.join(format!("{name}.gcode")),
            value["gcode"].as_str().unwrap(),
        )
        .unwrap();
        let actual = threedp_rs::gate_derive::derive(&root.join(format!("{name}.gcode"))).unwrap();
        assert_eq!(actual, value["expected"], "{name}");
    }
    fs::remove_dir_all(root).unwrap();
}
