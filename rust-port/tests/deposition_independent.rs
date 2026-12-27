//! Independent command-accounting examples. Expected quantities come from the
//! written commands and elementary geometry, not the simulator or its parser.
//! Command volume is not an observation of deposited plastic.
use serde_json::Value;
use threedp_rs::deposition::{Dialect, ImportOptions, import_reader};

fn observed(code: &str, dialect: Dialect) -> Value {
    let mut options = ImportOptions::default();
    options.dialect = dialect;
    // Unit cross-sectional area makes a commanded millimetre of filament one
    // cubic millimetre. This is an analytic input, not a production material.
    options
        .filament_diameter_mm
        .insert(0, 2.0 / std::f64::consts::PI.sqrt());
    serde_json::to_value(import_reader(code.as_bytes(), &options).unwrap()).unwrap()
}

fn events(plan: &Value) -> &[Value] {
    plan["events"].as_array().expect("ordered command events")
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
}

fn sum_volume(plan: &Value, field: &str) -> f64 {
    events(plan)
        .iter()
        .filter_map(|e| e["volumes"][field].as_f64())
        .sum()
}

const START: &str = "G21\nG90\nM82\nT0\nG92 E0\nG1 X0 Y0 Z0.2 F600\n;TYPE:External perimeter\n;WIDTH:0.45\n;HEIGHT:0.2\n";

#[test]
fn mixed_modes_resets_flow_and_retract_recovery_account_independently() {
    // Klipper G91 makes E relative even with M82; returning to G90 restores
    // absolute E. M221 scales actuator deltas while preserving the E origin.
    // Reference: Klipper extras/gcode_move.py, archived 2026-09-26, SHA-256
    // f4200b863e64988aa192ad363af2563843c65feea14afa657b76b8d8656a4a37.
    let plan = observed(
        &format!(
            "{START}G1 X10 E2\nG91\nG1 X1 E0.5\nG90\nG1 X12 E3\nM221 S200\nG1 X13 E4\nG1 E3\nG1 X15 E3.5\nG1 X16 E4.5\nG92 E0\nG1 X17 E0.25\n"
        ),
        Dialect::Prusa,
    );
    // Deposited command = 2 + .5 + .5 + 2 + 0 + 0 + 1 + .5.
    close(sum_volume(&plan, "deposited_command_mm3"), 6.5);
    // Signed command = 2 + .5 + .5 + 2 - 2 + 1 + 2 + .5.
    close(sum_volume(&plan, "commanded_mm3"), 6.5);
    assert!(events(&plan).iter().any(|e| {
        e["volumes"]["commanded_mm3"]
            .as_f64()
            .is_some_and(|v| (v + 2.0).abs() < 1e-9)
    }));
    for e in events(&plan) {
        assert!(e["volumes"]["desired_mm3"].is_null());
        assert!(e["volumes"]["simulated_delivered_mm3"].is_null());
    }
    let xs: Vec<f64> = events(&plan)
        .iter()
        .flat_map(|e| e["spans"].as_array().unwrap())
        .filter_map(|s| s["end"][0].as_f64())
        .collect();
    assert!(xs.contains(&11.0), "relative XYZ endpoint was lost: {xs:?}");
    assert_eq!(xs.last(), Some(&17.0));
}

#[test]
fn coordinate_reset_changes_origin_without_teleporting_plastic() {
    let plan = observed(
        &format!("{START}M83\nG1 X10 E1\nG92 X0\nG1 X2 E1\n"),
        Dialect::Prusa,
    );
    let spans: Vec<&Value> = events(&plan)
        .iter()
        .flat_map(|e| e["spans"].as_array().unwrap())
        .filter(|s| {
            s["volumes"]["deposited_command_mm3"]
                .as_f64()
                .is_some_and(|v| v > 0.0)
        })
        .collect();
    assert_eq!(spans.len(), 2);
    close(spans[1]["start"][0].as_f64().unwrap(), 10.0);
    close(spans[1]["end"][0].as_f64().unwrap(), 12.0);
    close(sum_volume(&plan, "deposited_command_mm3"), 2.0);
}

#[test]
fn arc_subspans_preserve_volume_and_bounded_semicircle_length() {
    let plan = observed(&format!("{START}M83\nG2 X10 Y0 I5 J0 E2\n"), Dialect::Prusa);
    let spans: Vec<&Value> = events(&plan)
        .iter()
        .flat_map(|e| e["spans"].as_array().unwrap())
        .filter(|s| {
            s["volumes"]["deposited_command_mm3"]
                .as_f64()
                .is_some_and(|v| v > 0.0)
        })
        .collect();
    assert!(spans.len() > 2, "semicircle must not become one chord");
    let length: f64 = spans
        .iter()
        .map(|s| {
            let a = s["start"].as_array().unwrap();
            let b = s["end"].as_array().unwrap();
            (0..3)
                .map(|i| (b[i].as_f64().unwrap() - a[i].as_f64().unwrap()).powi(2))
                .sum::<f64>()
                .sqrt()
        })
        .sum();
    assert!(length <= 5.0 * std::f64::consts::PI + 1e-10);
    assert!(
        5.0 * std::f64::consts::PI - length < 0.02,
        "semicircle length {length}"
    );
    assert!(spans.iter().any(|s| s["end"][1].as_f64().unwrap() > 4.9));
    close(sum_volume(&plan, "deposited_command_mm3"), 2.0);
}

#[test]
fn non_motion_waits_remain_ordered_and_unknown_macros_are_barriers() {
    let plan = observed(
        &format!(
            "{START}M104 S210\nM109 S210\nM400\nG4 P1250\nM0\nCUSTOM_UNDER_TEST VALUE=3\nM106 S128\n"
        ),
        Dialect::Generic,
    );
    let es = events(&plan);
    let source_lines: Vec<u64> = es
        .iter()
        .filter_map(|e| e["source_line"].as_u64())
        .collect();
    assert!(source_lines.windows(2).all(|w| w[0] <= w[1]));
    let temp = es
        .iter()
        .find(|e| e["kind"]["kind"] == "temperature" && e["kind"]["wait"] == true)
        .expect("heater wait must survive");
    assert_eq!(temp["timing"]["kind"], "barrier");
    assert!(temp["timing"]["duration_s"].is_null());
    assert!(
        es.iter()
            .any(|e| e["kind"]["kind"] == "wait" && e["timing"]["kind"] == "barrier")
    );
    assert!(
        es.iter()
            .any(|e| e["timing"]["kind"] == "dwell" && e["timing"]["seconds"] == 1.25)
    );
    let opaque = es
        .iter()
        .find(|e| e["kind"]["command"] == "CUSTOM_UNDER_TEST")
        .expect("opaque command retained");
    assert_eq!(opaque["kind"]["kind"], "opaque");
    assert_eq!(opaque["timing"]["kind"], "barrier");
    assert!(opaque["timing"]["duration_s"].is_null());
}

#[test]
fn donor_height_metadata_keeps_its_distinct_meaning() {
    let common = "G21\nG90\nM83\nT0\nG1 X0 Y0 Z6.28 F600\n";
    let qidi = observed(
        &format!(
            "{common}; FEATURE: Bridge\n; LINE_WIDTH: 0.439536\n; LAYER_HEIGHT: 0.16\nG1 X10 E1\n"
        ),
        Dialect::Qidi,
    );
    let prusa = observed(
        &format!("{common};TYPE:Bridge infill\n;WIDTH:0.413086\n;HEIGHT:0.4\nG1 X10 E1\n"),
        Dialect::Prusa,
    );
    let q = events(&qidi)
        .iter()
        .find(|e| {
            e["volumes"]["deposited_command_mm3"]
                .as_f64()
                .is_some_and(|v| v > 0.0)
        })
        .unwrap();
    let p = events(&prusa)
        .iter()
        .find(|e| {
            e["volumes"]["deposited_command_mm3"]
                .as_f64()
                .is_some_and(|v| v > 0.0)
        })
        .unwrap();
    assert_eq!(q["profile"]["stratum_height"]["value_mm"], 0.16);
    assert!(q["profile"]["extrusion_height"].is_null());
    assert_eq!(p["profile"]["extrusion_height"]["value_mm"], 0.4);
    assert!(p["profile"]["stratum_height"].is_null());
}

#[test]
fn missing_profile_and_filament_size_remain_unknown() {
    let options = ImportOptions::default();
    let plan = serde_json::to_value(
        import_reader(
            "G90\nM83\nT0\nG1 X0 Y0 Z1 F600\nG1 X10 E1\n".as_bytes(),
            &options,
        )
        .unwrap(),
    )
    .unwrap();
    for e in events(&plan) {
        assert!(e["profile"]["width"].is_null());
        assert!(e["profile"]["extrusion_height"].is_null());
        assert!(e["profile"]["stratum_height"].is_null());
        assert!(e["volumes"]["commanded_mm3"].is_null());
        assert!(e["volumes"]["deposited_command_mm3"].is_null());
    }
    assert!(
        events(&plan)
            .iter()
            .any(|e| !e["spans"].as_array().unwrap().is_empty())
    );
}

#[test]
fn full_circle_travel_is_not_lost_as_a_zero_length_move() {
    let plan = observed(&format!("{START}G2 I5 J0\n"), Dialect::Generic);
    let arcs: Vec<&Value> = events(&plan)
        .iter()
        .filter(|e| e["source_line"] == 10)
        .collect();
    assert_eq!(arcs.len(), 1);
    let spans = arcs[0]["spans"].as_array().unwrap();
    assert!(spans.len() > 10);
    let length: f64 = spans
        .iter()
        .map(|s| {
            let a = s["start"].as_array().unwrap();
            let b = s["end"].as_array().unwrap();
            (0..3)
                .map(|i| (b[i].as_f64().unwrap() - a[i].as_f64().unwrap()).powi(2))
                .sum::<f64>()
                .sqrt()
        })
        .sum();
    assert!(
        (length - 10.0 * std::f64::consts::PI).abs() < 0.03,
        "full-circle travel length {length}"
    );
    close(sum_volume(&plan, "deposited_command_mm3"), 0.0);
}

#[test]
fn invalid_explicit_heater_tool_cannot_silently_use_the_current_tool() {
    let options = ImportOptions::default();
    for tool in ["0.5", "-1", "4294967296"] {
        let input = format!("T0\nM104 T{tool} S210\n");
        assert!(
            import_reader(input.as_bytes(), &options).is_err(),
            "invalid explicit tool {tool} was accepted"
        );
    }
}

#[test]
fn plan_numeric_identity_survives_json_text_roundtrip() {
    // These are ordinary arc/volume quantities. A one-ulp parser change is
    // geometrically tiny but invalidates exact content identity and replay.
    let original = [
        1.4137166941154067_f64,
        std::f64::consts::PI * 1.75_f64.powi(2) / 4.0,
    ];
    let encoded = serde_json::to_vec(&original).unwrap();
    let restored: [f64; 2] = serde_json::from_slice(&encoded).unwrap();
    for (a, b) in original.into_iter().zip(restored) {
        assert_eq!(
            a.to_bits(),
            b.to_bits(),
            "JSON numeric identity changed for {a}: restored {b}"
        );
    }
}

#[test]
fn complete_retained_donor_files_reconcile_exact_command_accounting_and_roles() {
    use std::path::Path;
    use threedp_rs::deposition::{ObjectIdentity, ObjectRole, import_gcode};
    use threedp_rs::evidence;

    // These decimal totals were computed independently from the full raw files
    // with Decimal E-axis accounting (all movements use M83, no M221 or G91),
    // tracking negative E as retract debt before assigning subsequent positive E.
    // They are command lengths, not measurements or values emitted by this parser.
    for (
        route,
        dialect,
        sha,
        pin_name,
        model_name,
        signed_mm,
        placed_mm,
        pin_mm,
        model_mm,
        pin_moves,
        model_moves,
    ) in [
        (
            "qidi",
            Dialect::Qidi,
            "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
            "designed_pins_id_1_copy_0",
            "model_id_0_copy_0",
            185.52567,
            189.32546,
            18.16704,
            149.41642,
            325,
            1437,
        ),
        (
            "prusa",
            Dialect::Prusa,
            "adb3da46244f55fee59a8b6bb85b5c474ea6682faec04ac0ed33c0f185c2eea1",
            "designed_pins",
            "model",
            193.56822,
            197.36822,
            18.19602,
            157.43020,
            324,
            1510,
        ),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "tests/fixtures/fslicer_deposition/{route}-designed-pins.gcode"
        ));
        assert_eq!(evidence::digest(&path).unwrap(), sha);
        let mut options = ImportOptions {
            dialect,
            ..ImportOptions::default()
        };
        options.filament_diameter_mm.insert(0, 1.75);
        for (name, id, role) in [
            (pin_name, "pin", ObjectRole::SacrificialPin),
            (model_name, "model", ObjectRole::FinishedModel),
        ] {
            options.object_bindings.insert(
                name.into(),
                ObjectIdentity {
                    id: id.into(),
                    instance_id: format!("{id}-instance"),
                    role,
                    geometry_sha256:
                        "b9aba20b6524d8af676b43633f9c78b01b1c3678814f76710337f216140dbdf0".into(),
                },
            );
        }
        let plan = import_gcode(&path, &options).unwrap();
        plan.validate(&options.limits).unwrap();
        let area = std::f64::consts::PI * 1.75_f64.powi(2) / 4.0;
        let total = |field: fn(&threedp_rs::deposition::Volumes) -> Option<f64>| -> f64 {
            plan.events
                .iter()
                .filter_map(|e| field(&e.volumes))
                .sum::<f64>()
                / area
        };
        assert!(
            (total(|v| v.commanded_mm3) - signed_mm).abs() < 1e-7,
            "{route}: signed command total"
        );
        assert!(
            (total(|v| v.deposited_command_mm3) - placed_mm).abs() < 1e-7,
            "{route}: placed motion command total"
        );
        // The QIDI file also has 21 stationary unretract rounding excesses,
        // independently totaling 0.00021 mm of filament. Their commanded
        // quantity is known; their deposited shape is not a zero-volume motion.
        let stationary: Vec<_> = plan
            .events
            .iter()
            .filter_map(|e| match e.kind {
                threedp_rs::deposition::EventKind::Extruder {
                    filament_delta_mm: Some(delta),
                    recovered_mm: Some(recovered),
                } if delta - recovered > 1e-12 => Some((e, delta - recovered)),
                _ => None,
            })
            .collect();
        assert_eq!(stationary.len(), if route == "qidi" { 21 } else { 0 });
        let excess: f64 = stationary.iter().map(|(_, amount)| amount).sum();
        assert!((excess - if route == "qidi" { 0.00021 } else { 0.0 }).abs() < 1e-9);
        assert!(stationary.iter().all(|(e, _)| {
            e.volumes.deposited_command_mm3.is_none()
                && e.geometry_status == threedp_rs::deposition::GeometryStatus::Unresolved
                && !e.diagnostics.is_empty()
        }));
        for (id, expected_mm, expected_moves) in
            [("pin", pin_mm, pin_moves), ("model", model_mm, model_moves)]
        {
            let deposited: Vec<_> = plan
                .events
                .iter()
                .filter(|e| {
                    e.object_id.as_deref() == Some(id)
                        && e.volumes.deposited_command_mm3.is_some_and(|v| v > 0.0)
                })
                .collect();
            assert_eq!(
                deposited.len(),
                expected_moves,
                "{route}/{id}: whole source-command denominator"
            );
            let length: f64 = deposited
                .iter()
                .map(|e| e.volumes.deposited_command_mm3.unwrap() / area)
                .sum();
            assert!(
                (length - expected_mm).abs() < 1e-7,
                "{route}/{id}: {length} != {expected_mm}"
            );
            assert!(
                deposited
                    .iter()
                    .all(|e| e.tool == Some(0) && !e.spans.is_empty())
            );
            assert!(
                deposited.iter().all(|e| e.volumes.desired_mm3.is_none()
                    && e.volumes.simulated_delivered_mm3.is_none())
            );
            assert!(
                deposited.iter().all(|e| e.execution_uncertain),
                "opaque startup must remain unqualified"
            );
        }
        assert!(
            plan.events
                .iter()
                .any(|e| e.object_id.as_deref() == Some("pin")
                    && e.extrusion_role == threedp_rs::deposition::ExtrusionRole::Model),
            "a sacrificial object can have donor wall paths"
        );
        assert!(
            plan.events
                .windows(2)
                .all(|pair| pair[0].source_line <= pair[1].source_line)
        );
    }
}
