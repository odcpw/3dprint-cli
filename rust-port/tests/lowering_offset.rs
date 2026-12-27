//! Historical coordinate-state specialization, not live homing/position proof.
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

fn assert_offset(event: &d::Event) {
    assert_eq!(
        event.raw_command.as_deref(),
        Some("SET_GCODE_OFFSET Z=0.0 MOVE=0")
    );
    let d::EventKind::State {
        command,
        parameters,
        raw_arguments,
    } = &event.kind
    else {
        panic!("offset must be an ordered state assignment");
    };
    assert_eq!(command, "SET_GCODE_OFFSET");
    assert_eq!(parameters.len(), 2);
    assert_eq!(parameters["Z"], 0.);
    assert_eq!(parameters["MOVE"], 0.);
    assert_eq!(raw_arguments, "Z=0.0 MOVE=0");
    assert_eq!(event.source_line, None);
    assert_eq!(event.timing, d::Timing::OrderedState);
    assert_eq!(event.geometry_status, d::GeometryStatus::NotApplicable);
    assert!(event.execution_uncertain);
    assert!(event.spans.is_empty());
    assert!(event.tool.is_none() && event.object_id.is_none() && event.feed_mm_s.is_none());
    assert_eq!(event.volumes.desired_mm3, Some(0.));
    assert_eq!(event.volumes.commanded_mm3, Some(0.));
    assert_eq!(event.volumes.deposited_command_mm3, Some(0.));
    assert_eq!(event.volumes.simulated_delivered_mm3, None);
    assert!(
        event.diagnostics.iter().any(|s| s.contains("historical")
            && s.contains("MOVE=0")
            && s.contains("re-verify live"))
    );
}

#[test]
fn exact_captured_offset_is_one_bound_state_event_without_motion_or_wait() {
    let machine = machine();
    let action =
        l::resolve_machine_command(&machine, "set_zoffset", &d::Limits::default()).unwrap();
    assert_eq!(action.effects.len(), 1);
    assert_offset(&action.effects[0]);
    assert_eq!(action.source_commands.len(), 1);
    let source = &action.source_commands[0];
    assert_eq!(source.section, "gcode_macro set_zoffset");
    assert_eq!(source.line, 3);
    assert_eq!(source.template, "SET_GCODE_OFFSET Z={z} MOVE=0");
    assert_eq!(source.command, "SET_GCODE_OFFSET Z=0.0 MOVE=0");
    assert!(source.conditions.is_empty());
    assert_eq!((source.effect_start, source.effect_end), (0, 1));
    let body = machine.capture["config"][&source.section]["gcode"]
        .as_str()
        .unwrap();
    assert_eq!(body.lines().nth(source.line - 1).unwrap(), source.template);
    assert_eq!(
        action.source_sections[&source.section],
        evidence::digest_bytes(body.as_bytes())
    );
    assert_eq!(action.snapshot_sha256, machine.snapshot_sha256);
    let assumptions = action
        .runtime_assumptions
        .iter()
        .filter(|a| a.pointer == "/status/save_variables/variables/z_offset")
        .collect::<Vec<_>>();
    assert_eq!(assumptions.len(), 1);
    assert_eq!(assumptions[0].captured_value, serde_json::json!(0.0));
    assert_eq!(assumptions[0].snapshot_sha256, machine.snapshot_sha256);
    assert_eq!(assumptions[0].predicate, l::RuntimePredicate::ExactValue);
    assert!(assumptions[0].dispatch_requirement.contains("live"));
    assert!(
        action
            .unresolved
            .iter()
            .any(|s| s.contains("set_zoffset assumes historical") && s.contains("save_zoffset"))
    );
    let reopened: l::ResolvedMachineAction =
        serde_json::from_slice(&serde_json::to_vec(&action).unwrap()).unwrap();
    assert_eq!(reopened, action);
}

#[test]
fn arguments_extra_commands_and_exhausted_budget_are_refused() {
    let machine = machine();
    for raw in [
        "set_zoffset Z=1",
        "set_zoffset MOVE=1",
        "set_zoffset 0",
        "set_zoffset 💥",
        "set_zoffset ;comment",
        "set_zoffset\nG1 Z1",
    ] {
        assert_eq!(
            l::resolve_machine_command(&machine, raw, &d::Limits::default())
                .unwrap_err()
                .code,
            "unsupported_macro_argument",
            "{raw}"
        );
    }
    let exact = d::Limits {
        max_events: 1,
        ..d::Limits::default()
    };
    let action = l::resolve_machine_command(&machine, "set_zoffset", &exact).unwrap();
    assert_eq!(action.effects.len(), 1);
    assert_eq!(
        l::resolve_machine_command(
            &machine,
            "set_zoffset",
            &d::Limits {
                max_events: 0,
                ..exact.clone()
            }
        )
        .unwrap_err()
        .code,
        "budget_exceeded"
    );
    assert_eq!(
        l::resolve_machine_command(
            &machine,
            "set_zoffset",
            &d::Limits {
                max_line_bytes: 4,
                ..exact
            }
        )
        .unwrap_err()
        .code,
        "budget_exceeded"
    );
}

#[test]
fn changed_captured_offset_body_or_snapshot_cannot_reuse_the_binding() {
    let machine = machine();
    for (pointer, value) in [
        ("/variables/z_offset", serde_json::json!(0.1)),
        ("/variables/z_offset", serde_json::Value::Null),
        (
            "/config/gcode_macro set_zoffset/gcode",
            serde_json::json!("SET_GCODE_OFFSET Z=0 MOVE=1"),
        ),
    ] {
        let mut changed = machine.clone();
        *changed.capture.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            l::resolve_machine_command(&changed, "set_zoffset", &d::Limits::default())
                .unwrap_err()
                .code,
            "machine_mismatch"
        );
    }
    let mut changed = machine;
    changed.snapshot_sha256 = "0".repeat(64);
    assert_eq!(
        l::resolve_machine_command(&changed, "set_zoffset", &d::Limits::default())
            .unwrap_err()
            .code,
        "machine_mismatch"
    );
}

#[test]
fn print_start_locates_offset_without_clearing_other_firmware_unknowns() {
    let machine = machine();
    let action = l::resolve_machine_command(
        &machine,
        "PRINT_START BED=45 HOTEND=220 CHAMBER=0 EXTRUDER=0",
        &d::Limits::default(),
    )
    .unwrap();
    let offsets = action
        .source_commands
        .iter()
        .filter(|s| s.section == "gcode_macro set_zoffset")
        .collect::<Vec<_>>();
    assert_eq!(offsets.len(), 1);
    let offset = offsets[0];
    assert_eq!(offset.line, 3);
    assert_eq!(offset.effect_end, offset.effect_start + 1);
    assert_offset(&action.effects[offset.effect_start]);
    let parent = action
        .source_commands
        .iter()
        .find(|s| s.section == "gcode_macro PRINT_START" && s.line == 70)
        .unwrap();
    assert_eq!(parent.command, "set_zoffset");
    assert_eq!(
        (parent.effect_start, parent.effect_end),
        (offset.effect_start, offset.effect_end)
    );
    assert!(action.unresolved.iter().any(|s| s.contains("Box")));
    assert!(
        action
            .effects
            .iter()
            .any(|e| matches!(e.kind, d::EventKind::Opaque { .. }))
    );
    assert!(
        action
            .unresolved
            .iter()
            .any(|s| s.contains("set_zoffset assumes historical"))
    );
}

#[test]
fn save_zoffset_remains_an_execution_time_unknown() {
    let machine = machine();
    let action =
        l::resolve_machine_command(&machine, "save_zoffset", &d::Limits::default()).unwrap();
    assert_eq!(action.effects.len(), 1);
    assert!(
        matches!(&action.effects[0].kind, d::EventKind::Opaque { command, .. } if command == "save_zoffset")
    );
    assert!(matches!(
        action.effects[0].timing,
        d::Timing::Barrier {
            duration_s: None,
            ..
        }
    ));
    assert!(action.effects[0].execution_uncertain);
    assert!(action.unresolved.iter().any(|s| s.contains("save_zoffset")));
    assert!(
        action
            .source_commands
            .iter()
            .all(|s| s.section != "gcode_macro set_zoffset")
    );
}
