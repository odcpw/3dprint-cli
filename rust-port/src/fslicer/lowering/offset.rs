//! The captured set_zoffset assignment only. save_zoffset reads execution-time
//! homing_origin.z and is deliberately outside this historical-input subset.
use super::{
    LoweringFailure, MachineProfile, ResolvedMachineAction, RuntimeAssumption, RuntimePredicate,
    SourceCommand, fail,
};
use crate::{
    deposition::{
        Event, EventKind, ExtrusionRole, GeometryStatus, Limits, LocalProfile, Timing, Volumes,
    },
    evidence,
};
use std::collections::BTreeMap;

const SECTION: &str = "gcode_macro set_zoffset";
const POINTER: &str = "/status/save_variables/variables/z_offset";
const TEMPLATE: &str = "SET_GCODE_OFFSET Z={z} MOVE=0";

/// Append one source-located offset state assignment with no immediate move.
/// The resolver assigns final event IDs. Every refusal precedes semantic writes
/// to the caller's expansion, including its existing effects and assumptions.
pub(super) fn append(
    machine: &MachineProfile,
    raw: &str,
    limits: &Limits,
    action: &mut ResolvedMachineAction,
) -> Result<(), LoweringFailure> {
    if raw.len() > limits.max_line_bytes || raw.len() as u64 > limits.max_input_bytes {
        return Err(fail(
            "budget_exceeded",
            "set_zoffset invocation exceeds input/line budget.",
        ));
    }
    if raw.contains(['\r', '\n']) || raw.trim() != "set_zoffset" {
        return Err(fail(
            "unsupported_macro_argument",
            "Only the captured no-argument set_zoffset call is supported.",
        ));
    }
    let start = action.effects.len();
    let end = start
        .checked_add(1)
        .filter(|&n| n <= limits.max_events)
        .ok_or_else(|| {
            fail(
                "budget_exceeded",
                "set_zoffset exceeds remaining event budget.",
            )
        })?;
    action.source_commands.len().checked_add(1).ok_or_else(|| {
        fail(
            "budget_exceeded",
            "set_zoffset source record count overflow.",
        )
    })?;
    machine.validate(limits)?;
    if action.snapshot_sha256 != machine.snapshot_sha256 {
        return Err(fail(
            "machine_mismatch",
            "set_zoffset caller is bound to a different capture.",
        ));
    }
    let body = machine.capture["config"][SECTION]["gcode"]
        .as_str()
        .ok_or_else(|| {
            fail(
                "macro_source_mismatch",
                "Captured set_zoffset body is absent.",
            )
        })?;
    if !body.lines().map(str::trim).eq([
        "",
        "{% set z = printer.save_variables.variables.z_offset|default(0) %}",
        TEMPLATE,
    ]) {
        return Err(fail(
            "macro_source_mismatch",
            "set_zoffset differs from the supported captured assignment.",
        ));
    }
    let digest = evidence::digest_bytes(body.as_bytes());
    if action
        .source_sections
        .get(SECTION)
        .is_some_and(|prior| prior != &digest)
    {
        return Err(fail(
            "macro_source_mismatch",
            "set_zoffset source conflicts with the caller's binding.",
        ));
    }
    let captured = &machine.capture["variables"]["z_offset"];
    let z = captured.as_f64().filter(|z| z.is_finite() && *z == 0.)
        .ok_or_else(|| fail("missing_runtime_assumption", "set_zoffset requires the exact historical saved z_offset=0.0; no missing or live value is inferred."))?;
    let mut add_assumption = true;
    for prior in action
        .runtime_assumptions
        .iter()
        .filter(|a| a.pointer == POINTER)
    {
        if prior.captured_value != *captured
            || prior.snapshot_sha256 != machine.snapshot_sha256
            || prior.predicate != RuntimePredicate::ExactValue
        {
            return Err(fail(
                "runtime_assumption_mismatch",
                "set_zoffset runtime assumption conflicts with the captured input.",
            ));
        }
        add_assumption = false;
    }
    let arguments = format!("Z={captured} MOVE=0");
    let command = format!("SET_GCODE_OFFSET {arguments}");
    let scope = format!(
        "set_zoffset assumes historical {POINTER}={captured} from snapshot {}; re-verify live before dispatch. MOVE=0 assigns the coordinate offset without an immediate move; it does not establish homing, position or installed firmware qualification. save_zoffset and execution-time homing_origin.z remain unresolved.",
        machine.snapshot_sha256
    );
    let event = Event {
        id: String::new(),
        // Macro location belongs to SourceCommand, never a G-code file line.
        source_line: None,
        raw_command: Some(command.clone()),
        kind: EventKind::State {
            command: "SET_GCODE_OFFSET".into(),
            parameters: BTreeMap::from([("Z".into(), z), ("MOVE".into(), 0.)]),
            raw_arguments: arguments,
        },
        timing: Timing::OrderedState,
        tool: None,
        object_id: None,
        donor_object: None,
        donor_role: None,
        extrusion_role: ExtrusionRole::Auxiliary,
        layer: 0,
        stratum: None,
        material_id: None,
        profile: LocalProfile::default(),
        feed_mm_s: None,
        volumes: Volumes {
            desired_mm3: Some(0.),
            commanded_mm3: Some(0.),
            deposited_command_mm3: Some(0.),
            simulated_delivered_mm3: None,
        },
        spans: Vec::new(),
        geometry_status: GeometryStatus::NotApplicable,
        execution_uncertain: true,
        diagnostics: vec![scope.clone()],
    };
    action
        .effects
        .try_reserve(1)
        .map_err(|_| fail("budget_exceeded", "Cannot allocate offset event."))?;
    action
        .source_commands
        .try_reserve(1)
        .map_err(|_| fail("budget_exceeded", "Cannot allocate offset source record."))?;
    action.source_sections.insert(SECTION.into(), digest);
    if add_assumption {
        action.runtime_assumptions.push(RuntimeAssumption {
            pointer: POINTER.into(), captured_value: captured.clone(),
            snapshot_sha256: machine.snapshot_sha256.clone(), predicate: RuntimePredicate::ExactValue,
            dispatch_requirement: "Re-verify saved z_offset live before dispatch; the historical value does not establish the current coordinate offset or homing state.".into(),
        });
    }
    action.effects.push(event);
    action.source_commands.push(SourceCommand {
        section: SECTION.into(),
        line: 3,
        template: TEMPLATE.into(),
        command,
        conditions: Vec::new(),
        effect_start: start,
        effect_end: end,
    });
    action.unresolved.push(scope);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine() -> MachineProfile {
        MachineProfile::captured_q2(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
            "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
            &Limits::default(),
        )
        .unwrap()
    }

    #[test]
    fn nested_remaining_budget_is_checked_without_partial_offset_append() {
        let machine = machine();
        let limits = Limits::default();
        let mut action = super::super::resolve_machine_command(&machine, "M400", &limits).unwrap();
        let before = action.clone();
        assert_eq!(
            append(
                &machine,
                "set_zoffset",
                &Limits {
                    max_events: 1,
                    ..limits.clone()
                },
                &mut action
            )
            .unwrap_err()
            .code,
            "budget_exceeded"
        );
        assert_eq!(action, before);
        append(
            &machine,
            "set_zoffset",
            &Limits {
                max_events: 2,
                ..limits
            },
            &mut action,
        )
        .unwrap();
        assert_eq!(action.effects.len(), 2);
        assert_eq!(action.effects[0], before.effects[0]);
        assert_eq!(action.effects[1].source_line, None);
        assert_eq!(action.source_commands.len(), 1);
        assert_eq!(
            (
                action.source_commands[0].effect_start,
                action.source_commands[0].effect_end
            ),
            (1, 2)
        );
    }

    #[test]
    fn conflicting_caller_assumption_is_not_replaced_by_historical_zero() {
        let machine = machine();
        let limits = Limits::default();
        let mut action = super::super::resolve_machine_command(&machine, "M400", &limits).unwrap();
        action.runtime_assumptions.push(RuntimeAssumption {
            pointer: POINTER.into(),
            captured_value: serde_json::json!(0.1),
            snapshot_sha256: machine.snapshot_sha256.clone(),
            predicate: RuntimePredicate::ExactValue,
            dispatch_requirement: "Planted conflicting assumption".into(),
        });
        let before = action.clone();
        assert_eq!(
            append(&machine, "set_zoffset", &limits, &mut action)
                .unwrap_err()
                .code,
            "runtime_assumption_mismatch"
        );
        assert_eq!(action, before);
    }
}
