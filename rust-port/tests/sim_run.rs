use std::path::PathBuf;
use threedp_rs::evidence;
use threedp_rs::sim_engine::input;
use threedp_rs::sim_engine::run::{OutputOptions, SimOptions, run};
use threedp_rs::simulation::mesh;

#[test]
fn fabricated_hash_bound_study_cannot_raise_capability_or_optimizer_eligibility() {
    use serde_json::{Value, json};
    use threedp_rs::sim_engine::run::{calibration_policy, implementation_signature};
    use threedp_rs::simulation::study;

    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sim_simple.gcode");
    let root = std::env::temp_dir().join(format!("3dp-false-calibration-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let write = |name: &str, value: &Value| {
        let path = root.join(name);
        std::fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        json!(evidence::artifact(&path).unwrap())
    };
    let context = json!({"printer":"qidi-q2","material":"PLA",
        "spool":"synthetic-test","nozzle_mm":0.4});
    let options = SimOptions {
        context: context.clone(),
        features: Some(json!([{"id":"length","kind":"extent","axis":0}])),
        thermal: "lumped".into(),
        ambient_c: Some(35.0),
        ..SimOptions::default()
    };
    let baseline = run(&source, &options).unwrap().report;
    let model = input::load_model(
        &options.root,
        None,
        None,
        &context,
        &implementation_signature(),
        &calibration_policy(&options.root).unwrap(),
    )
    .unwrap();
    let resonance = model["motion"]["resonance_x_hz"].as_f64().unwrap();
    let input_ref = write("study-input.json", &json!({"cases":[{}]}));
    let rows = ["fit-a", "fit-b", "validation-a", "validation-b"].map(|group| {
        json!({"group":group,"split":if group.starts_with("fit") {"fit"} else {"validation"},
            "predicted":10.0,"measured":10.0,"uncertainty":0.1})
    });
    let scope = study::identity(&context);
    let validation = write(
        "study.json",
        &json!({
            "status":"validated_candidate","scope":scope,"input":input_ref,
            "evidence":[],"reasons":[],"implementation":implementation_signature(),
            "physics_profiles":[],"parameters":[{"path":"motion.resonance_x_hz",
                "value":resonance,"at_bound":false}],
            "rows":rows,"baseline_rows":rows,"feature_validation":{},
            "operating_envelope":baseline["operating_envelope"],
            "numerical_mode":baseline["numerical_mode"],
            "feature_definitions":{}
        }),
    );
    let calibration = root.join("calibration.json");
    std::fs::write(
        &calibration,
        serde_json::to_vec(&json!({
            "schema":"3dp/sim-calibration/1","scope":scope,
            "model":model["_sources"]["model"],"validation":validation,
            "parameters":{"motion.resonance_x_hz":resonance}
        }))
        .unwrap(),
    )
    .unwrap();
    let report = run(
        &source,
        &SimOptions {
            calibration: Some(calibration),
            ..options
        },
    )
    .unwrap()
    .report;
    assert_eq!(
        report["model"]["calibration_overrides"]["motion.resonance_x_hz"],
        json!(resonance)
    );
    assert_eq!(report["model"]["validation"]["validated"], false);
    assert_eq!(report["model"]["calibrated"], false);
    let reasons = report["model"]["validation"]["reasons"].as_array().unwrap();
    assert!(
        reasons.contains(&json!("verified_observation_lineage_missing")),
        "{reasons:?}"
    );
    assert!(
        reasons.contains(&json!("validation_rows_not_rederived")),
        "{reasons:?}"
    );
    assert_eq!(report["optimizer_eligibility"]["eligible"], false);
    assert!(
        report["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .all(|cap| cap["level"] != "L3 calibrated")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn final_scope_downgrade_cannot_leave_a_calibrated_capability_label() {
    use serde_json::json;
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sim_simple.gcode");
    let options = SimOptions {
        thermal: "lumped".into(),
        dynamics: false,
        ambient_c: Some(35.),
        features: Some(json!([{"id":"length","kind":"extent","axis":0}])),
        ..SimOptions::default()
    };
    let baseline = run(&source, &options).unwrap().report;
    let mut model = input::load_model(
        &options.root,
        None,
        None,
        &json!({}),
        &json!({}),
        &json!({}),
    )
    .unwrap();
    // Inject the post-admission status at the documented model-value boundary.
    // This exercises real simulation/report finalization, not physical evidence
    // or calibration-file admission (which has separate conformance tests).
    model["calibrated"] = json!(true);
    model["_overridden"] = json!({"motion.resonance_x_hz":model["motion"]["resonance_x_hz"]});
    model["_validation"] = json!({
        "validated":true,"reasons":[],
        "operating_envelope":baseline["operating_envelope"],
        "numerical_mode":baseline["numerical_mode"],
        "feature_definitions":{"length":[{"kind":"extent","axis":0}]}
    });
    for scenario in ["in_scope", "operating_range", "feature", "numerical_mode"] {
        let mut candidate = model.clone();
        match scenario {
            "operating_range" => {
                assert!(
                    !baseline["operating_envelope"]
                        .as_object()
                        .unwrap()
                        .is_empty()
                );
                candidate["_validation"]["operating_envelope"] = json!({});
            }
            "feature" => candidate["_validation"]["feature_definitions"] = json!({}),
            "numerical_mode" => {
                candidate["_validation"]["numerical_mode"]["thermal"] = json!("field")
            }
            _ => {}
        }
        let report = run(
            &source,
            &SimOptions {
                model_value: Some(candidate),
                ..options.clone()
            },
        )
        .unwrap()
        .report;
        let in_scope = scenario == "in_scope";
        assert_eq!(report["model"]["calibrated"], in_scope, "{scenario}");
        assert_eq!(
            report["model"]["validation"]["validated"], in_scope,
            "{scenario}"
        );
        let ringing = report["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|cap| cap["id"] == "ringing")
            .unwrap();
        assert_eq!(
            ringing["level"],
            if in_scope {
                "L3 calibrated"
            } else {
                "L1 verified"
            },
            "{scenario}"
        );
        let original = baseline["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|cap| cap["id"] == "ringing")
            .unwrap();
        for field in [
            "model",
            "equation",
            "validation",
            "sources",
            "photo_calibration",
        ] {
            assert_eq!(ringing[field], original[field], "{scenario}: {field}");
        }
        assert_eq!(
            report["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w["code"] == "calibration_outside_scope"),
            !in_scope
        );
        if !in_scope {
            assert!(
                report["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|cap| cap["level"] != "L3 calibrated")
            );
        }
    }
}

#[test]
fn observed_ambient_updates_existing_hotends_and_the_template() {
    use threedp_rs::physics::hotend::RadiusPosition;
    use threedp_rs::sim_engine::{
        engine::Engine,
        process::{Parser, TimedMove},
    };
    let model: toml::Value =
        toml::from_str(include_str!("../../profiles/sim/q2-pla-generic.toml")).unwrap();
    let make_engine = |ambient| {
        Engine::new(
            serde_json::to_value(&model).unwrap(),
            serde_json::json!({}),
            ambient,
            Some(55.0),
            &Default::default(),
            None,
            0.5,
            0.1,
            100,
            true,
            "lumped",
        )
        .unwrap()
    };
    let mut engine = make_engine(25.0);
    let mut parser = Parser::new(0.25, 0.01, 100).unwrap();
    let mut last_move = None;
    for (line, code) in ["T0", "M83", "M104 S220", "G1 E1 F60", "T1", "G1 E1 F60"]
        .iter()
        .enumerate()
    {
        for move_data in parser.consume(line + 1, code).unwrap() {
            let timed = TimedMove {
                move_data,
                started_s: line as f64,
                duration_s: 1.0,
                profile: None,
                direction: [0.0; 3],
            };
            engine.move_one(&timed).unwrap();
            last_move = Some(timed);
        }
    }
    assert_eq!(engine.extruders.len(), 2);
    engine.hotend.as_mut().unwrap().modes(220.0);
    engine
        .apply_observed(
            &mut last_move.unwrap(),
            &serde_json::json!({"ambient_c":55.0}),
        )
        .unwrap();
    let expected =
        make_engine(55.0)
            .hotend
            .unwrap()
            .exit_temperature(20e-9, 220.0, RadiusPosition::Mean);
    assert_eq!(
        engine
            .hotend
            .as_mut()
            .unwrap()
            .exit_temperature(20e-9, 220.0, RadiusPosition::Mean),
        expected
    );
    for unit in engine.extruders.values_mut() {
        assert_eq!(unit.ambient_c, 55.0);
        assert_eq!(
            unit.hotend
                .as_mut()
                .unwrap()
                .exit_temperature(20e-9, 220.0, RadiusPosition::Mean),
            expected
        );
    }
}

#[test]
fn simulation_checks_the_exact_sliced_model_and_gcode() {
    let root = std::env::temp_dir().join(format!("3dp-slice-source-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let gcode = root.join("plate_1.gcode");
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sim_simple.gcode"),
        &gcode,
    )
    .unwrap();
    let model = root.join("model.stl");
    std::fs::write(&model, b"sliced model").unwrap();
    let gcode_sha = evidence::digest(&gcode).unwrap();
    let model_sha = evidence::digest(&model).unwrap();
    assert_eq!(
        input::slice_source(&gcode, &gcode_sha)["status"],
        "unavailable"
    );
    let summary = root.join("summary.json");
    std::fs::write(
        &summary,
        serde_json::json!({"schema":"3dp/slice-bundle/1",
        "gcode":{"sha256":gcode_sha},"source_model":{"path":"model.stl","sha256":model_sha}})
        .to_string(),
    )
    .unwrap();
    let report = run(
        &gcode,
        &SimOptions {
            ambient_c: Some(35.0),
            ..SimOptions::default()
        },
    )
    .unwrap()
    .report;
    assert_eq!(report["slice_source"]["status"], "verified");
    assert_eq!(report["slice_source"]["model"]["sha256"], model_sha);
    std::fs::write(&model, b"changed model").unwrap();
    assert_eq!(input::slice_source(&gcode, &gcode_sha)["status"], "changed");
    let changed_report = run(
        &gcode,
        &SimOptions {
            ambient_c: Some(35.0),
            ..SimOptions::default()
        },
    )
    .unwrap()
    .report;
    assert_eq!(changed_report["slice_source"]["status"], "changed");
    assert!(
        changed_report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning["code"] == "slice_source_unverified")
    );
    assert_eq!(
        input::slice_source(&gcode, "other gcode")["status"],
        "mismatch"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn named_sacrificial_object_is_simulated_as_removable_support() {
    let root = std::env::temp_dir().join(format!("3dp-modelled-support-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let gcode = root.join("plate_1.gcode");
    std::fs::write(&gcode, "M83\nG90\nT0\n; FEATURE: Outer wall\n; Z_HEIGHT: 0.2\n; LAYER_HEIGHT: 0.2\nEXCLUDE_OBJECT_START NAME=pin-supports_id_1_copy_0\nG1 X0 Y0 Z0.2 F9000\nG1 X10 Y0 E0.374 F3000\nEXCLUDE_OBJECT_END NAME=pin-supports_id_1_copy_0\nEXCLUDE_OBJECT_START NAME=model_id_0_copy_0\nG1 X0 Y1 Z0.2 F9000\nG1 X10 Y1 E0.374 F3000\nEXCLUDE_OBJECT_END NAME=model_id_0_copy_0\n").unwrap();
    let options = SimOptions {
        ambient_c: Some(35.0),
        context: serde_json::json!({"sacrificial_support_objects":["pin-supports_id_1_copy_0"]}),
        ..SimOptions::default()
    };
    let mut result = run(&gcode, &options).unwrap();
    assert!(
        result
            .view
            .cls
            .iter()
            .any(|class| threedp_rs::simulation::SUPPORT_CODES.contains(class))
    );
    assert_eq!(
        result.report["analysis"]["sacrificial_support_objects"],
        serde_json::json!(["pin-supports_id_1_copy_0"])
    );
    assert_eq!(
        result.report["analysis"]["model_path_bounds_mm"],
        serde_json::json!([[0.0, 1.0, 0.2], [10.0, 1.0, 0.2]])
    );
    let output = root.join("sim");
    result
        .write_output(&OutputOptions {
            directory: output.clone(),
            force: false,
            no_mesh: false,
            ply: false,
            colour: None,
            mesh_max_elements: 1000,
        })
        .unwrap();
    assert!(output.join("print-removed.mesh").is_file());
    let wrong = SimOptions {
        context: serde_json::json!({"sacrificial_support_objects":["wrong-name"]}),
        ..options
    };
    assert_eq!(
        run(&gcode, &wrong).err().unwrap().code,
        "support_object_missing"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn chamber_heater_off_is_not_zero_degree_air() {
    let root = std::env::temp_dir().join(format!("3dp-chamber-off-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let base = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sim_simple.gcode"),
    )
    .unwrap();
    let gcode = root.join("plate_1.gcode");
    std::fs::write(&gcode, format!("PRINT_START CHAMBER=0\n{base}")).unwrap();
    let off = run(&gcode, &SimOptions::default()).unwrap().report;
    assert_eq!(off["conditions"]["chamber_setpoint_c"], 0.0);
    assert_eq!(off["conditions"]["ambient_c"], 35.0);
    assert_eq!(
        off["conditions"]["ambient_source"],
        "model default (assumption)"
    );
    assert!(
        off["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["code"] == "ambient_assumed")
    );
    std::fs::write(&gcode, format!("PRINT_START CHAMBER=42\n{base}")).unwrap();
    let heating = run(&gcode, &SimOptions::default()).unwrap().report;
    assert_eq!(heating["conditions"]["ambient_c"], 42.0);
    assert_eq!(
        heating["conditions"]["ambient_source"],
        "G-code chamber setpoint (assumption)"
    );
    assert!(
        heating["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["code"] == "ambient_from_setpoint")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn simulated_print_surface_follows_sliced_tool_colours() {
    let root = std::env::temp_dir().join(format!("3dp-two-colours-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let gcode = root.join("plate_1.gcode");
    std::fs::write(&gcode, "; filament_colour = #FF0000;#0000FF\nM83\nG90\nT0\n; FEATURE: Outer wall\n; Z_HEIGHT: 0.2\n; LAYER_HEIGHT: 0.2\nG1 X0 Y0 Z0.2 F9000\nG1 X10 Y0 E0.374 F3000\nT1\nG1 X0 Y3 F9000\nG1 X10 Y3 E0.374 F3000\n").unwrap();
    let mut result = run(
        &gcode,
        &SimOptions {
            ambient_c: Some(35.0),
            ..SimOptions::default()
        },
    )
    .unwrap();
    assert!(result.view.tool.contains(&0));
    assert!(result.view.tool.contains(&1));
    let (surface, header) = mesh::build_print_mesh(
        &result.view,
        Some("#FF0000;#0000FF"),
        mesh::Supports::Keep,
        false,
        6,
        false,
        None,
        None,
    )
    .unwrap();
    assert_eq!(header["tool_colours_linear"].as_array().unwrap().len(), 2);
    assert!(
        surface
            .colour
            .as_chunks::<3>()
            .0
            .iter()
            .any(|rgb| rgb[0] > 0.99 && rgb[1] < 0.01 && rgb[2] < 0.01)
    );
    assert!(
        surface
            .colour
            .as_chunks::<3>()
            .0
            .iter()
            .any(|rgb| rgb[2] > 0.99 && rgb[0] < 0.01 && rgb[1] < 0.01)
    );
    let output = result
        .write_output(&OutputOptions {
            directory: root.join("two-colour-print"),
            force: false,
            no_mesh: false,
            ply: false,
            colour: None,
            mesh_max_elements: 1000,
        })
        .unwrap();
    assert!(
        !output
            .warnings
            .iter()
            .any(|row| row["code"] == "tool_colour_unknown")
    );
    assert!(!mesh::tool_colour_known(Some("#FF0000;#29B2B2"), 1));
    std::fs::write(
        &gcode,
        std::fs::read_to_string(&gcode)
            .unwrap()
            .replacen("#FF0000;#0000FF", "#FF0000", 1),
    )
    .unwrap();
    let mut incomplete = run(
        &gcode,
        &SimOptions {
            ambient_c: Some(35.0),
            ..SimOptions::default()
        },
    )
    .unwrap();
    let output = incomplete
        .write_output(&OutputOptions {
            directory: root.join("missing-colour-print"),
            force: false,
            no_mesh: false,
            ply: false,
            colour: None,
            mesh_max_elements: 1000,
        })
        .unwrap();
    assert!(
        output
            .warnings
            .iter()
            .any(|row| row["code"] == "tool_colour_unknown")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn simple_print_reaches_complete_physical_report() {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sim_simple.gcode");
    for thermal in ["lumped", "field"] {
        let options = SimOptions {
            thermal: thermal.into(),
            ambient_c: Some(35.0),
            ..SimOptions::default()
        };
        let result = run(&source, &options).unwrap();
        result.view.validate_lengths().unwrap();
        assert_eq!(result.view.len(), 20);
        assert_eq!(result.report["summary"]["verdict"], "ok");
        assert_eq!(result.report["summary"]["elements"], 20);
        assert_eq!(
            result.report["analysis"]["parse_coverage"]["placed_share"],
            1.0
        );
        assert_eq!(result.report["summary"]["model_bead_m"], 0.01);
        assert_eq!(
            result.report["analysis"]["model_path_bounds_mm"],
            serde_json::json!([[0.0, 0.0, 0.2], [10.0, 0.0, 0.2]])
        );
    }
}

#[test]
fn bridge_ladder_preserves_reference_physics_with_corrected_thermal_warp() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for thermal in ["lumped", "field"] {
        let options = SimOptions {
            thermal: thermal.into(),
            ambient_c: Some(35.0),
            ..SimOptions::default()
        };
        let result = run(&base.join("sim_bridge.gcode"), &options).unwrap();
        let fixture: serde_json::Value = serde_json::from_slice(
            &std::fs::read(base.join(format!("sim_bridge_{thermal}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(
            result.report["summary"], fixture["summary"],
            "{thermal} summary"
        );
        assert_eq!(
            result.report["analysis"]["parse_coverage"],
            fixture["coverage"]
        );
        assert_eq!(
            result.report["extrusion"], fixture["extrusion"],
            "{thermal} extrusion"
        );
        let mut dimensions = fixture["dimensions"].clone();
        if thermal == "field" {
            // Only the thermal-derived warp changes; retain legacy Python
            // parity for every other field and the complete lumped model.
            dimensions["field_warp"] = fixture["field_warp_implicit_enthalpy"].clone();
        }
        assert_eq!(
            result.report["dimensions"], dimensions,
            "{thermal} dimensions"
        );
    }
}

#[test]
fn report_and_mesh_are_written_as_verified_artifacts() {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sim_simple.gcode");
    let mut result = run(
        &source,
        &SimOptions {
            ambient_c: Some(35.0),
            ..SimOptions::default()
        },
    )
    .unwrap();
    let directory = std::env::temp_dir().join(format!("3dp-sim-{}", uuid::Uuid::new_v4()));
    let options = OutputOptions {
        directory: directory.clone(),
        force: false,
        no_mesh: false,
        ply: true,
        colour: None,
        mesh_max_elements: 1000,
    };
    let written = result.write_output(&options).unwrap();
    assert!(
        written
            .warnings
            .iter()
            .any(|w| w["code"] == "uncalibrated_model")
    );
    assert!(directory.join("print.mesh").is_file());
    assert!(directory.join("beads.ply").is_file());
    assert!(directory.join("physics-scope.json").is_file());
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("simulation.json")).unwrap()).unwrap();
    assert_eq!(record["summary"]["elements"], 20);
    assert_eq!(written.payload["summary"]["elements"], 20);
    assert_eq!(
        result.write_output(&options).unwrap_err().code,
        "output_exists"
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn declared_mechanical_load_is_evaluated() {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sim_simple.gcode");
    let context = serde_json::json!({"loads":[{"id":"cantilever","box_mm":[[0,-1,-1],[10,1,1]],
        "axis":0,"deflection_axis":2,"force_n":1}]});
    let result = run(
        &source,
        &SimOptions {
            ambient_c: Some(35.0),
            context,
            ..SimOptions::default()
        },
    )
    .unwrap();
    assert_eq!(
        result.report["mechanics"],
        serde_json::json!({"schema":"3dp/mechanics/1",
        "cases":[{"id":"cantilever","status":"material_moduli_missing","result":null}]})
    );
}

#[test]
fn m400_engine_has_no_barrier_deposition_or_blob_and_preserves_commanded_material() {
    let dir = std::env::temp_dir().join(format!("3dp-m400-engine-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let lines = [
        "G90",
        "M83",
        "T0",
        "M104 S220",
        "; CHANGE_LAYER",
        "; LAYER_HEIGHT: 0.2",
        "; LINE_WIDTH: 0.4",
        "; FEATURE: Outer wall",
        "G1 X0 Y0 Z0.2 F600",
        "G1 X10 E0.4",
        "M400",
        "G1 X20 E0.4",
    ];
    let source = dir.join("barrier.gcode");
    std::fs::write(&source, lines.join("\n")).unwrap();
    let barrier_line = (lines.iter().position(|l| *l == "M400").unwrap() + 1) as i32;
    for dynamics in [false, true] {
        let result = run(
            &source,
            &SimOptions {
                thermal: "lumped".into(),
                dynamics,
                ambient_c: Some(35.),
                ..SimOptions::default()
            },
        )
        .unwrap();
        assert_eq!(result.report["analysis"]["parser_issue_count"], 0);
        let coverage = &result.report["analysis"]["parse_coverage"];
        assert_eq!(coverage["commanded_mm"], 0.8);
        assert_eq!(coverage["placed_mm"], 0.8);
        assert_eq!(coverage["unplaced_mm"], 0.);
        assert!(!result.view.line.contains(&barrier_line));
        assert!(
            result
                .view
                .blobs
                .iter()
                .all(|b| b["gcode_line"].as_i64() != Some(barrier_line as i64))
        );
        assert!(result.view.t.iter().all(|t| t.is_finite()));
        if !dynamics {
            let volume: f64 = result
                .view
                .area
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    a * ((result.view.x1[i] - result.view.x0[i]).powi(2)
                        + (result.view.y1[i] - result.view.y0[i]).powi(2))
                    .sqrt()
                })
                .sum();
            assert!((volume - 0.8 * std::f64::consts::PI * 1.75_f64.powi(2) / 4.).abs() < 1e-8);
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}
