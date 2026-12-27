use serde_json::json;
use std::fs;
use threedp_rs::{evidence, print_intel};

#[test]
fn reports_actual_colour_overlap_support_and_surface_feed() {
    let root = std::env::temp_dir().join(format!("3dp-intel-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let gcode = root.join("plate_1.gcode");
    fs::write(
        &gcode,
        "G90\nM83\nT0\nG1 X0 Y0 Z0.2 F3000\n; CHANGE_LAYER\n; FEATURE: Outer wall\nG1 X10 Y0 E1 F1200\nT1\nG1 X10 Y10 F3000\n; FEATURE: Outer wall\nG1 X20 Y10 E1 F1800\n; FEATURE: Support interface\nG1 X30 Y10 E1 F600\n",
    )
    .unwrap();
    let actual = evidence::artifact(&gcode).unwrap();
    evidence::write_json(
        &root.join("summary.json"),
        &json!({"schema":"3dp/slice-bundle/1","gcode":{"path":"plate_1.gcode","sha256":actual.sha256}}),
    )
    .unwrap();

    let report = print_intel::analyse(&root).unwrap();
    assert_eq!(report["colour"]["model_tools"], json!([0, 1]));
    assert_eq!(report["colour"]["layers_with_multiple_model_tools"], 1);
    assert_eq!(report["colour"]["gcode_tool_changes"], 1);
    assert_eq!(
        report["deposition"]["by_role"]["Outer wall"]["gcode_feed_mm_s"]["p10"],
        20.0
    );
    assert_eq!(
        report["deposition"]["by_role"]["Outer wall"]["gcode_feed_mm_s"]["p90"],
        30.0
    );
    assert_eq!(report["support"]["path_length_mm"], 10.0);
    assert_eq!(report["deposition"]["complete_explicit_paths"], true);

    fs::remove_file(root.join("summary.json")).unwrap();
    fs::write(root.join("summary.json"), r#"{"gcode":{"sha256":"stale"}}"#).unwrap();
    assert_eq!(print_intel::analyse(&root).unwrap_err().exit_code, 5);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn declared_modelled_support_is_counted_as_support_not_model() {
    let root = std::env::temp_dir().join(format!("3dp-intel-support-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("plate_1.gcode"),
        "G90\nM83\nT0\nG1 X0 Y0 Z0.2 F3000\n; CHANGE_LAYER\n; FEATURE: Outer wall\nEXCLUDE_OBJECT_START NAME=pin-supports_id_1_copy_0\nG1 X10 Y0 E1 F1200\nEXCLUDE_OBJECT_END NAME=pin-supports_id_1_copy_0\nEXCLUDE_OBJECT_START NAME=model_id_0_copy_0\nG1 X10 Y10 E1 F1200\nEXCLUDE_OBJECT_END NAME=model_id_0_copy_0\n").unwrap();
    let context = root.join("context.json");
    fs::write(
        &context,
        json!({"sacrificial_support_objects":["pin-supports_id_1_copy_0"]}).to_string(),
    )
    .unwrap();
    let plain = print_intel::analyse(&root).unwrap();
    assert_eq!(plain["support"]["path_length_mm"], 0.0);
    assert_eq!(
        plain["support"]["possible_sacrificial_objects"][0]["name"],
        "pin-supports_id_1_copy_0"
    );
    assert_eq!(plain["focus"][0]["kind"], "support_identity");
    let marked = print_intel::analyse_with_context(&root, Some(&context)).unwrap();
    assert_eq!(marked["support"]["path_length_mm"], 10.0);
    assert_eq!(marked["support"]["sacrificial_path_length_mm"], 10.0);
    assert_eq!(marked["deposition"]["by_role"]["Support"]["paths"], 1);
    assert_eq!(marked["deposition"]["by_role"]["Outer wall"]["paths"], 1);
    assert_eq!(marked["support"]["possible_sacrificial_objects"], json!([]));
    fs::write(
        &context,
        json!({"sacrificial_support_objects":["wrong"]}).to_string(),
    )
    .unwrap();
    assert_eq!(
        print_intel::analyse_with_context(&root, Some(&context))
            .unwrap_err()
            .code,
        "support_object_missing"
    );
    fs::remove_dir_all(root).unwrap();
}
