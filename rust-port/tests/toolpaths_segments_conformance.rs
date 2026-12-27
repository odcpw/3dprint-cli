use serde_json::Value;
use threedp_rs::toolpaths::Parser;

#[test]
fn deposited_paths_match_saved_coordinates_beads_and_extrusion() {
    let gcode = include_str!("fixtures/toolpaths_segments.gcode");
    let expected: Value =
        serde_json::from_str(include_str!("fixtures/toolpaths_segments.json")).unwrap();
    let mut parser = Parser::new(0.25, 0.01, 2_000_000).unwrap();
    let mut actual = Vec::new();
    for (index, line) in gcode.lines().enumerate() {
        actual.extend(parser.consume(index + 1, line).unwrap());
    }
    assert_eq!(actual.len(), expected["segments"].as_array().unwrap().len());
    for (index, (actual, expected)) in actual
        .iter()
        .zip(expected["segments"].as_array().unwrap())
        .enumerate()
    {
        for (name, number) in [
            ("line", actual.line),
            ("layer", actual.layer),
            ("tool", actual.tool as usize),
        ] {
            assert_eq!(
                expected[name].as_u64(),
                Some(number as u64),
                "{index} {name}"
            );
        }
        assert_eq!(actual.role, expected["role"], "{index} role");
        for (name, point) in [("start", actual.start), ("end", actual.end)] {
            for (axis, value) in point.iter().enumerate() {
                assert!(
                    (value - expected[name][axis].as_f64().unwrap()).abs() < 1e-8,
                    "{index} {name} {axis}"
                );
            }
        }
        for (name, value) in [
            ("extrusion_mm", Some(actual.extrusion_mm)),
            ("width_mm", actual.width_mm),
            ("height_mm", actual.height_mm),
        ] {
            assert!(
                (value.unwrap() - expected[name].as_f64().unwrap()).abs() < 1e-8,
                "{index} {name}"
            );
        }
    }
    assert_eq!(Value::Array(parser.issues), expected["issues"]);
    assert_eq!(
        parser.issue_count,
        expected["issue_count"].as_u64().unwrap() as usize
    );
    assert_eq!(
        serde_json::to_value(parser.role_counts).unwrap(),
        expected["role_counts"]
    );
}
