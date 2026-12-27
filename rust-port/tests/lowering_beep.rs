//! Captured-source software checks. A historical beep=1 branch and commanded
//! dwell do not prove live GPIO state, wall-clock timing or firmware identity.
use std::path::Path;
use threedp_rs::{deposition as d, evidence, lowering as l, manufacturing as m};

fn machine() -> l::MachineProfile {
    l::MachineProfile::captured_q2(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap()
}

fn assert_sequence(action: &l::ResolvedMachineAction, count: usize, milliseconds: u32) {
    assert_eq!(action.effects.len(), 4 * count);
    assert_eq!(action.source_commands.len(), 4 * count);
    let mut commanded_seconds = 0.;
    for (index, (e, source)) in action
        .effects
        .iter()
        .zip(&action.source_commands)
        .enumerate()
    {
        let offset = index % 4;
        let line = 8 + offset;
        assert_eq!(source.section, "gcode_macro BEEP");
        assert_eq!(source.line, line);
        assert_eq!(source.effect_start, index);
        assert_eq!(source.effect_end, index + 1);
        assert_eq!(source.conditions, ["beep == 1"]);
        assert_eq!(source.command, e.raw_command.as_deref().unwrap());
        assert_eq!(e.source_line, None);
        assert_eq!(e.id, format!("macro-effect-{index:06}"));
        if offset == 0 || offset == 2 {
            let value = if offset == 0 { 1. } else { 0. };
            assert_eq!(
                e.raw_command.as_deref(),
                Some(if offset == 0 {
                    "SET_PIN PIN=beeper VALUE=1"
                } else {
                    "SET_PIN PIN=beeper VALUE=0"
                })
            );
            assert_eq!(e.timing, d::Timing::OrderedState);
            let d::EventKind::State {
                command,
                parameters,
                raw_arguments,
            } = &e.kind
            else {
                panic!("pin changes must remain ordered state events");
            };
            assert_eq!(command, "SET_PIN");
            assert_eq!(parameters.len(), 1);
            assert_eq!(parameters["VALUE"], value);
            assert_eq!(raw_arguments, &format!("PIN=beeper VALUE={value}"));
        } else {
            assert_eq!(
                e.raw_command.as_deref(),
                Some(format!("G4 P{milliseconds}").as_str())
            );
            assert_eq!(
                e.kind,
                d::EventKind::Wait {
                    condition: "dwell".into()
                }
            );
            assert_eq!(
                e.timing,
                d::Timing::Dwell {
                    seconds: f64::from(milliseconds) / 1000.
                }
            );
            if let d::Timing::Dwell { seconds } = e.timing {
                commanded_seconds += seconds;
            }
            assert_eq!(source.template, "G4 P{dur}");
        }
        assert!(e.execution_uncertain);
        assert!(
            e.diagnostics
                .iter()
                .any(|s| s.contains("beep == 1") && s.contains("PC2") && s.contains("historical"))
        );
        assert_eq!(e.geometry_status, d::GeometryStatus::NotApplicable);
        assert!(e.spans.is_empty());
        assert!(e.tool.is_none() && e.object_id.is_none() && e.feed_mm_s.is_none());
        assert_eq!(e.volumes.desired_mm3, Some(0.));
        assert_eq!(e.volumes.commanded_mm3, Some(0.));
        assert_eq!(e.volumes.deposited_command_mm3, Some(0.));
        assert_eq!(e.volumes.simulated_delivered_mm3, None);
    }
    let expected = count as f64 * 2. * f64::from(milliseconds) / 1000.;
    assert!((commanded_seconds - expected).abs() <= expected.abs() * 1e-15);
}

#[test]
fn captured_two_beeps_bind_pin_source_and_conditional_two_second_dwell() {
    let machine = machine();
    let action =
        l::resolve_machine_command(&machine, "BEEP I=2 DUR=500", &d::Limits::default()).unwrap();
    assert_sequence(&action, 2, 500);
    let body = machine.capture["config"]["gcode_macro BEEP"]["gcode"]
        .as_str()
        .unwrap();
    assert_eq!(action.snapshot_sha256, machine.snapshot_sha256);
    assert_eq!(
        action.source_sections["gcode_macro BEEP"],
        evidence::digest_bytes(body.as_bytes())
    );
    let pin = &machine.capture["config"]["output_pin beeper"];
    assert_eq!(pin["pin"], "PC2");
    assert_eq!(pin["pwm"], "false");
    assert_eq!(
        action.source_sections["output_pin beeper"],
        m::canonical_hash(pin).unwrap()
    );
    for source in &action.source_commands {
        assert_eq!(body.lines().nth(source.line - 1).unwrap(), source.template);
    }
    let assumptions = action
        .runtime_assumptions
        .iter()
        .filter(|a| a.pointer == "/status/save_variables/variables/beep")
        .collect::<Vec<_>>();
    assert_eq!(assumptions.len(), 1);
    assert_eq!(assumptions[0].captured_value, 1);
    assert_eq!(assumptions[0].predicate, l::RuntimePredicate::ExactValue);
    assert_eq!(assumptions[0].snapshot_sha256, machine.snapshot_sha256);
    assert!(assumptions[0].dispatch_requirement.contains("live"));
    assert!(
        action
            .unresolved
            .iter()
            .any(|s| s.contains("2000 ms") && s.contains("only if beep == 1"))
    );
    let reopened: l::ResolvedMachineAction =
        serde_json::from_slice(&serde_json::to_vec(&action).unwrap()).unwrap();
    assert_eq!(reopened, action);
}

#[test]
fn defaults_fractional_int_conversion_and_zero_iterations_match_captured_rules() {
    let machine = machine();
    for (raw, count, duration) in [
        ("BEEP", 1, 100),
        ("BEEP DUR=250", 1, 250),
        ("BEEP I=2", 2, 100),
        ("BEEP DUR=500.9 I=2.9", 2, 500),
        ("BEEP I=2e0 DUR=5.009e2", 2, 500),
        ("BEEP I=+1 DUR=0.9", 1, 0),
        ("BEEP I=0", 0, 100),
        ("BEEP I=0.9 DUR=500", 0, 500),
    ] {
        let action = l::resolve_machine_command(&machine, raw, &d::Limits::default()).unwrap();
        assert_sequence(&action, count, duration);
        assert!(action.source_sections.contains_key("output_pin beeper"));
        assert!(
            action
                .unresolved
                .iter()
                .any(|s| s.contains("BEEP conditional runtime assumption"))
        );
    }
}

#[test]
fn expansion_budget_and_integer_representation_bounds_are_enforced() {
    let machine = machine();
    let exact = d::Limits {
        max_events: 8,
        ..d::Limits::default()
    };
    let action = l::resolve_machine_command(&machine, "BEEP I=2 DUR=500", &exact).unwrap();
    assert_sequence(&action, 2, 500);
    for max_events in [1, 4, 7] {
        let limits = d::Limits {
            max_events,
            ..exact.clone()
        };
        assert_eq!(
            l::resolve_machine_command(&machine, "BEEP I=2 DUR=500", &limits)
                .unwrap_err()
                .code,
            "budget_exceeded"
        );
    }
    assert_eq!(
        l::resolve_machine_command(&machine, "BEEP I=9007199254740991", &exact)
            .unwrap_err()
            .code,
        "budget_exceeded"
    );
    // Even an unlimited caller count may not overflow aggregate milliseconds.
    let overflow = d::Limits {
        max_events: usize::MAX,
        ..exact.clone()
    };
    assert_eq!(
        l::resolve_machine_command(
            &machine,
            "BEEP I=9007199254740991 DUR=4294967295",
            &overflow
        )
        .unwrap_err()
        .code,
        "budget_exceeded"
    );
    let bound = l::resolve_machine_command(&machine, "BEEP I=1 DUR=4294967295", &exact).unwrap();
    assert_sequence(&bound, 1, u32::MAX);
    let short = d::Limits {
        max_line_bytes: 4,
        ..exact
    };
    assert_eq!(
        l::resolve_machine_command(&machine, "BEEP I=1", &short)
            .unwrap_err()
            .code,
        "budget_exceeded"
    );
}

#[test]
fn invalid_and_unknown_arguments_cannot_silently_become_zero_or_defaults() {
    let machine = machine();
    for raw in [
        "BEEP I=-1",
        "BEEP DUR=-1",
        "BEEP I=-0.2",
        "BEEP DUR=-0.2",
        "BEEP I=NaN",
        "BEEP DUR=inf",
        "BEEP I=1e309",
        "BEEP DUR=-inf",
        "BEEP I=9007199254740992",
        "BEEP DUR=4294967296",
        "BEEP I=abc",
        "BEEP I=",
        "BEEP DUR={100}",
        "BEEP DUR=\"100\"",
        "BEEP I=1_000",
    ] {
        assert_eq!(
            l::resolve_machine_command(&machine, raw, &d::Limits::default())
                .unwrap_err()
                .code,
            "invalid_macro_argument",
            "{raw}"
        );
    }
    for raw in [
        "BEEP I=1 I=2",
        "BEEP DUR=1 DUR=2",
        "BEEP F=100",
        "BEEP I2",
        "BEEP I",
        "BEEP 💥",
        "BEEP I=1 ;ignore",
        "BEEP I=1\nG1 X5",
    ] {
        assert_eq!(
            l::resolve_machine_command(&machine, raw, &d::Limits::default())
                .unwrap_err()
                .code,
            "unsupported_macro_argument",
            "{raw}"
        );
    }
}

#[test]
fn altered_macro_pin_or_saved_value_cannot_reuse_historical_binding() {
    let machine = machine();
    for (pointer, value) in [
        (
            "/config/gcode_macro BEEP/gcode",
            serde_json::json!("SET_PIN PIN=beeper VALUE=1"),
        ),
        ("/config/output_pin beeper/pwm", serde_json::json!("true")),
        ("/config/output_pin beeper/pin", serde_json::json!("PC3")),
        ("/variables/beep", serde_json::json!(0)),
    ] {
        let mut changed = machine.clone();
        *changed.capture.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            l::resolve_machine_command(&changed, "BEEP", &d::Limits::default())
                .unwrap_err()
                .code,
            "machine_mismatch"
        );
    }
}

#[test]
fn nested_print_end_keeps_beep_dwells_and_real_firmware_blockers() {
    let machine = machine();
    let action = l::resolve_machine_command(&machine, "PRINT_END", &d::Limits::default()).unwrap();
    let records = action
        .source_commands
        .iter()
        .filter(|s| s.section == "gcode_macro BEEP")
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 8);
    let mut seconds = 0.;
    for (index, source) in records.iter().enumerate() {
        assert_eq!(source.line, 8 + index % 4);
        assert_eq!(source.effect_end, source.effect_start + 1);
        let e = &action.effects[source.effect_start];
        assert_eq!(e.raw_command.as_deref(), Some(source.command.as_str()));
        assert!(e.execution_uncertain);
        assert_eq!(source.conditions, ["beep == 1"]);
        if let d::Timing::Dwell { seconds: dwell } = e.timing {
            seconds += dwell;
        }
    }
    assert_eq!(seconds, 2.);
    assert!(
        action
            .unresolved
            .iter()
            .any(|s| s.contains("PRINT_END") && s.contains("Box"))
    );
    assert!(
        action
            .unresolved
            .iter()
            .any(|s| s.contains("BEEP conditional runtime assumption"))
    );
    assert!(
        action
            .effects
            .iter()
            .any(|e| matches!(e.kind, d::EventKind::Opaque { .. }))
    );
}
