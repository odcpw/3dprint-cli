//! Independently checked nominal native-body command quantities. V*F/L is the
//! same arithmetic used by donor command accounting. It is not delivered flow,
//! effective firmware feed, measured quality or a complete print-time model.
use super::{OptimizationFailure, fail, search::*};
use crate::{deposition as d, evidence, lowering as l};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const METRIC: &str = "peak_commanded_flow_mm3_s";
pub const AGREEMENT_POINTER: &str = "/command_accounting/native_body_peak_commanded_flow_mm3_s";
pub const BASIS: &str = "native Phase::Deposition commands: deposited-command mm3 * nominal XYZ feed mm/s / XYZ length mm; excludes startup/ending and pure-E actions; not effective or delivered flow; the frozen absolute and relative agreement tolerances apply to each matched command separately and to the peak";
pub const CAP_SCOPE: &str = "Body-only native Phase::Deposition cap. Startup, prime, purge, pure-E recover and ending commands are not covered and remain under their own gates.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSample {
    pub volume_mm3: f64,
    pub length_mm: f64,
    pub feed_mm_s: f64,
    pub flow_mm3_s: f64,
    pub nominal_feed_time_s: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowRow {
    pub event_index: usize,
    pub event_id: String,
    pub event_sha256: String,
    pub source_line: usize,
    pub origin: l::CommandOrigin,
    pub direct: CommandSample,
    pub emitted: CommandSample,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Totals {
    pub peak_mm3_s: f64,
    pub volume_mm3: f64,
    /// Sum L/F for exactly these deposition commands. Excludes acceleration,
    /// waits, travel, priming and ending; never used as whole-program duration.
    pub nominal_feed_time_s: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandedFlow {
    pub schema: String,
    pub target_sha256: String,
    pub execution_sha256: String,
    pub gcode_sha256: String,
    pub observed_sha256: String,
    pub machine_sha256: String,
    pub scope: String,
    pub checked_executable_commands: usize,
    pub excluded_non_deposition_commands: usize,
    pub rows: Vec<FlowRow>,
    pub direct: Totals,
    pub emitted: Totals,
    /// These are preserved facts, not grounds to waive any whole causal gate.
    pub full_audit_complete: bool,
    pub unresolved_execution_count: usize,
}
fn sample(event: &d::Event, line: usize) -> Result<CommandSample, OptimizationFailure> {
    let located = |message: &str| {
        fail(
            "unknown_native_command_flow",
            format!("Event {} / G-code line {line}: {message}", event.id),
        )
    };
    if !matches!(event.kind, d::EventKind::Motion) || event.spans.len() != 1 {
        return Err(located("one explicit depositing linear span required"));
    }
    let span = &event.spans[0];
    let volume = span
        .volumes
        .deposited_command_mm3
        .ok_or_else(|| located("deposited-command volume is missing"))?;
    let feed = event
        .feed_mm_s
        .ok_or_else(|| located("nominal feed is missing"))?;
    if event.volumes.deposited_command_mm3 != Some(volume)
        || !volume.is_finite()
        || volume <= 0.
        || !feed.is_finite()
        || feed <= 0.
        || span
            .start
            .0
            .iter()
            .chain(span.end.0.iter())
            .any(|n| !n.is_finite())
    {
        return Err(located(
            "positive finite volume/feed and complete XYZ required",
        ));
    }
    let length = span
        .start
        .0
        .iter()
        .zip(span.end.0)
        .map(|(a, b)| (b - a).powi(2))
        .sum::<f64>()
        .sqrt();
    let flow = volume * feed / length;
    let time = length / feed;
    if !length.is_finite()
        || length <= 0.
        || !flow.is_finite()
        || flow <= 0.
        || !time.is_finite()
        || time <= 0.
    {
        return Err(located(
            "zero/overflowing length, flow or nominal feed time",
        ));
    }
    Ok(CommandSample {
        volume_mm3: volume,
        length_mm: length,
        feed_mm_s: feed,
        flow_mm3_s: flow,
        nominal_feed_time_s: time,
    })
}
fn total<'a>(rows: impl Iterator<Item = &'a CommandSample>) -> Result<Totals, OptimizationFailure> {
    let mut result = Totals {
        peak_mm3_s: 0.,
        volume_mm3: 0.,
        nominal_feed_time_s: 0.,
    };
    for row in rows {
        if ![
            row.volume_mm3,
            row.length_mm,
            row.feed_mm_s,
            row.flow_mm3_s,
            row.nominal_feed_time_s,
        ]
        .iter()
        .all(|v| v.is_finite() && *v > 0.)
            || row.flow_mm3_s != row.volume_mm3 * row.feed_mm_s / row.length_mm
            || row.nominal_feed_time_s != row.length_mm / row.feed_mm_s
        {
            return Err(fail(
                "invalid_native_command_flow",
                "Nonfinite or inconsistent command arithmetic.",
            ));
        }
        result.peak_mm3_s = result.peak_mm3_s.max(row.flow_mm3_s);
        result.volume_mm3 += row.volume_mm3;
        result.nominal_feed_time_s += row.nominal_feed_time_s;
    }
    if ![
        result.peak_mm3_s,
        result.volume_mm3,
        result.nominal_feed_time_s,
    ]
    .iter()
    .all(|v| v.is_finite() && *v > 0.)
    {
        return Err(fail(
            "unknown_native_command_flow",
            "No finite positive complete deposition command accounting.",
        ));
    }
    Ok(result)
}
/// Repeats full FS03 semantic/final-byte audit, then computes FS02 independently.
/// Never interprets a caller-supplied digest or sidecar as sufficient authority.
pub fn account(
    plan: &l::ExecutionPlan,
    output: &l::LoweredOutput,
    limits: &d::Limits,
) -> Result<CommandedFlow, OptimizationFailure> {
    let audit = l::audit(plan, output.gcode.as_bytes(), &output.sidecar, limits)
        .map_err(|e| fail(&e.code, e.message))?;
    after_audit(plan, output, &audit, limits)
}
/// Only native generation/reopening/evaluation calls this after its real audit.
/// It avoids another complete semantic replay inside the same bounded call.
pub(crate) fn after_audit(
    plan: &l::ExecutionPlan,
    output: &l::LoweredOutput,
    audit: &l::AuditReport,
    limits: &d::Limits,
) -> Result<CommandedFlow, OptimizationFailure> {
    let d::ScheduleSource::Native { intent } = &plan.schedule.source else {
        return Err(fail("not_native", "Native command-flow source required."));
    };
    let gcode_sha256 = evidence::digest_bytes(output.gcode.as_bytes());
    if audit.execution_sha256 != plan.sha256
        || audit.gcode_sha256 != gcode_sha256
        || audit.sidecar_sha256 != output.sidecar.sha256
        || plan.events.len() != plan.origins.len()
        || plan.events.len() != output.sidecar.commands.len()
    {
        return Err(fail(
            "native_flow_binding",
            "Flow accounting audit hashes or executable origin partition differ.",
        ));
    }
    if !audit.nominal_geometry_verified {
        return Err(fail(
            "unknown_native_command_flow",
            "Native nominal geometry is unverified; command-flow accounting cannot establish this gate.",
        ));
    }
    if plan.events.len() > limits.max_events {
        return Err(fail(
            "resource_budget",
            format!(
                "Native execution has {} events, exceeding the unchanged caller ceiling {}.",
                plan.events.len(),
                limits.max_events
            ),
        ));
    }
    let observed = d::import_reader(
        output.gcode.as_bytes(),
        &d::ImportOptions {
            dialect: d::Dialect::Qidi,
            filament_diameter_mm: BTreeMap::from([(0, plan.machine.filament_diameter_mm())]),
            limits: limits.clone(),
            ..d::ImportOptions::default()
        },
    )?;
    let mut imported = observed.events.iter().filter(|e| e.raw_command.is_some());
    let mut rows = Vec::new();
    let mut excluded = 0;
    for (i, mapped) in output.sidecar.commands.iter().enumerate() {
        let actual = imported.next().ok_or_else(|| {
            fail(
                "native_flow_partition",
                "Missing actual executable command.",
            )
        })?;
        let event = &plan.events[i];
        let origin = &plan.origins[i];
        if actual.source_line != Some(mapped.line)
            || mapped.event_index != i
            || mapped.event_id != event.id
            || &mapped.origin != origin
            || mapped.event != *event
        {
            return Err(fail(
                "native_flow_partition",
                format!("Event {i}: emitted command/origin bijection differs."),
            ));
        }
        if origin.phase != l::Phase::Deposition {
            excluded += 1;
            continue;
        }
        if origin.native_path.is_none() || origin.native_span.is_none() {
            return Err(fail(
                "native_flow_partition",
                format!("Event {i}: native deposition attribution missing."),
            ));
        }
        rows.push(FlowRow {
            event_index: i,
            event_id: event.id.clone(),
            event_sha256: crate::manufacturing::canonical_hash(event)
                .map_err(|e| fail(&e.code, e.message))?,
            source_line: mapped.line,
            origin: origin.clone(),
            direct: sample(event, mapped.line)?,
            emitted: sample(actual, mapped.line)?,
        });
    }
    if imported.next().is_some() || rows.len() + excluded != plan.events.len() {
        return Err(fail(
            "native_flow_partition",
            "Every actual executable command must be accounted for exactly once.",
        ));
    }
    let result = CommandedFlow {
        schema: "3dp/native-command-flow/1".into(),
        target_sha256: intent.manufacturing.single()?.plan().target_sha256().into(),
        execution_sha256: plan.sha256.clone(),
        gcode_sha256,
        observed_sha256: observed.sha256,
        machine_sha256: plan
            .machine
            .content_hash()
            .map_err(|e| fail(&e.code, e.message))?,
        scope: BASIS.into(),
        checked_executable_commands: plan.events.len(),
        excluded_non_deposition_commands: excluded,
        direct: total(rows.iter().map(|r| &r.direct))?,
        emitted: total(rows.iter().map(|r| &r.emitted))?,
        rows,
        full_audit_complete: audit.complete,
        unresolved_execution_count: plan.unresolved.len(),
    };
    super::serialized_size(
        &result,
        usize::try_from(limits.max_document_bytes)
            .map_err(|_| fail("retention_budget", "Command-flow document bound overflow."))?,
    )?;
    Ok(result)
}
/// Mathematical agreement only. Native evaluation always regenerates account()
/// from actual bytes; a deserialized CommandedFlow is never feasibility authority.
pub fn assess(
    accounting: &CommandedFlow,
    inputs: &FrozenInputs,
) -> Result<(Metric, Gate), OptimizationFailure> {
    inputs.validate()?;
    if accounting.schema != "3dp/native-command-flow/1"
        || accounting.scope != BASIS
        || accounting.target_sha256 != inputs.target_sha256()
        || accounting
            .rows
            .len()
            .checked_add(accounting.excluded_non_deposition_commands)
            != Some(accounting.checked_executable_commands)
        || accounting.direct != total(accounting.rows.iter().map(|r| &r.direct))?
        || accounting.emitted != total(accounting.rows.iter().map(|r| &r.emitted))?
    {
        return Err(fail(
            "native_flow_binding",
            "Command accounting target, partition or arithmetic changed.",
        ));
    }
    let mut last_index = None;
    let mut last_line = None;
    for row in &accounting.rows {
        if row.event_index >= accounting.checked_executable_commands
            || row.source_line == 0
            || last_index.is_some_and(|previous| row.event_index <= previous)
            || last_line.is_some_and(|previous| row.source_line <= previous)
            || row.origin.phase != l::Phase::Deposition
            || row.origin.native_path.is_none()
            || row.origin.native_span.is_none()
        {
            return Err(fail(
                "native_flow_binding",
                "Located native deposition partition changed.",
            ));
        }
        last_index = Some(row.event_index);
        last_line = Some(row.source_line);
    }
    let mut gate = Gate {
        name: "native_command_flow_agreement".into(),
        state: GateState::Unknown,
        detail: format!(
            "Missing frozen tolerance at {AGREEMENT_POINTER}; numerical command agreement is not execution or physical qualification."
        ),
    };
    let tolerances = super::native::prediction_tolerances(inputs)?;
    if let Some(t) = tolerances.iter().find(|t| t.pointer == AGREEMENT_POINTER) {
        let mut failures = Vec::new();
        let mut failed_count = 0usize;
        let close = |a: f64, b: f64| {
            let bound = t.absolute + t.relative * a.abs().max(b.abs());
            bound.is_finite() && (a - b).abs() <= bound
        };
        for row in &accounting.rows {
            if !close(row.direct.flow_mm3_s, row.emitted.flow_mm3_s) {
                failed_count += 1;
                // Samples are bounded; the total still covers every row.
                if failures.len() < 8 {
                    failures.push(format!(
                        "event {} line {}",
                        row.event_index, row.source_line
                    ));
                }
            }
        }
        let peak_failed = !close(accounting.direct.peak_mm3_s, accounting.emitted.peak_mm3_s);
        gate.state = if failed_count > 0 || peak_failed {
            GateState::Fail
        } else {
            GateState::Pass
        };
        gate.detail = format!(
            "Each command pair and the peak use frozen absolute {} mm3/s, relative {}; failed_count={failed_count}; checked_count={}; peak_failed={peak_failed}; sample_limit=8; failed_samples={failures:?}. Command quantities only; whole causal and physical gates remain.",
            t.absolute,
            t.relative,
            accounting.rows.len()
        );
    }
    let lo = accounting
        .direct
        .peak_mm3_s
        .min(accounting.emitted.peak_mm3_s)
        .next_down();
    let hi = accounting
        .direct
        .peak_mm3_s
        .max(accounting.emitted.peak_mm3_s)
        .next_up();
    let interval = (lo.is_finite() && hi.is_finite()).then_some(Interval {
        lower: lo,
        upper: hi,
    });
    let metric = Metric { name: METRIC.into(), unit: "mm3/s".into(), basis: BASIS.into(), interval,
        evidence: MetricEvidence::CommandModel, eligible: gate.state == GateState::Pass && interval.is_some(),
        reason: "Outward enclosure of direct and independently reopened nominal command peaks; not confidence bounds, measured quality or effective firmware flow. Feasibility still requires every existing hard gate.".into() };
    Ok((metric, gate))
}
pub(crate) fn bound_gate(peak: Option<f64>, maximum: f64) -> Gate {
    Gate {
        name: "native_command_flow_bound".into(),
        state: match peak {
            Some(v) if v.is_finite() && v > 0. && maximum.is_finite() && maximum > 0. => {
                if v <= maximum {
                    GateState::Pass
                } else {
                    GateState::Fail
                }
            }
            _ => GateState::Unknown,
        },
        detail: format!(
            "Actual emitted body deposition peak {peak:?} mm3/s; immutable process limit {maximum} mm3/s. {CAP_SCOPE} Serialization rounding can exceed this unchanged cap; no automatic widening or delivered-flow claim."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_nonfinite_or_zero_span_cannot_be_a_known_flow() {
        let options = d::ImportOptions {
            filament_diameter_mm: BTreeMap::from([(0, 1.75)]),
            ..d::ImportOptions::default()
        };
        let source = b"G21\nG90\nM83\nT0\nG92 E0\nG1 X0 Y0 Z0.2 F600\n;WIDTH:0.4\n;HEIGHT:0.2\nG1 X10 Y0 Z0.2 E1 F600\n";
        let plan = d::import_reader(&source[..], &options).unwrap();
        let event = plan
            .events
            .iter()
            .find(|e| e.source_line == Some(9))
            .unwrap();
        let valid = sample(event, 9).unwrap();
        assert_eq!(valid.length_mm, 10.);
        assert_eq!(valid.nominal_feed_time_s, 1.);
        for kind in 0..5 {
            let mut changed = event.clone();
            match kind {
                0 => changed.feed_mm_s = None,
                1 => changed.feed_mm_s = Some(f64::INFINITY),
                2 => changed.spans[0].end = changed.spans[0].start,
                3 => changed.spans[0].volumes.deposited_command_mm3 = None,
                _ => changed.spans[0].end.0[0] = f64::NAN,
            }
            let error = sample(&changed, 9).unwrap_err();
            assert_eq!(error.code, "unknown_native_command_flow");
            assert!(error.message.contains("G-code line 9"));
        }
        let huge = CommandSample {
            volume_mm3: f64::MAX * 0.75,
            length_mm: 1.,
            feed_mm_s: 1.,
            flow_mm3_s: f64::MAX * 0.75,
            nominal_feed_time_s: 1.,
        };
        assert!(total([&huge, &huge].into_iter()).is_err());
        assert_eq!(bound_gate(None, 10.).state, GateState::Unknown);
        assert_eq!(bound_gate(Some(2.), 1.).state, GateState::Fail);
        assert_eq!(bound_gate(Some(2.), 2.).state, GateState::Pass);
    }
}
