//! Exact captured BEEP subset, not a Jinja interpreter or a live GPIO claim.
//! Numeric arguments are nonnegative finite numbers, truncated as by `|int`.
//! Integer limits below are representation bounds, not printer recommendations.
use super::{
    LoweringFailure, MachineProfile, ResolvedMachineAction, RuntimeAssumption, RuntimePredicate,
    SourceCommand, fail, hash,
};
use crate::{
    deposition::{
        Event, EventKind, ExtrusionRole, GeometryStatus, Limits, LocalProfile, Timing, Volumes,
    },
    evidence,
};
use std::collections::BTreeMap;

const SECTION: &str = "gcode_macro BEEP";
const PIN: &str = "output_pin beeper";
const POINTER: &str = "/status/save_variables/variables/beep";
const BODY: [&str; 13] = [
    "",
    "{% set i = params.I|default(1)|int %}",
    "{% set dur = params.DUR|default(100)|int %}",
    "{% set beep = printer.save_variables.variables.beep|default(0) %}",
    "",
    "{% if beep == 1 %}",
    "{% for iteration in range(i|int) %}",
    "SET_PIN PIN=beeper VALUE=1",
    "G4 P{dur}",
    "SET_PIN PIN=beeper VALUE=0",
    "G4 P{dur}",
    "{% endfor %}",
    "{% endif %}",
];

fn integer(raw: &str, name: &str, maximum: u64) -> Result<u64, LoweringFailure> {
    // Limit to numeric spelling. Jinja's fallback-to-zero for invalid strings is
    // deliberately unsupported, so a misspelt command cannot silently succeed.
    let numeric = raw
        .bytes()
        .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b));
    let value = raw.parse::<f64>().ok().filter(|v| v.is_finite());
    let value = value.filter(|v| numeric && *v >= 0. && v.trunc() <= maximum as f64)
        .ok_or_else(|| fail("invalid_macro_argument", format!("BEEP {name} must truncate to a nonnegative integer <= {maximum}; invalid, nonfinite and negative values are not supported.")))?;
    Ok(value.trunc() as u64)
}

fn parameters(raw: &str, limits: &Limits) -> Result<(usize, u32), LoweringFailure> {
    if raw.len() > limits.max_line_bytes || raw.len() as u64 > limits.max_input_bytes {
        return Err(fail(
            "budget_exceeded",
            "BEEP invocation exceeds input/line budget.",
        ));
    }
    if raw.contains(['\n', '\r']) {
        return Err(fail(
            "unsupported_macro_argument",
            "BEEP requires one command line.",
        ));
    }
    let mut words = raw.split_whitespace();
    if words.next() != Some("BEEP") {
        return Err(fail(
            "unsupported_macro_argument",
            "Expected the captured BEEP command.",
        ));
    }
    let (mut count, mut duration) = (None, None);
    for word in words {
        let (key, value) = word.split_once('=').ok_or_else(|| {
            fail(
                "unsupported_macro_argument",
                "BEEP uses named I= and DUR= arguments.",
            )
        })?;
        match key {
            "I" if count.is_none() => {
                // All integers through 2^53-1 survive the numeric conversion.
                count = Some(integer(value, key, 9_007_199_254_740_991)?);
            }
            "DUR" if duration.is_none() => duration = Some(integer(value, key, u32::MAX.into())?),
            _ => {
                return Err(fail(
                    "unsupported_macro_argument",
                    "Unknown or duplicate BEEP argument.",
                ));
            }
        }
    }
    Ok((
        usize::try_from(count.unwrap_or(1)).map_err(|_| {
            fail(
                "budget_exceeded",
                "BEEP iteration count exceeds addressable capacity.",
            )
        })?,
        duration.unwrap_or(100) as u32,
    ))
}

fn effect(command: String, kind: EventKind, timing: Timing, scope: &str) -> Event {
    Event {
        id: String::new(),
        // SourceCommand carries the macro section and line; this is no file line.
        source_line: None,
        raw_command: Some(command),
        kind,
        timing,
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
        diagnostics: vec![scope.into()],
    }
}

/// Append the exact finite BEEP branch to an existing expansion. Effect/source
/// indices include the caller's existing effects. The root resolver assigns final
/// IDs. All argument, source and capacity checks precede any semantic mutation.
pub(super) fn append(
    machine: &MachineProfile,
    raw: &str,
    limits: &Limits,
    action: &mut ResolvedMachineAction,
) -> Result<(), LoweringFailure> {
    let (count, duration) = parameters(raw, limits)?;
    let needed = count
        .checked_mul(4)
        .ok_or_else(|| fail("budget_exceeded", "BEEP effect count overflow."))?;
    let end = action
        .effects
        .len()
        .checked_add(needed)
        .filter(|&end| end <= limits.max_events)
        .ok_or_else(|| {
            fail(
                "budget_exceeded",
                "BEEP expansion exceeds remaining event budget.",
            )
        })?;
    action
        .source_commands
        .len()
        .checked_add(needed)
        .ok_or_else(|| fail("budget_exceeded", "BEEP source record count overflow."))?;
    let dwell_ms = (count as u64)
        .checked_mul(u64::from(duration))
        .and_then(|n| n.checked_mul(2))
        .ok_or_else(|| {
            fail(
                "budget_exceeded",
                "BEEP total commanded dwell overflows milliseconds.",
            )
        })?;
    machine.validate(limits)?;
    if action.snapshot_sha256 != machine.snapshot_sha256 {
        return Err(fail(
            "machine_mismatch",
            "BEEP caller is bound to a different capture.",
        ));
    }
    let body = machine.capture["config"][SECTION]["gcode"]
        .as_str()
        .ok_or_else(|| fail("macro_source_mismatch", "Captured BEEP body is absent."))?;
    if !body.lines().map(str::trim).eq(BODY) {
        return Err(fail(
            "macro_source_mismatch",
            "BEEP template differs from the supported captured loop.",
        ));
    }
    let pin = &machine.capture["config"][PIN];
    if pin != &serde_json::json!({"pin":"PC2","pwm":"false","shutdown_value":"0","value":"0"}) {
        return Err(fail(
            "macro_source_mismatch",
            "Beeper is not the captured non-PWM PC2 output pin.",
        ));
    }
    let sections = [
        (SECTION, evidence::digest_bytes(body.as_bytes())),
        // Config sections without gcode use the common canonical JSON hash.
        (PIN, hash(pin)?),
    ];
    for (section, digest) in &sections {
        if action
            .source_sections
            .get(*section)
            .is_some_and(|prior| prior != digest)
        {
            return Err(fail(
                "macro_source_mismatch",
                "BEEP source conflicts with the caller's bound source.",
            ));
        }
    }
    let captured = &machine.capture["variables"]["beep"];
    if captured.as_i64() != Some(1) {
        return Err(fail(
            "missing_runtime_assumption",
            "This BEEP branch requires the exact historical beep=1 capture; no live value is inferred.",
        ));
    }
    let existing = action
        .runtime_assumptions
        .iter()
        .filter(|a| a.pointer == POINTER)
        .collect::<Vec<_>>();
    if existing.iter().any(|a| {
        a.captured_value != *captured
            || a.snapshot_sha256 != machine.snapshot_sha256
            || a.predicate != RuntimePredicate::ExactValue
    }) {
        return Err(fail(
            "runtime_assumption_mismatch",
            "BEEP runtime assumption conflicts with the captured input.",
        ));
    }
    let add_assumption = existing.is_empty();
    let scope = format!(
        "Conditional on {SECTION} line 6, beep == 1, using historical {POINTER}=1 from snapshot {}. Re-verify live before dispatch; this is not installed firmware qualification. Ordered non-PWM PC2 pin changes and commanded dwells only; no measured acoustic or scheduling duration.",
        machine.snapshot_sha256
    );
    // Reserve the complete bounded expansion before appending any effect. The
    // count check happens before this allocation, including nested caller usage.
    action
        .effects
        .try_reserve(needed)
        .map_err(|_| fail("budget_exceeded", "Cannot allocate bounded BEEP effects."))?;
    action.source_commands.try_reserve(needed).map_err(|_| {
        fail(
            "budget_exceeded",
            "Cannot allocate bounded BEEP source records.",
        )
    })?;
    for (section, digest) in sections {
        action.source_sections.insert(section.into(), digest);
    }
    if add_assumption {
        action.runtime_assumptions.push(RuntimeAssumption {
            pointer: POINTER.into(), captured_value: captured.clone(),
            snapshot_sha256: machine.snapshot_sha256.clone(), predicate: RuntimePredicate::ExactValue,
            dispatch_requirement: "Re-verify saved beep value live before dispatch; the historical enabled branch is an offline assumption, not a current printer observation.".into(),
        });
    }
    action.unresolved.push(format!("BEEP conditional runtime assumption: {count} iterations command {dwell_ms} ms total dwell only if beep == 1. Saved value and installed firmware must be re-verified; no other firmware blockers are resolved."));
    for _ in 0..count {
        for (line, value) in [(8, Some(1.)), (9, None), (10, Some(0.)), (11, None)] {
            let (command, kind, timing) = if let Some(value) = value {
                let args = format!("PIN=beeper VALUE={value}");
                (
                    format!("SET_PIN {args}"),
                    EventKind::State {
                        command: "SET_PIN".into(),
                        parameters: BTreeMap::from([("VALUE".into(), value)]),
                        raw_arguments: args,
                    },
                    Timing::OrderedState,
                )
            } else {
                (
                    format!("G4 P{duration}"),
                    EventKind::Wait {
                        condition: "dwell".into(),
                    },
                    Timing::Dwell {
                        seconds: f64::from(duration) / 1000.,
                    },
                )
            };
            let start = action.effects.len();
            action
                .effects
                .push(effect(command.clone(), kind, timing, &scope));
            action.source_commands.push(SourceCommand {
                section: SECTION.into(),
                line,
                template: BODY[line - 1].into(),
                command,
                conditions: vec!["beep == 1".into()],
                effect_start: start,
                effect_end: start + 1,
            });
        }
    }
    debug_assert_eq!(action.effects.len(), end);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_budget_is_checked_before_any_beep_append() {
        let limits = Limits::default();
        let machine = MachineProfile::captured_q2(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
            "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
            &limits,
        )
        .unwrap();
        let mut action = super::super::resolve_machine_command(&machine, "M400", &limits).unwrap();
        action
            .unresolved
            .push("Existing vendor firmware blocker".into());
        let before = action.clone();
        let tight = Limits {
            max_events: 4,
            ..limits.clone()
        };
        assert_eq!(
            append(&machine, "BEEP", &tight, &mut action)
                .unwrap_err()
                .code,
            "budget_exceeded"
        );
        assert_eq!(action, before);
        append(
            &machine,
            "BEEP",
            &Limits {
                max_events: 5,
                ..limits
            },
            &mut action,
        )
        .unwrap();
        assert_eq!(action.effects.len(), 5);
        assert_eq!(action.effects[0], before.effects[0]);
        assert!(
            action
                .unresolved
                .contains(&"Existing vendor firmware blocker".into())
        );
        assert_eq!(
            action
                .source_commands
                .iter()
                .map(|s| (s.effect_start, s.effect_end))
                .collect::<Vec<_>>(),
            vec![(1, 2), (2, 3), (3, 4), (4, 5)]
        );
    }
}
