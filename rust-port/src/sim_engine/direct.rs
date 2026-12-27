//! FS02 events -> the existing physical Engine/TimedStepper, without G-code formatting.
//! This adapter does not infer bead height from adjacent Z moves, invent heater
//! ramp times, or turn imported commanded volume into desired/delivered matter.
use super::{
    input,
    process::{self, Kind, MotionMachine, ProcessMove, TimedMove},
    run,
};
use crate::{deposition as d, lowering, manufacturing, simulation::SimFailure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn fail(code: &'static str, message: impl Into<String>) -> SimFailure {
    SimFailure::new(code, message, 1)
}
fn hash(v: &impl Serialize) -> Result<String, SimFailure> {
    manufacturing::canonical_hash(v).map_err(|e| fail("invalid_document", e.message))
}
/// A duration is an explicit input assumption, bound to the complete event and
/// source plan. It resolves elapsed time only, never unknown macro/state effects.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurationResolution {
    pub event_sha256: String,
    pub seconds: f64,
    pub source: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectOptions {
    /// Required when supplying durations. Prevents reuse against a changed plan.
    /// Both execution and audited-emitted routes bind the source ExecutionPlan;
    /// observed routes bind their ObservedCommandPlan. Reimport is not new intent.
    pub duration_plan_sha256: Option<String>,
    /// Event IDs, or caller-event-id/effect/N for resolved machine actions.
    pub durations: BTreeMap<String, DurationResolution>,
    /// Explicit effective simulator settings; included in input identity. Source
    /// settings are inherited first. Filament conversion must agree with FS02.
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub limits: d::Limits,
}
#[derive(Clone, Debug, Serialize)]
pub struct MoveOrigin {
    pub event_id: String,
    pub event_sha256: String,
    /// Actual FS02 layer of the calling event. Effects inherit the caller's
    /// binding, never a layer guessed from Z, an event ID, or effect-parser state.
    /// This is authoritative for source-layer attribution. ProcessMove.layer on
    /// a resolved machine effect retains its local parser layer (often zero).
    /// Resolve layer_source_event_id/hash against the validated ExecutionPlan to
    /// distinguish body/startup/ending phase; ending is not a new cooling layer.
    pub layer: usize,
    pub layer_source_event_id: String,
    pub layer_source_event_sha256: String,
    pub span_index: Option<usize>,
    pub source_line: Option<usize>,
    pub object_id: Option<String>,
    pub material_id: Option<String>,
    pub extrusion_role: d::ExtrusionRole,
    pub native_purpose: Option<d::NativePurposeAttribution>,
    pub stratum: Option<d::Stratum>,
    pub profile: d::LocalProfile,
    pub memberships: Vec<d::FeatureMembership>,
    /// For audited emitted input, desired is bound native intent while actuator
    /// fields remain the independent text import. The calling event ID/hash
    /// above identifies the desired-volume authority; neither field is delivery.
    pub volumes: d::Volumes,
}
#[derive(Clone, Debug, Serialize)]
pub struct PreparedMove {
    pub origin: MoveOrigin,
    pub process: ProcessMove,
}
/// Private storage: consumers can inspect but cannot replace a prepared stream
/// without revalidating its source. Every Engine element's line is a 1-based
/// index into `moves`, including macro effects (not a fabricated G-code line).
#[derive(Debug)]
pub struct PreparedEvents {
    pub(crate) moves: Vec<PreparedMove>,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) facts: Value,
    pub(crate) identity: Value,
    pub(crate) issues: Vec<Value>,
    pub(crate) accounting: Value,
    pub(crate) event_count: usize,
    pub(crate) sha256: String,
    pub(crate) timing_only: bool,
}
impl PreparedEvents {
    pub fn moves(&self) -> &[PreparedMove] {
        &self.moves
    }
    pub fn identity(&self) -> &Value {
        &self.identity
    }
    pub fn issues(&self) -> &[Value] {
        &self.issues
    }
    pub fn accounting(&self) -> &Value {
        &self.accounting
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}
#[derive(Clone, Debug)]
pub struct TimingResult {
    pub moves: Vec<TimedMove>,
    /// Exact sum of modeled intervals. It is NOT total print time when gaps exist.
    pub known_time_s: f64,
    pub unresolved: Vec<process::TimingGap>,
    pub issues: Vec<Value>,
    pub complete: bool,
}
pub fn time_prepared(
    input: &PreparedEvents,
    machine: &MotionMachine,
) -> Result<TimingResult, SimFailure> {
    validate_machine(machine)?;
    let mut stepper = process::TimedStepper::new(machine);
    let mut moves = Vec::new();
    for row in &input.moves {
        moves.extend(stepper.push(row.process.clone()));
    }
    moves.extend(stepper.finish());
    if !stepper.clock().is_finite() {
        return Err(fail(
            "timing_overflow",
            "Accumulated modeled duration is not finite.",
        ));
    }
    let issues = input
        .issues
        .iter()
        .filter(|v| timing_issue(v))
        .cloned()
        .collect::<Vec<_>>();
    let complete = stepper.timing_gaps().is_empty() && issues.is_empty();
    Ok(TimingResult {
        moves,
        issues,
        complete,
        known_time_s: stepper.clock(),
        unresolved: stepper.timing_gaps().to_vec(),
    })
}
/// Compact report reference to the one complete aggregate. Full issue bodies
/// live in execution_scope.reasons; consumers must not mistake a reference for
/// a second occurrence. Indexes follow deterministic first-occurrence order.
pub(crate) fn issue_reference(index: usize, issue: &Value) -> Value {
    json!({"code":issue["code"],"count":issue["count"],
        "reason_ref":format!("#/execution_scope/reasons/{index}")})
}
fn json_bytes(value: &impl Serialize) -> Result<u64, SimFailure> {
    struct Count(u64);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| std::io::Error::other("JSON length overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value)
        .map_err(|e| fail("invalid_document", e.to_string()))?;
    Ok(count.0)
}
fn issue_charge(index: usize, row: &Value) -> Result<u64, SimFailure> {
    // max_document_bytes is a serialized-storage budget, not an RSS promise.
    // Three full bodies can coexist: PreparedEvents, run's scope list, and
    // time_prepared's selected issues (or an aggregate update candidate).
    // Final reporting MOVES the scope list and keeps two compact references:
    // timing.issues and optimizer_eligibility.reasons. Charge each entry as its own array to cover separators and brackets.
    let body_bytes = json_bytes(row)?;
    let reference_bytes = json_bytes(&issue_reference(index, row))?;
    body_bytes
        .checked_add(2)
        .and_then(|n| n.checked_mul(3))
        .and_then(|full| {
            reference_bytes
                .checked_add(2)?
                .checked_mul(2)?
                .checked_add(full)
        })
        .ok_or_else(|| fail("budget_exceeded", "Diagnostic storage accounting overflow."))
}
pub(crate) fn timing_issue(v: &Value) -> bool {
    matches!(
        v["code"].as_str(),
        Some(
            "acceleration_unknown"
                | "unmodeled_motion_limit"
                | "unmodeled_feed_factor"
                | "unmodeled_pressure_binding"
                | "unmodeled_state"
        )
    )
}
fn validate_machine(m: &MotionMachine) -> Result<(), SimFailure> {
    if !m.square_corner_velocity_mm_s.is_finite()
        || m.square_corner_velocity_mm_s < 0.
        || !m.default_accel_mm_s2.is_finite()
        || m.default_accel_mm_s2 <= 0.
        || [m.max_accel_mm_s2, m.max_velocity_mm_s]
            .into_iter()
            .flatten()
            .any(|x| !x.is_finite() || x <= 0.)
        || !m.minimum_cruise_ratio.is_finite()
        || !(0. ..1.).contains(&m.minimum_cruise_ratio)
        || m.macro_seconds.values().any(|x| !x.is_finite() || *x < 0.)
    {
        return Err(fail(
            "invalid_motion_model",
            "Motion limits/duration bindings must be finite and physically signed.",
        ));
    }
    Ok(())
}
pub fn simulate_observed(
    plan: &d::ObservedCommandPlan,
    options: &run::SimOptions,
    input: &DirectOptions,
) -> Result<run::SimResult, SimFailure> {
    run::run_prepared(&prepare_observed(plan, input)?, options)
}
pub fn simulate_execution(
    plan: &lowering::ExecutionPlan,
    options: &run::SimOptions,
    input: &DirectOptions,
) -> Result<run::SimResult, SimFailure> {
    run::run_prepared(&prepare_execution(plan, input)?, options)
}
pub fn prepare_observed(
    plan: &d::ObservedCommandPlan,
    input: &DirectOptions,
) -> Result<PreparedEvents, SimFailure> {
    plan.validate(&input.limits)
        .map_err(|e| fail("invalid_observation", e.to_string()))?;
    let (settings, _) = super::input::gcode_settings(&plan.source_text);
    let identity = json!({"kind":"observed_command_plan","plan_sha256":plan.sha256,
        "source_sha256":plan.source_sha256,"implementation_sha256":plan.implementation_sha256,
        "profiles":plan.options.profile_sha256,"options":input,"feature_mapping":plan.features});
    let mut b = Builder::new(
        &plan.sha256,
        settings,
        &plan.options.filament_diameter_mm,
        identity,
        input,
    )?;
    b.qidi_m204 = plan.options.dialect == d::Dialect::Qidi;
    let objects = plan.objects();
    b.support_objects = objects
        .iter()
        .filter(|o| {
            matches!(
                o.role,
                d::ObjectRole::SacrificialPin | d::ObjectRole::GeneratedSupport
            )
        })
        .map(|o| o.id.clone())
        .collect();
    for e in &plan.events {
        b.event(e, &e.id)?;
    }
    b.finish()
}
/// Exact source-bound FS03 capture for the complete observed command file. Equal
/// raw commands share one expansion; command occurrences retain ordered indices.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ObservedMachineEffects {
    pub source_sha256: String,
    pub machine_sha256: String,
    pub snapshot_sha256: String,
    pub actions: BTreeMap<String, lowering::ResolvedMachineAction>,
    #[serde(deserialize_with = "event_command_indices")]
    pub event_commands: BTreeMap<usize, String>,
}
// JSON object keys remain canonical decimal strings, including when an
// internally tagged worker task buffers them as Serde Content. Decode that
// wire representation explicitly without narrowing indices or losing duplicates.
fn event_command_indices<'de, D>(deserializer: D) -> Result<BTreeMap<usize, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Indices;
    impl<'de> serde::de::Visitor<'de> for Indices {
        type Value = BTreeMap<usize, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("captured commands keyed by canonical decimal usize event indices")
        }
        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            use serde::de::Error;
            let mut indices = BTreeMap::new();
            while let Some((key, command)) = map.next_entry::<String, String>()? {
                let index = key
                    .parse::<usize>()
                    .map_err(|_| A::Error::custom("invalid captured event index"))?;
                if key != index.to_string() || indices.insert(index, command).is_some() {
                    return Err(A::Error::custom(
                        "duplicate or noncanonical captured event index",
                    ));
                }
            }
            Ok(indices)
        }
    }
    deserializer.deserialize_map(Indices)
}
/// This binds captured source semantics, not live firmware state or durations.
/// Unknown runtime/persistent/asynchronous effects stay unresolved everywhere.
pub fn resolve_observed_machine_effects(
    plan: &d::ObservedCommandPlan,
    machine: &lowering::MachineProfile,
    limits: &d::Limits,
) -> Result<ObservedMachineEffects, SimFailure> {
    plan.validate(limits)
        .map_err(|e| fail("invalid_observation", e.to_string()))?;
    machine
        .validate(limits)
        .map_err(|e| fail("invalid_machine", e.to_string()))?;
    let mut result = ObservedMachineEffects {
        source_sha256: plan.source_sha256.clone(),
        machine_sha256: machine
            .content_hash()
            .map_err(|e| fail("invalid_machine", e.to_string()))?,
        snapshot_sha256: machine.snapshot_sha256.clone(),
        actions: BTreeMap::new(),
        event_commands: BTreeMap::new(),
    };
    let mut retained = 0u64;
    for (i, e) in plan.events.iter().enumerate() {
        let Some(raw) = e.raw_command.as_ref() else {
            continue;
        };
        let command = raw.split_whitespace().next().unwrap_or("");
        // Ordinary motion MUST retain its full-file modal parse. Only installed
        // machine controls/macros are expanded by FS03, never isolated G1 lines.
        if !matches!(e.kind, d::EventKind::Opaque { .. })
            && !matches!(
                command,
                "M106"
                    | "M107"
                    | "M140"
                    | "M190"
                    | "M109"
                    | "M141"
                    | "M191"
                    | "M204"
                    | "G31"
                    | "AUTOTUNE_SHAPERS"
                    | "SET_VELOCITY_LIMIT"
                    | "SET_FAN_SPEED"
                    | "SET_HEATER_TEMPERATURE"
                    | "SET_PRESSURE_ADVANCE"
            )
        {
            continue;
        }
        if !result.actions.contains_key(raw) {
            let action = lowering::resolve_machine_command(machine, raw, limits)
                .map_err(|e| fail("machine_effect", e.to_string()))?;
            retained = retained
                .checked_add(json_bytes(&action)?)
                .and_then(|n| n.checked_add(raw.len() as u64 + 128))
                .ok_or_else(|| {
                    fail("budget_exceeded", "Observed machine effects size overflow.")
                })?;
            if retained > limits.max_document_bytes {
                return Err(fail(
                    "budget_exceeded",
                    "Observed machine effects exceed document allowance.",
                ));
            }
            result.actions.insert(raw.clone(), action);
        }
        retained = retained
            .checked_add(raw.len() as u64 + 128)
            .ok_or_else(|| fail("budget_exceeded", "Machine occurrence size overflow."))?;
        if retained > limits.max_document_bytes {
            return Err(fail(
                "budget_exceeded",
                "Machine occurrences exceed document allowance.",
            ));
        }
        result.event_commands.insert(i, raw.clone());
    }
    Ok(result)
}
pub fn prepare_machine_observed(
    plan: &d::ObservedCommandPlan,
    machine: &lowering::MachineProfile,
    input: &DirectOptions,
) -> Result<PreparedEvents, SimFailure> {
    prepare_bound_observed(plan, machine, input, false)
}
/// Command timing/accounting only; no bead geometry is invented when a donor
/// has stratum LAYER_HEIGHT but no local extrusion HEIGHT. run_prepared rejects this
/// product, exactly like the existing pre-lowering timing adapter.
pub fn prepare_machine_observed_timing(
    plan: &d::ObservedCommandPlan,
    machine: &lowering::MachineProfile,
    input: &DirectOptions,
) -> Result<PreparedEvents, SimFailure> {
    prepare_bound_observed(plan, machine, input, true)
}
pub fn simulate_machine_observed(
    plan: &d::ObservedCommandPlan,
    machine: &lowering::MachineProfile,
    options: &run::SimOptions,
    input: &DirectOptions,
) -> Result<run::SimResult, SimFailure> {
    run::run_prepared(&prepare_machine_observed(plan, machine, input)?, options)
}
fn prepare_bound_observed(
    plan: &d::ObservedCommandPlan,
    machine: &lowering::MachineProfile,
    input: &DirectOptions,
    timing_only: bool,
) -> Result<PreparedEvents, SimFailure> {
    let effects = resolve_observed_machine_effects(plan, machine, &input.limits)?;
    let (settings, _) = super::input::gcode_settings(&plan.source_text);
    let identity = json!({"kind":"captured_machine_observed","plan_sha256":plan.sha256,"source_sha256":plan.source_sha256,
        "machine_sha256":effects.machine_sha256,"snapshot_sha256":effects.snapshot_sha256,
        "captured_effects_sha256":hash(&effects)?,"profiles":plan.options.profile_sha256,
        "options":input,"feature_mapping":plan.features,"timing_only":timing_only});
    let mut b = Builder::new(
        &plan.sha256,
        settings,
        &plan.options.filament_diameter_mm,
        identity,
        input,
    )?;
    b.out.timing_only = timing_only;
    b.support_objects = plan
        .objects()
        .iter()
        .filter(|o| {
            matches!(
                o.role,
                d::ObjectRole::SacrificialPin | d::ObjectRole::GeneratedSupport
            )
        })
        .map(|o| o.id.clone())
        .collect();
    for (i, e) in plan.events.iter().enumerate() {
        if e.execution_uncertain {
            b.issue("execution_unresolved",Some(&e.id),"Full source parse inherits unresolved causal state; a later modal setter cannot close persistent/asynchronous effects.")?;
        }
        if e.volumes.deposited_command_mm3.is_some_and(|v| v > 0.)
            && (e.profile.extrusion_height.is_none() || e.profile.width.is_none())
        {
            b.issue("missing_local_bead_profile",Some(&e.id),"Local bead dimensions unknown across the affected causal scope; command timing cannot establish geometry.")?;
        }
        if let Some(raw) = effects.event_commands.get(&i) {
            let action = &effects.actions[raw];
            let unresolved = !action.unresolved.is_empty()
                || action.effects.iter().any(|e| {
                    e.execution_uncertain || matches!(e.kind, d::EventKind::Opaque { .. })
                });
            if unresolved {
                for reason in &action.unresolved {
                    b.issue("machine_effect_unresolved", Some(&e.id), reason)?;
                }
                // Conditional macro effects are evidence, NOT an unconditional
                // executable substitute. Keep the complete original macro as
                // one unresolved barrier; do not fabricate homing, E or time.
                let mut barrier = e.clone();
                barrier.kind = d::EventKind::Opaque {
                    command: raw.clone(),
                    reason:
                        "Captured runtime/firmware effects unresolved; full causal scope unknown."
                            .into(),
                    raw_arguments: String::new(),
                };
                b.event_from(&barrier, &e.id, e)?;
            } else {
                for (j, effect) in action.effects.iter().enumerate() {
                    b.event_from(effect, &format!("{}/effect/{j}", e.id), e)?;
                }
            }
        } else {
            b.event(e, &e.id)?;
        }
    }
    b.finish()
}

pub fn prepare_execution(
    plan: &lowering::ExecutionPlan,
    input: &DirectOptions,
) -> Result<PreparedEvents, SimFailure> {
    plan.validate(&input.limits)
        .map_err(|e| fail("invalid_execution", e.to_string()))?;
    let (settings, _) = super::input::gcode_settings(&plan.machine.reference_gcode);
    let identity = json!({"kind":"execution_plan","plan_sha256":plan.sha256,"schedule_sha256":plan.schedule.sha256,
        "implementation_sha256":plan.implementation_sha256,"machine_sha256":plan.machine.content_hash().map_err(|e| fail("invalid_execution",e.to_string()))?,
        "machine_snapshot_sha256":plan.machine.snapshot_sha256,"process":plan.options,"options":input,
        "runtime_assumptions":plan.runtime_assumptions,"machine_actions":plan.machine_actions,
        "execution_origins_sha256":hash(&plan.origins)?});
    let mut b = Builder::new(
        &plan.sha256,
        settings,
        &BTreeMap::from([(0, plan.machine.filament_diameter_mm())]),
        identity,
        input,
    )?;
    if let d::ScheduleSource::Native { intent } = &plan.schedule.source {
        b.support_objects = intent
            .objects
            .iter()
            .filter(|o| {
                matches!(
                    o.role,
                    d::ObjectRole::SacrificialPin | d::ObjectRole::GeneratedSupport
                )
            })
            .map(|o| o.id.clone())
            .collect();
    }
    for reason in &plan.unresolved {
        b.issue("execution_unresolved", None, reason)?;
    }
    let actions = plan
        .machine_actions
        .iter()
        .map(|(i, a)| (*i, a))
        .collect::<BTreeMap<_, _>>();
    for (i, e) in plan.events.iter().enumerate() {
        b.native_purpose = lowering::native_purpose(plan, &plan.origins[i]).cloned();
        if let Some(action) = actions.get(&i) {
            for reason in &action.unresolved {
                b.issue("machine_effect_unresolved", Some(&e.id), reason)?;
            }
            for (j, effect) in action.effects.iter().enumerate() {
                b.event_from(effect, &format!("{}/effect/{j}", e.id), e)?;
            }
        } else {
            b.event(e, &e.id)?;
        }
    }
    b.finish()
}

/// Pre-lowering timing only. The hash is canonical_hash(events). Desired volume
/// is never converted to actuator volume; run_prepared rejects this product.
pub fn prepare_schedule_events(
    events: &[d::Event],
    source_sha256: &str,
    filament_diameter_mm: f64,
    input: &DirectOptions,
) -> Result<PreparedEvents, SimFailure> {
    if hash(&events)? != source_sha256 {
        return Err(fail("stale_hash", "Ordered timing events changed."));
    }
    if events.len() > input.limits.max_events
        || input.limits.max_events == 0
        || input.limits.max_spans == 0
    {
        return Err(fail("budget_exceeded", "Invalid/exhausted event budget."));
    }
    let mut b = Builder::new(
        source_sha256,
        BTreeMap::new(),
        &BTreeMap::from([(0, filament_diameter_mm)]),
        json!({"kind":"schedule_timing_only","events_sha256":source_sha256,"options":input}),
        input,
    )?;
    b.out.timing_only = true;
    let mut ids = BTreeSet::new();
    for e in events {
        if e.id.is_empty()
            || !ids.insert(&e.id)
            || e.spans.iter().any(|s| {
                s.start
                    .0
                    .iter()
                    .chain(s.end.0.iter())
                    .any(|v| !v.is_finite())
            })
        {
            return Err(fail(
                "invalid_event",
                "Timing events require unique IDs and finite geometry.",
            ));
        }
        b.event(e, &e.id)?;
    }
    b.finish()
}

/// Independent final-text route: audit binds actual bytes/sidecar to the exact
/// ExecutionPlan, then FS02 reimports geometry and E. Only audited semantic
/// attribution and desired volume come from the independently audited native
/// event. Commanded/deposited-command volumes and geometry remain FS02 imports;
/// G-code alone cannot establish design intent or simulated delivered matter.
/// Startup/end effects are resolved against the same captured firmware source.
/// Duration assumptions use the same ExecutionPlan hash and source event/effect
/// keys as prepare_execution, after audit proves the emitted command binding.
pub fn prepare_emitted(
    plan: &lowering::ExecutionPlan,
    output: &lowering::LoweredOutput,
    input: &DirectOptions,
) -> Result<PreparedEvents, SimFailure> {
    let audit = lowering::audit(
        plan,
        output.gcode.as_bytes(),
        &output.sidecar,
        &input.limits,
    )
    .map_err(|e| fail("lowering_audit", e.to_string()))?;
    prepare_emitted_after_audit(plan, output, audit, input)
}

pub use lowering::AuditReuseDisposition;

/// Consume a fresh audit of these exact bytes. The capability repeats source
/// validation at use; unsupported source-dependent audit tails take the full
/// cold path. The subsequent FS02 import, effects and physics remain independent.
pub fn prepare_emitted_audited(
    audited: lowering::AuditedOutput<'_>,
    input: &DirectOptions,
) -> Result<(PreparedEvents, AuditReuseDisposition), SimFailure> {
    let (plan, output, audit, disposition) = audited
        .for_emitted(&input.limits)
        .map_err(|e| fail("lowering_audit", e.to_string()))?;
    Ok((
        prepare_emitted_after_audit(plan, output, audit, input)?,
        disposition,
    ))
}

// Private: a caller-provided report or hash cannot authorize this body. Only
// the cold full audit and the consuming, revalidated capability enter here.
fn prepare_emitted_after_audit(
    plan: &lowering::ExecutionPlan,
    output: &lowering::LoweredOutput,
    audit: lowering::AuditReport,
    input: &DirectOptions,
) -> Result<PreparedEvents, SimFailure> {
    let observed = d::import_reader(
        output.gcode.as_bytes(),
        &d::ImportOptions {
            filament_diameter_mm: BTreeMap::from([(0, plan.machine.filament_diameter_mm())]),
            limits: input.limits.clone(),
            ..d::ImportOptions::default()
        },
    )
    .map_err(|e| fail("invalid_observation", e.to_string()))?;
    let (settings, _) = super::input::gcode_settings(&plan.machine.reference_gcode);
    let mut b = Builder::new(
        &plan.sha256,
        settings,
        &observed.options.filament_diameter_mm,
        json!({"kind":"audited_emitted_observation","plan_sha256":observed.sha256,"execution_sha256":plan.sha256,"source_sha256":observed.source_sha256,"audit":audit,"machine_snapshot_sha256":plan.machine.snapshot_sha256,"options":input,
            "execution_origins_sha256":hash(&plan.origins)?}),
        input,
    )?;
    if let d::ScheduleSource::Native { intent } = &plan.schedule.source {
        b.support_objects = intent
            .objects
            .iter()
            .filter(|o| {
                matches!(
                    o.role,
                    d::ObjectRole::SacrificialPin | d::ObjectRole::GeneratedSupport
                )
            })
            .map(|o| o.id.clone())
            .collect();
    }
    for reason in &plan.unresolved {
        b.issue("execution_unresolved", None, reason)?;
    }
    let by_line = observed
        .events
        .iter()
        .filter(|e| e.raw_command.is_some())
        .filter_map(|e| e.source_line.map(|l| (l, e)))
        .collect::<BTreeMap<_, _>>();
    let executable_count = observed
        .events
        .iter()
        .filter(|e| e.raw_command.is_some())
        .count();
    let mapped_lines = output
        .sidecar
        .commands
        .iter()
        .map(|m| m.line)
        .collect::<BTreeSet<_>>();
    if executable_count != by_line.len()
        || mapped_lines.len() != output.sidecar.commands.len()
        || by_line.len() != mapped_lines.len()
        || by_line.keys().any(|line| !mapped_lines.contains(line))
    {
        return Err(fail(
            "executable_bijection",
            "Every imported executable event must map exactly once to the audited execution.",
        ));
    }
    let actions = plan
        .machine_actions
        .iter()
        .map(|(i, action)| (*i, action))
        .collect::<BTreeMap<_, _>>();
    for mapped in &output.sidecar.commands {
        b.native_purpose = mapped.native_purpose.clone();
        let mut e = (*by_line.get(&mapped.line).ok_or_else(|| {
            fail(
                "missing_emitted_event",
                "Audited line missing from FS02 import.",
            )
        })?)
        .clone();
        if let Some(expected) = actions.get(&mapped.event_index) {
            let action = lowering::resolve_machine_command(
                &plan.machine,
                e.raw_command.as_ref().unwrap(),
                &input.limits,
            )
            .map_err(|e| fail("machine_effect", e.to_string()))?;
            // Re-resolve actual emitted bytes; source duration keys are usable
            // only for precisely the same source-bound firmware expansion.
            if &action != *expected {
                return Err(fail(
                    "machine_effect_identity",
                    "Emitted machine effects differ from the audited execution source.",
                ));
            }
            for reason in &action.unresolved {
                b.issue("machine_effect_unresolved", Some(&e.id), reason)?;
            }
            for (i, effect) in action.effects.iter().enumerate() {
                b.event_from_bound_duration(
                    effect,
                    &format!("{}/effect/{i}", e.id),
                    &mapped.event,
                    &format!("{}/effect/{i}", mapped.event.id),
                    &expected.effects[i],
                )?;
            }
        } else {
            let a = &mapped.event;
            e.object_id = a.object_id.clone();
            e.material_id = a.material_id.clone();
            e.extrusion_role = a.extrusion_role.clone();
            e.donor_role = a.donor_role.clone();
            e.stratum = a.stratum.clone();
            e.layer = a.layer;
            // Audit independently checks fresh numeric comments; reset metadata
            // on nondeposition commands to prevent modal HEIGHT from leaking.
            e.profile = a.profile.clone();
            // The audit above binds each command to its exact native event and
            // independently checks its geometry, E and native bead integral.
            // Desired volume is that source intent, not a value inferred from E.
            // Keep imported actuator accounting and geometry untouched, including
            // command rounding and retraction recovery. Do not distribute intent
            // over an unmatched imported subdivision or silently lose a span.
            if a.volumes.desired_mm3.is_some()
                || a.spans.iter().any(|s| s.volumes.desired_mm3.is_some())
            {
                let zero_intent = a.volumes.desired_mm3 == Some(0.)
                    && a.spans.iter().all(|s| s.volumes.desired_mm3 == Some(0.));
                if !zero_intent && e.spans.len() != a.spans.len() {
                    return Err(fail(
                        "desired_span_mismatch",
                        format!(
                            "Audited event {} has {} desired-volume spans; imported line {} has {}.",
                            a.id,
                            a.spans.len(),
                            mapped.line,
                            e.spans.len()
                        ),
                    ));
                }
                e.volumes.desired_mm3 = a.volumes.desired_mm3;
                if zero_intent {
                    // A nondepositing lift may use a different chord subdivision
                    // on import. Nonnegative desired matter is exactly zero in
                    // every subdivision of this audited zero-intent command.
                    for imported in &mut e.spans {
                        imported.volumes.desired_mm3 = Some(0.);
                    }
                } else {
                    for (imported, intended) in e.spans.iter_mut().zip(&a.spans) {
                        imported.volumes.desired_mm3 = intended.volumes.desired_mm3;
                    }
                }
            }
            b.event_from_bound_duration(&e, &e.id, a, &a.id, a)?;
        }
    }
    b.finish()
}
/// Same Engine path as simulate_emitted; only the freshly audited preparation
/// boundary differs. Disposition is metadata, never a simulation input.
pub fn simulate_emitted_audited(
    audited: lowering::AuditedOutput<'_>,
    options: &run::SimOptions,
    input: &DirectOptions,
) -> Result<(run::SimResult, AuditReuseDisposition), SimFailure> {
    let (prepared, disposition) = prepare_emitted_audited(audited, input)?;
    Ok((run::run_prepared(&prepared, options)?, disposition))
}

pub fn simulate_emitted(
    plan: &lowering::ExecutionPlan,
    output: &lowering::LoweredOutput,
    options: &run::SimOptions,
    input: &DirectOptions,
) -> Result<run::SimResult, SimFailure> {
    run::run_prepared(&prepare_emitted(plan, output, input)?, options)
}

/// Run the actual independently audited emitted commands while binding the
/// complete file into the report/evaluation identity before finalization.
/// The file must match the audited output both before and after Engine runs.
pub fn simulate_emitted_file(
    plan: &lowering::ExecutionPlan,
    output: &lowering::LoweredOutput,
    source: &std::path::Path,
    options: &run::SimOptions,
    input: &DirectOptions,
) -> Result<run::SimResult, SimFailure> {
    let prepared = prepare_emitted(plan, output, input)?;
    run::run_prepared_file(&prepared, source, options, input.limits.max_input_bytes)
}

#[derive(Default)]
struct State {
    tool: Option<u32>,
    position: Option<[f64; 3]>,
    fan: [f64; 2],
    nozzle: BTreeMap<u32, f64>,
    bed: Option<f64>,
    chamber: Option<f64>,
    accel: Option<f64>,
    pressure: BTreeMap<u32, f64>,
    feed: Option<f64>,
    retracted: BTreeMap<u32, f64>,
}
struct Builder<'a> {
    input: &'a DirectOptions,
    out: PreparedEvents,
    state: State,
    area: f64,
    first_model_conditions: bool,
    qidi_m204: bool,
    retained_bytes: u64,
    event_hash: String,
    layer_source: (usize, String, String),
    used_durations: BTreeSet<String>,
    // References only; no copied duration map. Reset for each interpreted event.
    duration_binding: Option<(&'a str, &'a DurationResolution)>,
    materials: BTreeSet<String>,
    support_objects: BTreeSet<String>,
    native_purpose: Option<d::NativePurposeAttribution>,
    desired: f64,
    commanded: f64,
    deposited: f64,
    desired_unknown: usize,
    commanded_unknown: usize,
    deposited_unknown: usize,
}
impl<'a> Builder<'a> {
    fn new(
        plan: &str,
        mut settings: BTreeMap<String, String>,
        diameters: &BTreeMap<u32, f64>,
        identity: Value,
        input: &'a DirectOptions,
    ) -> Result<Self, SimFailure> {
        if input.limits.max_events == 0
            || input.limits.max_events > 5_000_000
            || input.limits.max_spans == 0
            || input.limits.max_spans > 10_000_000
            || input.limits.max_document_bytes == 0
            || input.limits.max_document_bytes > 2 * 1024 * 1024 * 1024
        {
            return Err(fail(
                "invalid_budget",
                "Direct stream budgets exceed admitted FS02 bounds.",
            ));
        }
        if !input.durations.is_empty() && input.duration_plan_sha256.as_deref() != Some(plan) {
            return Err(fail(
                "duration_identity",
                "Duration inputs require this exact plan hash.",
            ));
        }
        let diameter = diameters.values().next().copied().ok_or_else(|| {
            fail(
                "missing_filament_identity",
                "FS02 requires explicit filament conversion for direct simulation.",
            )
        })?;
        if !diameter.is_finite() || diameter <= 0. || diameters.values().any(|d| *d != diameter) {
            return Err(fail(
                "unsupported_material_state",
                "One Engine run requires one declared filament diameter; multi-diameter conversion is not implemented.",
            ));
        }
        settings.extend(input.settings.clone());
        if let Some(other) = settings
            .get("filament_diameter")
            .and_then(|v| input::first_number(v))
        {
            if (other - diameter).abs() > 1e-12 {
                return Err(fail(
                    "filament_mismatch",
                    "Simulator filament diameter differs from the command volume conversion.",
                ));
            }
        }
        settings.insert("filament_diameter".into(), diameter.to_string());
        Ok(Self {
            input,
            out: PreparedEvents {
                moves: Vec::new(),
                settings,
                facts: json!({}),
                identity,
                issues: Vec::new(),
                accounting: Value::Null,
                event_count: 0,
                sha256: String::new(),
                timing_only: false,
            },
            state: State::default(),
            area: std::f64::consts::PI * diameter * diameter / 4.,
            first_model_conditions: false,
            qidi_m204: false,
            retained_bytes: 0,
            event_hash: String::new(),
            layer_source: (0, String::new(), String::new()),
            used_durations: BTreeSet::new(),
            duration_binding: None,
            materials: BTreeSet::new(),
            support_objects: BTreeSet::new(),
            native_purpose: None,
            desired: 0.,
            commanded: 0.,
            deposited: 0.,
            desired_unknown: 0,
            commanded_unknown: 0,
            deposited_unknown: 0,
        })
    }
    fn issue(&mut self, code: &str, event: Option<&str>, reason: &str) -> Result<(), SimFailure> {
        // Distinct unresolved effects must survive; only identical semantic
        // reasons aggregate across spans/events. First-occurrence order stays stable.
        let found = self
            .out
            .issues
            .iter()
            .position(|row| row["code"] == code && row["reason"] == reason);
        let index = found.unwrap_or(self.out.issues.len());
        let old_charge = found
            .map(|i| issue_charge(i, &self.out.issues[i]))
            .transpose()?
            .unwrap_or(0);
        let row = if let Some(i) = found {
            let mut row = self.out.issues[i].clone();
            let count = row["count"]
                .as_u64()
                .unwrap()
                .checked_add(1)
                .ok_or_else(|| fail("budget_exceeded", "Diagnostic count overflow."))?;
            row["count"] = json!(count);
            row["last_event_id"] = json!(event);
            row["last_reason"] = json!(reason);
            row
        } else {
            json!({"code":code,"count":1,"first_event_id":event,"last_event_id":event,"reason":reason,"last_reason":reason})
        };
        let new_charge = issue_charge(index, &row)?;
        let charged = self
            .retained_bytes
            .checked_sub(old_charge)
            .and_then(|n| n.checked_add(new_charge))
            .ok_or_else(|| fail("budget_exceeded", "Diagnostic storage accounting overflow."))?;
        if charged > self.input.limits.max_document_bytes {
            return Err(fail(
                "budget_exceeded",
                "Aggregate diagnostic storage and report references exceed document budget.",
            ));
        }
        self.retained_bytes = charged;
        if let Some(i) = found {
            self.out.issues[i] = row;
        } else {
            self.out.issues.push(row);
        }
        Ok(())
    }
    fn base(&self, e: &d::Event, kind: Kind) -> ProcessMove {
        let tool = e.tool.or(self.state.tool);
        let support = e
            .object_id
            .as_ref()
            .is_some_and(|o| self.support_objects.contains(o));
        let role = if support {
            "Support".into()
        } else {
            match e.extrusion_role {
                d::ExtrusionRole::Support => "Support".into(),
                d::ExtrusionRole::SupportInterface => "Support interface".into(),
                d::ExtrusionRole::Bridge => "Bridge".into(),
                d::ExtrusionRole::Model => self
                    .native_purpose
                    .as_ref()
                    .and_then(|p| p.purpose.engine_role())
                    .or_else(|| e.donor_role.as_deref().map(process::role_name))
                    .unwrap_or("Inner wall")
                    .into(),
                d::ExtrusionRole::Auxiliary => "Custom".into(),
                d::ExtrusionRole::Unknown => "Unknown".into(),
            }
        };
        ProcessMove {
            kind,
            line: self.out.moves.len() + 1,
            start: self.state.position,
            end: None,
            tool,
            role,
            layer: e.layer,
            width_mm: e.profile.width.as_ref().map(|p| p.value_mm),
            height_mm: e.profile.extrusion_height.as_ref().map(|p| p.value_mm),
            comment_z: e.stratum.as_ref().map(|s| s.top_z_mm),
            extrusion_mm: 0.,
            e_cmd_mm: 0.,
            feed_mm_s: e.feed_mm_s.or(self.state.feed),
            accel_mm_s2: self.state.accel,
            fan: self.state.fan,
            nozzle_c: tool.and_then(|t| self.state.nozzle.get(&t).copied()),
            bed_c: self.state.bed,
            chamber_c: self.state.chamber,
            pressure_advance: tool.and_then(|t| self.state.pressure.get(&t).copied()),
            pressure_advance_smooth_time: None,
            extrusion_factor: 1.,
            object_name: e
                .object_id
                .clone()
                .or_else(|| e.donor_object.clone())
                .unwrap_or_else(|| "unlabelled".into()),
            layer_z: e.stratum.as_ref().map(|s| s.top_z_mm),
            retracted: tool
                .is_some_and(|t| self.state.retracted.get(&t).copied().unwrap_or(0.) > 0.),
            z_hop_mm: 0.,
            lift: false,
            wipe: false,
            length_mm: 0.,
            seconds: 0.,
            macro_name: None,
        }
    }
    fn push(
        &mut self,
        e: &d::Event,
        id: &str,
        span: Option<usize>,
        mut item: ProcessMove,
    ) -> Result<(), SimFailure> {
        if self.out.moves.len() >= self.input.limits.max_spans
            || self.out.moves.len() >= self.input.limits.max_events
        {
            return Err(fail(
                "budget_exceeded",
                "Direct simulator move budget exceeded.",
            ));
        }
        item.line = self.out.moves.len() + 1;
        let (volumes, memberships) = span
            .map(|i| (e.spans[i].volumes.clone(), e.spans[i].memberships.clone()))
            .unwrap_or_else(|| (e.volumes.clone(), Vec::new()));
        if [
            item.extrusion_mm,
            item.e_cmd_mm,
            item.seconds,
            item.length_mm,
        ]
        .iter()
        .any(|v| !v.is_finite())
            || item.seconds < 0.
            || item.accel_mm_s2.is_some_and(|v| !v.is_finite() || v <= 0.)
            || (matches!(item.kind, Kind::Travel | Kind::Extrude | Kind::Extruder)
                && item.feed_mm_s.is_none_or(|v| !v.is_finite() || v <= 0.))
        {
            return Err(fail(
                "invalid_process_move",
                format!("{id}: missing/nonfinite/invalid physical move state."),
            ));
        }
        let row = PreparedMove {
            origin: MoveOrigin {
                event_id: id.into(),
                event_sha256: self.event_hash.clone(),
                layer: self.layer_source.0,
                layer_source_event_id: self.layer_source.1.clone(),
                layer_source_event_sha256: self.layer_source.2.clone(),
                span_index: span,
                source_line: e.source_line,
                object_id: e.object_id.clone(),
                material_id: e.material_id.clone(),
                extrusion_role: e.extrusion_role.clone(),
                native_purpose: self.native_purpose.clone(),
                stratum: e.stratum.clone(),
                profile: e.profile.clone(),
                memberships,
                volumes,
            },
            process: item,
        };
        // Count serialized owned input before it enters the retained stream;
        // FS02 also bounds each source document, event and membership count.
        let bytes = json_bytes(&row)?;
        self.retained_bytes = self
            .retained_bytes
            .checked_add(bytes)
            .ok_or_else(|| fail("budget_exceeded", "Prepared storage overflow."))?;
        if self.retained_bytes > self.input.limits.max_document_bytes {
            return Err(fail(
                "budget_exceeded",
                "Prepared stream exceeds document byte budget.",
            ));
        }
        self.out.moves.push(row);
        Ok(())
    }
    fn barrier(
        &mut self,
        e: &d::Event,
        id: &str,
        reason: &str,
        known: Option<f64>,
    ) -> Result<(), SimFailure> {
        let duration = if let Some((source_id, resolution)) = self.duration_binding {
            if !resolution.seconds.is_finite()
                || resolution.seconds < 0.
                || resolution.source.trim().is_empty()
                || known.is_some()
            {
                return Err(fail(
                    "duration_identity",
                    format!("Invalid/redundant duration resolution at {source_id}."),
                ));
            }
            self.used_durations.insert(source_id.into());
            Some(resolution.seconds)
        } else {
            known
        };
        if duration.is_some_and(|v| !v.is_finite() || v < 0.) {
            return Err(fail(
                "invalid_duration",
                format!("Invalid duration at {id}."),
            ));
        }
        let mut item = self.base(
            e,
            if duration.is_some() {
                Kind::Dwell
            } else {
                Kind::Macro
            },
        );
        item.seconds = duration.unwrap_or(0.);
        // An unresolved interval has no numeric duration. TimedStepper records a
        // gap and flushes the queue; no macro-wide default resolves this exact wait.
        if duration.is_none() {
            item.macro_name = Some(format!("event:{id}:{reason}"));
        }
        self.push(e, id, None, item)
    }
    fn event(&mut self, e: &d::Event, id: &str) -> Result<(), SimFailure> {
        self.event_from(e, id, e)
    }
    fn event_from(&mut self, e: &d::Event, id: &str, source: &d::Event) -> Result<(), SimFailure> {
        self.event_from_bound_duration(e, id, source, id, e)
    }
    fn event_from_bound_duration(
        &mut self,
        e: &d::Event,
        id: &str,
        source: &d::Event,
        duration_id: &str,
        duration_source: &d::Event,
    ) -> Result<(), SimFailure> {
        self.duration_binding = self
            .input
            .durations
            .get_key_value(duration_id)
            .map(|(id, r)| (id.as_str(), r));
        if let Some((source_id, resolution)) = self.duration_binding {
            if resolution.event_sha256 != hash(duration_source)? {
                return Err(fail(
                    "duration_identity",
                    format!("Stale duration resolution at {source_id}."),
                ));
            }
        }
        // All callers provide a validated event or independently audited source
        // event. The retained row storage (including these strings) is charged
        // by push; this transient binding does not retain the complete event.
        self.layer_source = (source.layer, source.id.clone(), hash(source)?);
        self.out.event_count += 1;
        self.event_hash = hash(e)?;
        if self.out.event_count > self.input.limits.max_events {
            return Err(fail("budget_exceeded", "Expanded event budget exceeded."));
        }
        if let Some(t) = e.tool {
            self.state.tool = Some(t);
        }
        if let Some(f) = e.feed_mm_s {
            self.state.feed = Some(f);
        }
        if let Some(m) = &e.material_id {
            self.materials.insert(m.clone());
        }
        if e.execution_uncertain {
            self.issue(
                "execution_uncertain",
                Some(id),
                "FS02 marks affected execution state uncertain.",
            )?;
        }
        match &e.kind {
            d::EventKind::Motion => {
                for (value, sum, unknown) in [
                    (
                        e.volumes.desired_mm3,
                        &mut self.desired,
                        &mut self.desired_unknown,
                    ),
                    (
                        e.volumes.commanded_mm3,
                        &mut self.commanded,
                        &mut self.commanded_unknown,
                    ),
                    (
                        e.volumes.deposited_command_mm3,
                        &mut self.deposited,
                        &mut self.deposited_unknown,
                    ),
                ] {
                    if let Some(v) = value {
                        *sum += v;
                    } else {
                        *unknown += 1;
                    }
                }
                if e.spans.is_empty() {
                    self.issue(
                        "geometry_unresolved",
                        Some(id),
                        "Motion has no known spans; it cannot enter physical geometry.",
                    )?;
                    self.state.position = None;
                    return self.barrier(e, id, "unknown motion", None);
                }
                for (i, s) in e.spans.iter().enumerate() {
                    let dep = s
                        .volumes
                        .deposited_command_mm3
                        .or(self.out.timing_only.then_some(0.))
                        .ok_or_else(|| {
                            fail(
                                "unknown_volume",
                                format!("{id}/{i} deposited-command volume unknown."),
                            )
                        })?;
                    let cmd = s
                        .volumes
                        .commanded_mm3
                        .or(self.out.timing_only.then_some(0.))
                        .ok_or_else(|| {
                            fail(
                                "unknown_volume",
                                format!("{id}/{i} actuator volume unknown."),
                            )
                        })?;
                    let mut item = self.base(
                        e,
                        if dep > 0. {
                            Kind::Extrude
                        } else {
                            Kind::Travel
                        },
                    );
                    item.start = Some(s.start.0);
                    item.end = Some(s.end.0);
                    item.length_mm = (0..3)
                        .map(|k| (s.end.0[k] - s.start.0[k]).powi(2))
                        .sum::<f64>()
                        .sqrt();
                    if item.length_mm <= 0. || !item.length_mm.is_finite() {
                        return Err(fail(
                            "invalid_geometry",
                            format!("Zero/nonfinite motion {id}/{i}."),
                        ));
                    }
                    item.extrusion_mm = dep / self.area;
                    item.e_cmd_mm = cmd / self.area;
                    item.wipe = cmd < 0.;
                    if !self.out.timing_only
                        && dep > 0.
                        && matches!(e.extrusion_role, d::ExtrusionRole::Auxiliary)
                    {
                        self.issue("auxiliary_shape_unmodeled",Some(id),"Engine retains actuator/pressure history but its Custom role does not deposit an auxiliary solid.")?;
                    }
                    if dep > 0.
                        && crate::toolpaths::is_model_role(&item.role)
                        && !self.first_model_conditions
                    {
                        self.out.facts = json!({"bed_c":item.bed_c,"hotend_c":item.nozzle_c,"chamber_c":item.chamber_c,"source":"targets in effect at first model deposition"});
                        self.first_model_conditions = true;
                    }
                    if matches!(e.extrusion_role, d::ExtrusionRole::Model)
                        && e.donor_role.is_none()
                        && self.native_purpose.is_none()
                        && dep > 0.
                    {
                        self.issue("model_role_defaulted",Some(id),"Native Model has no generator-bound wall/fill role. Inner-wall Engine fallback cannot qualify outer-wall or fill-specific effects.")?;
                    }
                    if item.accel_mm_s2.is_none() {
                        self.issue("acceleration_unknown",Some(id),"No event established acceleration; timing uses an explicit model fallback conditionally.")?;
                    }
                    if !self.out.timing_only && dep > 0. && item.role != "Custom" {
                        if item.tool.is_none()
                            || item.height_mm.is_none_or(|v| !v.is_finite() || v <= 0.)
                            || item.width_mm.is_none_or(|v| !v.is_finite() || v <= 0.)
                        {
                            return Err(fail(
                                "missing_local_profile",
                                format!(
                                    "{id}/{i}: deposition requires explicit tool, bead width and extrusion height; adjacent Z is not a substitute."
                                ),
                            ));
                        }
                        if matches!(e.extrusion_role, d::ExtrusionRole::Unknown) {
                            return Err(fail(
                                "unknown_role",
                                format!("{id}: unknown deposition role."),
                            ));
                        }
                    }
                    if item.feed_mm_s.is_none_or(|f| !f.is_finite() || f <= 0.) {
                        return Err(fail(
                            "unknown_feed",
                            format!("{id}: no positive commanded feed."),
                        ));
                    }
                    if let Some(t) = item.tool {
                        let r = self.state.retracted.entry(t).or_default();
                        *r = (*r - cmd / self.area).max(0.);
                    }
                    self.push(e, id, Some(i), item)?;
                    self.state.position = Some(s.end.0);
                }
            }
            d::EventKind::Extruder {
                filament_delta_mm, ..
            } => {
                let mut item = self.base(e, Kind::Extruder);
                let Some(delta) = e
                    .volumes
                    .commanded_mm3
                    .map(|v| v / self.area)
                    .or(*filament_delta_mm)
                else {
                    self.commanded_unknown += 1;
                    self.deposited_unknown += 1;
                    self.issue("unknown_actuator",Some(id),"Resolved primitive has no known E delta; no pressure pulse or zero volume is invented.")?;
                    return self.barrier(e, id, "unknown extruder action", None);
                };
                item.e_cmd_mm = delta;
                if let Some(v) = e.volumes.commanded_mm3 {
                    self.commanded += v;
                } else {
                    self.commanded_unknown += 1;
                }
                if let Some(v) = e.volumes.deposited_command_mm3 {
                    self.deposited += v;
                } else {
                    self.deposited_unknown += 1;
                }
                if let Some(t) = item.tool {
                    let r = self.state.retracted.entry(t).or_default();
                    *r = (*r - item.e_cmd_mm).max(0.);
                }
                self.push(e, id, None, item)?;
            }
            d::EventKind::ToolChange { to, .. } => {
                self.state.tool = Some(*to);
                let duration = match &e.timing {
                    d::Timing::Barrier { duration_s, .. } => *duration_s,
                    _ => None,
                };
                self.barrier(e, id, "tool transition", duration)?;
            }
            d::EventKind::Temperature {
                heater,
                tool,
                target_c,
                wait,
                ..
            } => {
                match heater.as_str() {
                    "nozzle" => {
                        if let Some(t) = tool.or(self.state.tool) {
                            self.state.nozzle.insert(t, *target_c);
                        } else {
                            self.issue(
                                "unknown_tool",
                                Some(id),
                                "Nozzle target has no bound tool.",
                            )?;
                        }
                    }
                    "bed" => self.state.bed = Some(*target_c),
                    "chamber" => self.state.chamber = Some(*target_c),
                    _ => self.issue("unknown_heater", Some(id), heater)?,
                }
                if *wait {
                    self.barrier(e, id, &format!("heater {heater}"), None)?;
                }
            }
            d::EventKind::Fan { channel, fraction } => match channel {
                0 => self.state.fan[0] = *fraction,
                2 => self.state.fan[1] = *fraction,
                _ => self.issue(
                    "unmodeled_fan",
                    Some(id),
                    &format!("Fan channel {channel} has no Engine mapping."),
                )?,
            },
            d::EventKind::Wait { condition } => {
                if condition == "planner_queue_empty" {
                    let item = self.base(e, Kind::Barrier);
                    self.push(e, id, None, item)?;
                } else {
                    let seconds = match &e.timing {
                        d::Timing::Dwell { seconds } => Some(*seconds),
                        d::Timing::Barrier { duration_s, .. } => *duration_s,
                        _ => None,
                    };
                    self.barrier(e, id, condition, seconds)?;
                }
            }
            d::EventKind::Opaque {
                command, reason, ..
            } => {
                self.issue("opaque_effect", Some(id), &format!("{command}: {reason}"))?;
                self.state.position = None;
                self.barrier(e, id, command, None)?;
            }
            d::EventKind::State {
                command,
                parameters: p,
                raw_arguments,
            } => {
                if command == "SET_PRESSURE_ADVANCE"
                    && (p.contains_key("SMOOTH_TIME") || raw_arguments.contains("EXTRUDER="))
                {
                    self.issue(
                        "unmodeled_pressure_binding",
                        Some(id),
                        "Named extruder/smooth time requires an explicit Engine mapping.",
                    )?;
                }
                match command.as_str() {
                    "SET_VELOCITY_LIMIT" => {
                        if let Some(a) = p.get("ACCEL") {
                            self.state.accel = Some(*a);
                        }
                        for name in p.keys().filter(|k| k.as_str() != "ACCEL") {
                            self.issue("unmodeled_motion_limit",Some(id),&format!("SET_VELOCITY_LIMIT {name} has no sourced per-move mapping; ACCEL_TO_DECEL is not minimum_cruise_ratio."))?;
                        }
                    }
                    "M220" => {
                        if p.get("S") != Some(&100.) {
                            self.issue("unmodeled_feed_factor",Some(id),"Non-100 M220 is not qualified by the FS02 feed ledger; no silent feed-factor assumption.")?;
                        }
                    }
                    "G0" | "G1" if p.keys().all(|k| k == "F") => {
                        if let Some(f) = p.get("F") {
                            self.state.feed = Some(f / 60.);
                        }
                    }
                    "M204" => {
                        // Captured Q2 template: S initializes s; a complete P/T
                        // pair overrides it with min(P,T). P alone never sets s.
                        // Other dialects' P/T rules are not silently borrowed.
                        self.state.accel = if self.qidi_m204 {
                            p.get("P")
                                .zip(p.get("T"))
                                .map(|(p, t)| p.min(*t))
                                .or_else(|| p.get("S").copied())
                        } else if p.keys().all(|k| k == "S") {
                            p.get("S").copied()
                        } else {
                            None
                        };
                        if self.state.accel.is_none() {
                            self.issue("unmodeled_motion_limit",Some(id),"M204 lacks a supported complete acceleration assignment; captured Q2 requires S or both P and T.")?;
                        }
                        if self.qidi_m204 {
                            self.issue("unmodeled_motion_limit",Some(id),"Captured Q2 M204 also writes ACCEL_TO_DECEL; that effect has no sourced TimedStepper mapping.")?;
                        }
                    }
                    "M900" | "SET_PRESSURE_ADVANCE" => {
                        if let (Some(t), Some(v)) =
                            (self.state.tool, p.get("K").or_else(|| p.get("ADVANCE")))
                        {
                            self.state.pressure.insert(t, *v);
                        }
                    }
                    "G28" => {
                        self.state.position = None;
                        self.issue(
                            "homing_duration",
                            Some(id),
                            "Homing endpoint/duration are not observed.",
                        )?;
                        self.barrier(e, id, "homing", None)?;
                    }
                    "G90"
                    | "G91"
                    | "G92"
                    | "G21"
                    | "G17"
                    | "M82"
                    | "M83"
                    | "M221"
                    | "M73"
                    | "M624"
                    | "M625"
                    | "EXCLUDE_OBJECT_DEFINE"
                    | "EXCLUDE_OBJECT_START"
                    | "EXCLUDE_OBJECT_END"
                    | "SET_PRINT_STATS_INFO" => {}
                    _ => {
                        self.issue("unmodeled_state", Some(id), command)?;
                        if let d::Timing::Barrier { duration_s, .. } = &e.timing {
                            self.barrier(e, id, command, *duration_s)?;
                        }
                    }
                }
            }
            d::EventKind::Annotation { .. } => {}
        }
        Ok(())
    }
    fn finish(mut self) -> Result<PreparedEvents, SimFailure> {
        if self.used_durations.len() != self.input.durations.len() {
            return Err(fail(
                "unused_duration",
                "A duration key did not match an unresolved event in the bound plan.",
            ));
        }
        if self.materials.len() > 1 {
            return Err(fail(
                "unsupported_material_state",
                "One Engine run cannot simulate multiple material constitutive models.",
            ));
        }
        self.out.accounting = json!({"desired_known_mm3":self.desired,"desired_unknown_events":self.desired_unknown,
            "commanded_signed_known_mm3":self.commanded,"commanded_unknown_events":self.commanded_unknown,
            "deposited_command_known_mm3":self.deposited,"deposited_command_unknown_events":self.deposited_unknown,
            "simulated_delivered_mm3":null,"scope":"Desired volume is source intent, including native intent bound through an audited sidecar; commanded volume is actuator accounting, not delivered matter."});
        self.out.sha256 = hash(&(
            &self.out.moves,
            &self.out.settings,
            &self.out.facts,
            &self.out.identity,
            &self.out.issues,
            &self.out.accounting,
            self.out.timing_only,
        ))?;
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_diagnostics_charge_report_copies_and_refuse_growth_without_losing_history() {
        // Explicit scalar software input, only for exercising the adapter's real
        // storage boundary. Physical routes must supply their own bound identity.
        let diameters = BTreeMap::from([(0, 1.75)]);
        let generous = DirectOptions::default();
        let mut probe =
            Builder::new("plan", BTreeMap::new(), &diameters, json!({}), &generous).unwrap();
        probe
            .issue("model_role_defaulted", Some("first"), "missing native role")
            .unwrap();
        let row = &probe.out.issues[0];
        let full_bytes = serde_json::to_vec(row).unwrap().len() as u64;
        let reference_bytes = serde_json::to_vec(&issue_reference(0, row)).unwrap().len() as u64;
        assert!(probe.retained_bytes >= 3 * full_bytes + 2 * reference_bytes);

        let mut small = DirectOptions::default();
        small.limits.max_document_bytes = full_bytes;
        let mut too_small =
            Builder::new("plan", BTreeMap::new(), &diameters, json!({}), &small).unwrap();
        let error = too_small
            .issue("model_role_defaulted", Some("first"), "missing native role")
            .unwrap_err();
        assert_eq!(error.code, "budget_exceeded");
        assert!(too_small.out.issues.is_empty());
        assert_eq!(too_small.retained_bytes, 0);

        let mut exact = DirectOptions::default();
        exact.limits.max_document_bytes = probe.retained_bytes;
        let mut builder =
            Builder::new("plan", BTreeMap::new(), &diameters, json!({}), &exact).unwrap();
        builder
            .issue("model_role_defaulted", Some("first"), "missing native role")
            .unwrap();
        let original = builder.out.issues.clone();
        assert_eq!(
            builder
                .issue(
                    "model_role_defaulted",
                    Some("last-event-with-a-longer-identity"),
                    "missing native role"
                )
                .unwrap_err()
                .code,
            "budget_exceeded"
        );
        assert_eq!(builder.out.issues, original);
        assert_eq!(builder.retained_bytes, exact.limits.max_document_bytes);
        // A distinct reason is another charged aggregate, never replacement of
        // the existing same-code diagnostic to evade the storage limit.
        assert_eq!(
            builder
                .issue(
                    "model_role_defaulted",
                    Some("first"),
                    "distinct unresolved reason"
                )
                .unwrap_err()
                .code,
            "budget_exceeded"
        );
        assert_eq!(builder.out.issues, original);
        assert_eq!(builder.retained_bytes, exact.limits.max_document_bytes);

        for event in ["second", "third"] {
            probe
                .issue("model_role_defaulted", Some(event), "missing native role")
                .unwrap();
        }
        assert_eq!(probe.out.issues.len(), 1);
        assert_eq!(probe.out.issues[0]["count"], 3);
        assert_eq!(probe.out.issues[0]["first_event_id"], "first");
        assert_eq!(probe.out.issues[0]["last_event_id"], "third");
    }
}
