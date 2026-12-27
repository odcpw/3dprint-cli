use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::Path;
use threedp_rs::spatial;

#[test]
fn bounded_spatial_analysis_checks_embedded_project_and_wrong_tool() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let root = std::env::temp_dir().join(format!("3dp-rs-spatial-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let gcode = root.join("plate_1.gcode");
    fs::write(
        &gcode,
        concat!(
            ";LAYER_CHANGE\n;WIDTH:0.42\n;HEIGHT:0.2\nG90\nM83\nT0\n",
            "G1 X0 Y0 Z0.2\nG1 X10 Y0 E1 ;FEATURE:Outer wall\nG1 X10 Y10 E1\n"
        ),
    )
    .unwrap();
    let project = root.join("plate_1.3mf");
    let mut archive = zip::ZipWriter::new(fs::File::create(&project).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    archive
        .start_file("Metadata/plate_1.gcode", options)
        .unwrap();
    archive.write_all(&fs::read(&gcode).unwrap()).unwrap();
    archive
        .start_file("Metadata/project_settings.config", options)
        .unwrap();
    archive
        .write_all(br#"{"nozzle_diameter":[0.4],"layer_height":"0.2"}"#)
        .unwrap();
    archive.finish().unwrap();

    for (tool, passed, wrong) in [(0, true, 0), (1, false, 44)] {
        let expectations = json!({"schema":"3dp/toolpath-expectations/1","zones":[{
            "name":"front","box_mm":[[-1,-1,0],[11,1,1]],"tool":tool,"min_samples":10
        }]});
        spatial::validate_expectations(&expectations).unwrap();
        let result = spatial::analyze(
            &gcode,
            Some(&expectations),
            Some(&project),
            2_000_000,
            5_000_000,
            &repo.join("rust-port/src/spatial.rs"),
        )
        .unwrap();
        assert_eq!(result["schema"], "3dp/toolpaths/1");
        assert_eq!(result["complete_explicit_paths"], true);
        assert_eq!(result["issue_count"], 0);
        assert_eq!(result["model_by_tool"]["0"]["segments"], 2);
        assert_eq!(result["model_by_tool"]["0"]["extrusion_mm"], 2.0);
        assert_eq!(
            result["model_by_tool"]["0"]["bounds_mm"],
            json!([[0.0, 0.0, 0.2], [10.0, 10.0, 0.2]])
        );
        assert_eq!(result["extrusion_mm_by_role_tool"]["Outer wall:0"], 2.0);
        assert_eq!(result["spatial_samples"], 80);
        assert_eq!(result["lines_analyzed"], 9);
        assert_eq!(result["zones"][0]["samples_by_tool"]["0"], 44);
        assert_eq!(result["zones"][0]["wrong_samples"], wrong);
        assert_eq!(result["zones"][0]["passed"], passed);
        assert_eq!(result["spatially_verified"], passed);
        assert_eq!(result["project"]["matches_analyzed_gcode"], true);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn retained_slicer_paths_keep_fixed_model_counts_and_bounds() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for (name, lines, samples, segments, extrusion, bounds, macros) in [
        (
            "run-qidi",
            6984,
            108047,
            2943,
            725.14528,
            json!([[125.21, 125.21, 0.2], [144.79, 144.79, 9.96]]),
            json!({"PRINT_START":1,"TIMELAPSE_TAKE_FRAME":62,"UNLOAD_FILAMENT":1,"PRINT_END":1}),
        ),
        (
            "run-cube",
            6334,
            109189,
            3059,
            730.99263,
            json!([[125.21, 125.21, 0.2], [144.79, 144.79, 9.96]]),
            json!({"PRINT_START":1,"UNLOAD_FILAMENT":1,"PRINT_END":1}),
        ),
        (
            "big-qidi",
            16428,
            3025056,
            13405,
            21098.6628,
            json!([[60.21, 60.21, 0.2], [209.79, 209.79, 4.04]]),
            json!({"PRINT_START":1,"TIMELAPSE_TAKE_FRAME":25,"UNLOAD_FILAMENT":1,"PRINT_END":1}),
        ),
    ] {
        let gcode = repo.join(format!(
            "assets/slicer-tests/{name}/plate_1.gcode"
        ));
        assert!(gcode.is_file(), "missing retained G-code: {name}");
        let result = spatial::analyze(
            &gcode,
            None,
            None,
            2_000_000,
            5_000_000,
            &repo.join("rust-port/src/spatial.rs"),
        )
        .unwrap();
        assert_eq!(result["complete_explicit_paths"], true, "{name}");
        assert_eq!(result["issue_count"], 0, "{name}");
        assert_eq!(result["lines_analyzed"], lines, "{name}");
        assert_eq!(result["spatial_samples"], samples, "{name}");
        assert_eq!(result["model_by_tool"]["0"]["segments"], segments, "{name}");
        assert!(
            (result["model_by_tool"]["0"]["extrusion_mm"]
                .as_f64()
                .unwrap()
                - extrusion)
                .abs()
                < 1e-5,
            "{name}"
        );
        assert_eq!(result["model_by_tool"]["0"]["bounds_mm"], bounds, "{name}");
        assert_eq!(result["opaque_firmware_macros"], macros, "{name}");
        assert_eq!(result["spatially_verified"], false, "{name}");
        assert_eq!(result["zones"], json!([]), "{name}");
        assert!(
            result["extrusion_mm_by_role_tool"]["Bridge:0"]
                .as_f64()
                .unwrap()
                > 0.0,
            "{name}"
        );
    }
}
