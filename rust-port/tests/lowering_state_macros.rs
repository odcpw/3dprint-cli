//! Source-located checks of captured machine state assignments. These prove
//! offline command meaning, not current firmware identity or probe behavior.
use std::path::Path;
use threedp_rs::{deposition as d, evidence, lowering as l};

fn machine() -> l::MachineProfile {
    l::MachineProfile::captured_q2(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap()
}

#[test]
fn saved_machine_profile_validates_without_the_private_capture_file() {
    use std::io::{Read, Write};
    const CHILD: &str = "THREEDP_SAVED_CAPTURE_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let reference = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode");
        let missing = l::MachineProfile::captured_q2(
            &reference,
            "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
            &d::Limits::default(),
        )
        .unwrap_err();
        assert_eq!(
            (missing.code.as_str(), missing.exit_code),
            ("environment_unavailable", 3)
        );
        let mut input = Vec::new();
        std::io::stdin().read_to_end(&mut input).unwrap();
        let mut profile: l::MachineProfile = serde_json::from_slice(&input).unwrap();
        profile.validate(&d::Limits::default()).unwrap();
        profile.capture["printer_info"]["state"] = serde_json::json!("tampered");
        assert_eq!(
            profile.validate(&d::Limits::default()).unwrap_err().code,
            "machine_mismatch"
        );
        println!("private-capture-replay-verified");
        return;
    }
    // The child has no usable external capture. Passing the profile over a
    // pipe avoids writing private machine data to a temporary file or argv.
    let bytes = serde_json::to_vec(&machine()).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "saved_machine_profile_validates_without_the_private_capture_file",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env(
            "THREEDP_Q2_CAPTURE",
            "/nonexistent/3dp-private-capture.json",
        )
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&bytes).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "child replay failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("private-capture-replay-verified"),
        "child did not execute the replay assertions"
    );
}

#[test]
fn captured_g31_sets_g29_variable_without_inventing_probe_or_dwell() {
    let m = machine();
    let action = l::resolve_machine_command(&m, "G31", &d::Limits::default()).unwrap();
    assert!(action.unresolved.is_empty());
    assert!(action.runtime_assumptions.is_empty());
    assert_eq!(action.effects.len(), 1);
    let effect = &action.effects[0];
    match &effect.kind {
        d::EventKind::State {
            command,
            parameters,
            raw_arguments,
        } => {
            assert_eq!(command, "SET_GCODE_VARIABLE");
            assert_eq!(parameters.len(), 1);
            assert_eq!(parameters["VALUE"], 1.);
            assert_eq!(raw_arguments, "MACRO=G29 VARIABLE=k VALUE=1");
        }
        other => panic!("G31 lost its captured state write: {other:?}"),
    }
    assert_eq!(effect.timing, d::Timing::OrderedState);
    assert!(!effect.execution_uncertain);
    assert!(effect.spans.is_empty());
    let source = &action.source_commands[0];
    assert_eq!(source.section, "gcode_macro G31");
    assert_eq!(source.line, 2);
    assert_eq!(
        source.command,
        "SET_GCODE_VARIABLE MACRO=G29 VARIABLE=k VALUE=1"
    );
    assert_eq!((source.effect_start, source.effect_end), (0, 1));
    let body = m.capture["config"]["gcode_macro G31"]["gcode"]
        .as_str()
        .unwrap();
    assert_eq!(body.lines().nth(source.line - 1).unwrap(), source.template);
    assert_eq!(
        action.source_sections["gcode_macro G31"],
        evidence::digest_bytes(body.as_bytes())
    );
}

#[test]
fn captured_print_end_clears_mesh_as_ordered_state_without_inventing_a_move() {
    let m = machine();
    let section = &m.capture["config"]["bed_mesh"];
    let body = m.capture["config"]["gcode_macro PRINT_END"]["gcode"]
        .as_str()
        .unwrap();
    assert_eq!(body.lines().nth(24), Some("BED_MESH_CLEAR"));
    let direct = l::resolve_machine_command(&m, "BED_MESH_CLEAR", &d::Limits::default()).unwrap();
    assert_eq!(direct.effects.len(), 1);
    assert_eq!(
        direct.source_sections["bed_mesh"],
        threedp_rs::manufacturing::canonical_hash(section).unwrap()
    );
    let end = l::resolve_machine_command(&m, "PRINT_END", &d::Limits::default()).unwrap();
    assert_eq!(
        end.source_sections["gcode_macro PRINT_END"],
        evidence::digest_bytes(body.as_bytes())
    );
    assert_eq!(
        end.source_sections["bed_mesh"],
        direct.source_sections["bed_mesh"]
    );
    let clear = end
        .effects
        .iter()
        .position(|effect| effect.raw_command.as_deref() == Some("BED_MESH_CLEAR"))
        .unwrap();
    let g31 = end
        .effects
        .iter()
        .position(|effect| {
            effect.raw_command.as_deref() == Some("SET_GCODE_VARIABLE MACRO=G29 VARIABLE=k VALUE=1")
        })
        .unwrap();
    assert!(clear < g31);
    for effect in [&direct.effects[0], &end.effects[clear]] {
        assert!(matches!(&effect.kind,
            d::EventKind::State {command, parameters, raw_arguments}
            if command == "BED_MESH_CLEAR" && parameters.is_empty() && raw_arguments.is_empty()));
        assert_eq!(effect.timing, d::Timing::OrderedState);
        assert!(effect.spans.is_empty());
        assert_eq!(effect.volumes, d::Volumes::default());
        assert!(effect.execution_uncertain);
    }
    assert!(
        direct
            .unresolved
            .iter()
            .any(|s| s.contains("installed firmware"))
    );
    assert!(
        !direct
            .unresolved
            .iter()
            .any(|s| s.contains("Missing installed extension semantics"))
    );
}

#[test]
fn bed_mesh_clear_arguments_and_changed_capture_cannot_inherit_builtin_effect() {
    let m = machine();
    for command in ["BED_MESH_CLEAR X=1", "BED_MESH_CLEAR PROFILE=default"] {
        assert_eq!(
            l::resolve_machine_command(&m, command, &d::Limits::default())
                .unwrap_err()
                .code,
            "unsupported_macro_argument"
        );
    }
    let mut changed = m.clone();
    changed.capture["config"]["gcode_macro PRINT_END"]["gcode"] =
        serde_json::json!("BED_MESH_CLEAR\nG1 Z0");
    assert_eq!(
        l::resolve_machine_command(&changed, "PRINT_END", &d::Limits::default())
            .unwrap_err()
            .code,
        "machine_mismatch"
    );
}

#[test]
fn g31_source_tampering_and_unknown_arguments_refuse() {
    let mut m = machine();
    assert!(l::resolve_machine_command(&m, "G31 Z1", &d::Limits::default()).is_err());
    m.capture["config"]["gcode_macro G31"]["gcode"] =
        serde_json::json!("SET_GCODE_VARIABLE MACRO=G29 VARIABLE=k VALUE=0");
    assert_eq!(
        l::resolve_machine_command(&m, "G31", &d::Limits::default())
            .unwrap_err()
            .code,
        "machine_mismatch"
    );
}

#[test]
fn malformed_unicode_numeric_macro_arguments_return_errors_without_panicking() {
    let m = machine();
    for raw in ["M106 μ", "M109 💥", "M204 =1000", "M109 S", "M106 S="] {
        assert_eq!(
            l::resolve_machine_command(&m, raw, &d::Limits::default())
                .unwrap_err()
                .code,
            "invalid_command",
            "{raw}"
        );
    }
}

#[test]
fn captured_bed_set_and_wait_keep_ordered_target_and_source_bound() {
    let m = machine();
    let source = &m.capture["config"]["heater_bed"];
    assert_eq!(source["max_temp"], "125");
    for (command, wait) in [("M140 S45", false), ("M190 S45", true)] {
        let action = l::resolve_machine_command(&m, command, &d::Limits::default()).unwrap();
        assert!(action.unresolved.is_empty());
        assert_eq!(action.effects.len(), 1);
        assert_eq!(
            action.source_sections["heater_bed"],
            threedp_rs::manufacturing::canonical_hash(source).unwrap()
        );
        let effect = &action.effects[0];
        assert_eq!(effect.raw_command.as_deref(), Some(command));
        assert!(matches!(&effect.kind,
            d::EventKind::Temperature {heater, target_c, wait: actual, ..}
            if heater == "bed" && *target_c == 45. && *actual == wait));
        if wait {
            assert!(matches!(
                effect.timing,
                d::Timing::Barrier {
                    duration_s: None,
                    ..
                }
            ));
        } else {
            assert_eq!(effect.timing, d::Timing::OrderedState);
        }
    }
    let start = l::resolve_machine_command(
        &m,
        "PRINT_START BED=45 HOTEND=220 CHAMBER=0 EXTRUDER=0",
        &d::Limits::default(),
    )
    .unwrap();
    assert!(start.effects.iter().any(|effect| matches!(&effect.kind,
        d::EventKind::Temperature {heater, target_c, wait: true, ..}
        if heater == "bed" && *target_c == 45.)));
    assert!(start.source_sections.contains_key("heater_bed"));
    assert!(!start.unresolved.is_empty());
    let below_max = l::resolve_machine_command(&m, "M190 S124.9", &d::Limits::default()).unwrap();
    assert_eq!(
        below_max.source_sections["heater_bed"],
        threedp_rs::manufacturing::canonical_hash(source).unwrap()
    );
    assert!(matches!(&below_max.effects[0].kind,
        d::EventKind::Temperature {heater, target_c, wait: true, ..}
        if heater == "bed" && *target_c == 124.9));
    assert!(matches!(
        below_max.effects[0].timing,
        d::Timing::Barrier {
            duration_s: None,
            ..
        }
    ));
}

#[test]
fn bed_target_at_or_above_captured_maximum_and_extra_fields_refuse() {
    let m = machine();
    for command in ["M140 S125", "M190 S125", "M190 S126", "M140 S-1"] {
        assert_eq!(
            l::resolve_machine_command(&m, command, &d::Limits::default())
                .unwrap_err()
                .code,
            "machine_limit",
            "{command}"
        );
    }
    assert_eq!(
        l::resolve_machine_command(&m, "M190 S45 R60", &d::Limits::default())
            .unwrap_err()
            .code,
        "unsupported_macro_argument"
    );
    for command in ["M140", "M190 R60"] {
        assert_eq!(
            l::resolve_machine_command(&m, command, &d::Limits::default())
                .unwrap_err()
                .code,
            "missing_argument",
            "{command}"
        );
    }
    for command in ["M140 Sx", "M140 S45 S46"] {
        assert_eq!(
            l::resolve_machine_command(&m, command, &d::Limits::default())
                .unwrap_err()
                .code,
            "invalid_command",
            "{command}"
        );
    }
}

#[test]
fn print_end_retains_g31_source_without_resolving_other_unknown_effects() {
    let m = machine();
    let action = l::resolve_machine_command(&m, "PRINT_END", &d::Limits::default()).unwrap();
    let source = action
        .source_commands
        .iter()
        .find(|s| s.section == "gcode_macro G31")
        .unwrap();
    assert!(matches!(&action.effects[source.effect_start].kind,
        d::EventKind::State {command, raw_arguments,..}
        if command == "SET_GCODE_VARIABLE" && raw_arguments == "MACRO=G29 VARIABLE=k VALUE=1"));
    assert!(!action.unresolved.is_empty());
    assert!(
        action
            .effects
            .iter()
            .any(|e| matches!(e.kind, d::EventKind::Opaque { .. }))
    );
}

#[test]
fn captured_extruder_cooling_waits_are_ordered_sensor_barriers() {
    let m = machine();
    let extruder = &m.capture["config"]["extruder"];
    assert_eq!(extruder["min_temp"], "0");
    assert_eq!(extruder["max_temp"], "375");
    assert!(
        m.capture["config"]
            .get("gcode_macro TEMPERATURE_WAIT")
            .is_none()
    );
    for maximum in [190, 150] {
        let raw = format!("TEMPERATURE_WAIT SENSOR=extruder MAXIMUM={maximum}");
        let action = l::resolve_machine_command(&m, &raw, &d::Limits::default()).unwrap();
        assert!(action.unresolved.is_empty());
        assert_eq!(action.effects.len(), 1);
        assert_eq!(
            action.source_sections["extruder"],
            threedp_rs::manufacturing::canonical_hash(extruder).unwrap()
        );
        let effect = &action.effects[0];
        assert_eq!(effect.raw_command.as_deref(), Some(raw.as_str()));
        assert!(matches!(&effect.kind, d::EventKind::Wait { condition }
            if condition == &format!("extruder <= {maximum} Celsius")));
        assert!(matches!(
            effect.timing,
            d::Timing::Barrier {
                duration_s: None,
                ..
            }
        ));
        assert!(effect.spans.is_empty());
        assert_eq!(effect.volumes, d::Volumes::default());
    }

    let action =
        l::resolve_machine_command(&m, "CLEAR_NOZZLE HOTEND=220", &d::Limits::default()).unwrap();
    let position = |raw: &str| {
        action
            .effects
            .iter()
            .position(|effect| effect.raw_command.as_deref() == Some(raw))
            .unwrap()
    };
    assert!(position("M104 S140") < position("TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=190"));
    assert!(
        position("TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=190")
            < position("TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=150")
    );
    let body = m.capture["config"]["gcode_macro CLEAR_NOZZLE"]["gcode"]
        .as_str()
        .unwrap();
    assert_eq!(
        body.lines().nth(16).unwrap(),
        "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM={hotendtemp-30}"
    );
    assert_eq!(
        body.lines().nth(62).unwrap(),
        "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=150"
    );
    assert_eq!(
        action.source_sections["gcode_macro CLEAR_NOZZLE"],
        evidence::digest_bytes(body.as_bytes())
    );
    assert_eq!(
        action.source_sections["extruder"],
        threedp_rs::manufacturing::canonical_hash(extruder).unwrap()
    );
    assert!(
        action
            .unresolved
            .iter()
            .any(|s| s.contains("MOVE_TO_TRASH"))
    );
    assert!(
        !action
            .unresolved
            .iter()
            .any(|s| s.contains("TEMPERATURE_WAIT"))
    );
}

#[test]
fn captured_extruder_wait_refuses_unsupported_or_unbounded_forms() {
    let m = machine();
    for (raw, code) in [
        ("TEMPERATURE_WAIT MAXIMUM=190", "missing_argument"),
        ("TEMPERATURE_WAIT SENSOR=extruder", "missing_argument"),
        (
            "TEMPERATURE_WAIT SENSOR=heater_bed MAXIMUM=190",
            "unsupported_macro_argument",
        ),
        (
            "TEMPERATURE_WAIT SENSOR=extruder MINIMUM=140 MAXIMUM=190",
            "unsupported_macro_argument",
        ),
        (
            "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=190 MAXIMUM=150",
            "unsupported_macro_argument",
        ),
        (
            "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=",
            "invalid_command",
        ),
        (
            "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=NaN",
            "invalid_command",
        ),
        (
            "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=376",
            "machine_limit",
        ),
        (
            "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=-1",
            "machine_limit",
        ),
    ] {
        assert_eq!(
            l::resolve_machine_command(&m, raw, &d::Limits::default())
                .unwrap_err()
                .code,
            code,
            "{raw}"
        );
    }
    let mut changed = m;
    changed.capture["config"]["extruder"]["max_temp"] = serde_json::json!(380);
    assert_eq!(
        l::resolve_machine_command(
            &changed,
            "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=190",
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "machine_mismatch"
    );
    // The public adapter binds the complete captured snapshot before parsing
    // command semantics, so every changed section is refused at that boundary.
    changed.capture["config"]["extruder"]["max_temp"] = serde_json::json!("375");
    changed.capture["config"]["extruder"]["min_temp"] = serde_json::json!("375");
    assert_eq!(
        l::resolve_machine_command(
            &changed,
            "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=190",
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "machine_mismatch"
    );
    changed.capture["config"]["extruder"]["min_temp"] = serde_json::json!("0");
    changed.capture["config"]["gcode_macro temperature_wait"] =
        serde_json::json!({"gcode": "M400"});
    assert_eq!(
        l::resolve_machine_command(
            &changed,
            "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=190",
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "machine_mismatch"
    );
}
