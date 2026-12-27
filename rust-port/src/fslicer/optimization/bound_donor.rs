//! Full-file donor proposals bound to the actual FS03 captured Q2 source/effects.
//! A draft may be evaluated while whole causal scope remains unknown; no such
//! draft is admitted to strict search, physical ranking, selection or dispatch.
use super::{
    donor::{self, EditPolicy, EditedPlan, ProcessEdit},
    search::*,
    *,
};
use crate::{
    deposition::{self, ImportOptions, ObservedCommandPlan},
    lowering::MachineProfile,
    sim_engine::{
        direct::{self, DirectOptions, ObservedMachineEffects},
        process::MotionMachine,
        run::SimOptions,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Serialize)]
pub struct CapturedDonor {
    sha256: String,
    original: ObservedCommandPlan,
    machine: MachineProfile,
    effects: ObservedMachineEffects,
}

/// Explicit transport for the existing FS09 timing machine, with no name-based
/// macro duration escape hatch. Every field is included in the frozen context.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MotionInput {
    square_corner_velocity_mm_s: f64,
    default_accel_mm_s2: f64,
    max_accel_mm_s2: Option<f64>,
    max_velocity_mm_s: Option<f64>,
    minimum_cruise_ratio: f64,
}
impl MotionInput {
    pub fn new(m: &MotionMachine) -> Result<Self, OptimizationFailure> {
        if !m.macro_seconds.is_empty()
            || !m.square_corner_velocity_mm_s.is_finite()
            || m.square_corner_velocity_mm_s < 0.
            || !m.default_accel_mm_s2.is_finite()
            || m.default_accel_mm_s2 <= 0.
            || m.max_accel_mm_s2.is_some_and(|v| !v.is_finite() || v <= 0.)
            || m.max_velocity_mm_s
                .is_some_and(|v| !v.is_finite() || v <= 0.)
            || !m.minimum_cruise_ratio.is_finite()
            || !(0. ..1.).contains(&m.minimum_cruise_ratio)
        {
            return Err(fail(
                "unbound_motion",
                "Finite explicit timing parameters and no macro defaults required.",
            ));
        }
        Ok(Self {
            square_corner_velocity_mm_s: m.square_corner_velocity_mm_s,
            default_accel_mm_s2: m.default_accel_mm_s2,
            max_accel_mm_s2: m.max_accel_mm_s2,
            max_velocity_mm_s: m.max_velocity_mm_s,
            minimum_cruise_ratio: m.minimum_cruise_ratio,
        })
    }
    pub(crate) fn machine(&self) -> MotionMachine {
        MotionMachine {
            square_corner_velocity_mm_s: self.square_corner_velocity_mm_s,
            default_accel_mm_s2: self.default_accel_mm_s2,
            max_accel_mm_s2: self.max_accel_mm_s2,
            max_velocity_mm_s: self.max_velocity_mm_s,
            minimum_cruise_ratio: self.minimum_cruise_ratio,
            macro_seconds: Default::default(),
        }
    }
}
/// Freeze before search, alongside the full original target bytes and model.
/// Recomputed before/after actual evaluation to detect mutable file dependencies.
pub fn simulation_binding(
    options: &SimOptions,
    motion: &MotionMachine,
    limits: &deposition::Limits,
) -> Result<String, OptimizationFailure> {
    let motion = MotionInput::new(motion)?;
    let options = super::worker::WorkerOptions::new(options)?;
    let thresholds = options.thresholds_path();
    let thresholds_sha256 = crate::evidence::digest(&thresholds)
        .map_err(|e| fail("model_input_unavailable", e.to_string()))?;
    digest_serialized(&(
        crate::sim_engine::run::implementation_signature(),
        options,
        motion,
        limits,
        thresholds_sha256,
    ))
    .map(|(_, sha)| sha)
}
#[derive(Debug, Serialize, Deserialize)]
pub struct CapturedProposal {
    edits: Vec<ProcessEdit>,
    donor_sha256: String,
    policy_sha256: String,
    edited: EditedPlan,
    effects: ObservedMachineEffects,
}
impl CapturedProposal {
    pub fn edited(&self) -> &EditedPlan {
        &self.edited
    }
    pub fn effects(&self) -> &ObservedMachineEffects {
        &self.effects
    }
}
impl CapturedDonor {
    pub fn new(
        machine: MachineProfile,
        mut options: ImportOptions,
    ) -> Result<Self, OptimizationFailure> {
        if options.dialect != deposition::Dialect::Qidi {
            return Err(fail(
                "donor_dialect_mismatch",
                "The captured Q2 donor requires the QIDI import dialect.",
            ));
        }
        machine
            .validate(&options.limits)
            .map_err(|e| fail(&e.code, e.message))?;
        let diameter = machine.filament_diameter_mm();
        if options
            .filament_diameter_mm
            .values()
            .any(|v| *v != diameter)
        {
            return Err(fail(
                "filament_binding",
                "Observed filament conversion differs from the captured machine.",
            ));
        }
        options.filament_diameter_mm.insert(0, diameter);
        options.profile_sha256.insert(
            "captured_machine".into(),
            machine
                .content_hash()
                .map_err(|e| fail(&e.code, e.message))?,
        );
        let original = deposition::import_reader(machine.reference_gcode.as_bytes(), &options)?;
        if original.source_sha256 != machine.reference_sha256 {
            return Err(fail(
                "donor_source_changed",
                "Complete reference bytes do not match captured source identity.",
            ));
        }
        let effects =
            direct::resolve_observed_machine_effects(&original, &machine, &options.limits)
                .map_err(|e| fail(e.code, e.message))?;
        let sha256 = super::search::digest_serialized(&(&original.sha256, &machine, &effects))?.1;
        Ok(Self {
            sha256,
            original,
            machine,
            effects,
        })
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    pub fn original(&self) -> &ObservedCommandPlan {
        &self.original
    }
    pub fn machine(&self) -> &MachineProfile {
        &self.machine
    }
    pub fn effects(&self) -> &ObservedMachineEffects {
        &self.effects
    }
    /// Rewrites understood existing controls only. The complete captured source,
    /// including startup/end and persistent/asynchronous unknowns, is retained.
    pub fn propose(
        &self,
        edits: &[ProcessEdit],
        policy: &EditPolicy,
    ) -> Result<CapturedProposal, OptimizationFailure> {
        let mut edited = donor::propose_unqualified(&self.original, edits, policy)?;
        let effects = direct::resolve_observed_machine_effects(
            &edited.plan,
            &self.machine,
            &edited.plan.options.limits,
        )
        .map_err(|e| fail(e.code, e.message))?;
        // No change outside explicitly edited source lines, and no extra travel.
        // Dwell already requires strict original causal admission and FS07 proof.
        if !edits
            .iter()
            .any(|e| matches!(e, ProcessEdit::DwellAfter { .. }))
        {
            let before: Vec<_> = self.original.source_text.split_inclusive('\n').collect();
            let after: Vec<_> = edited.plan.source_text.split_inclusive('\n').collect();
            if before.len() != after.len()
                || before
                    .iter()
                    .zip(&after)
                    .enumerate()
                    .any(|(i, (a, b))| a != b && !edits.iter().any(|e| e.line() == i + 1))
            {
                return Err(fail(
                    "source_outside_edit_changed",
                    "Full source changed outside declared process edits.",
                ));
            }
        }
        // This field describes a syntactic/modal restoration only. If an opaque
        // effect occurs within that range, no restoration end is established.
        for delta in &mut edited.deltas {
            if self.original.events.iter().any(|e| {
                e.source_line.is_some_and(|n| {
                    n > delta.source_line && delta.restored_at_line.is_none_or(|end| n <= end)
                }) && (e.execution_uncertain
                    || matches!(e.kind, deposition::EventKind::Opaque { .. }))
            }) {
                delta.restored_at_line = None;
            }
        }
        Ok(CapturedProposal {
            edits: edits.to_vec(),
            donor_sha256: self.sha256.clone(),
            policy_sha256: hash(policy)?,
            edited,
            effects,
        })
    }
    /// Full final-byte reimport and repeated process/causal gates. Direct timing
    /// uses actual captured effects. Strict physical simulation is attempted and
    /// its failure remains evidence; no macro duration or bead shape is guessed.
    pub fn evaluate(
        &self,
        proposal: &CapturedProposal,
        policy: &EditPolicy,
        inputs: &FrozenInputs,
        options: &SimOptions,
        motion: &MotionMachine,
        deadline: Instant,
    ) -> Result<Evaluation, OptimizationFailure> {
        inputs.validate()?;
        if proposal.donor_sha256 != self.sha256
            || proposal.policy_sha256 != hash(policy)?
            || inputs.target_bytes() != self.original.source_text.as_bytes()
            || inputs
                .scope
                .get("captured_donor_sha256")
                .and_then(Value::as_str)
                != Some(self.sha256())
        {
            return Err(fail(
                "donor_binding_changed",
                "Full original source, captured effects, frozen context and process policy must match.",
            ));
        }
        if !motion.macro_seconds.is_empty()
            || options.calibration.is_some()
            || options.printer_state.is_some()
            || options.region.is_some()
        {
            return Err(fail(
                "unbound_model_input",
                "No macro timing defaults, mutable initial state or cropped simulation admitted.",
            ));
        }
        if Instant::now() >= deadline {
            return Err(fail("timeout", "Deadline before full donor reimport."));
        }
        let p = deposition::import_reader(
            proposal.edited.plan.source_text.as_bytes(),
            &proposal.edited.plan.options,
        )?
        .with_features(proposal.edited.plan.features.clone())?;
        if p != proposal.edited.plan
            || donor::nominal_identity(&p)? != donor::nominal_identity(&self.original)?
        {
            return Err(fail(
                "donor_nominal_changed",
                "Full final-byte reimport changed nominal geometry/order/volume.",
            ));
        }
        // Deserialized worker proposals are extensibility input, not authority:
        // regenerate the exact requested edits from the bound complete original.
        let regenerated = self.propose(&proposal.edits, policy)?;
        if digest_serialized(&regenerated)?.1 != digest_serialized(proposal)?.1 {
            return Err(fail(
                "proposal_changed",
                "Full proposal/deltas/effects differ from exact regeneration.",
            ));
        }
        drop(regenerated);
        let runtime = simulation_binding(options, motion, &p.options.limits)?;
        if inputs
            .scope
            .get("captured_runtime_sha256")
            .and_then(Value::as_str)
            != Some(runtime.as_str())
        {
            return Err(fail(
                "model_input_changed",
                "Frozen feature, threshold, timing and simulation context changed.",
            ));
        }
        let effects =
            direct::resolve_observed_machine_effects(&p, &self.machine, &p.options.limits)
                .map_err(|e| fail(e.code, e.message))?;
        if super::search::digest_serialized(&effects)?.1
            != super::search::digest_serialized(&proposal.effects)?.1
        {
            return Err(fail(
                "captured_effects_changed",
                "Final-byte FS03 expansion differs from proposal provenance.",
            ));
        }
        let gate = |name: &str, result: Result<(), OptimizationFailure>| match result {
            Ok(()) => Gate {
                name: name.into(),
                state: GateState::Pass,
                detail: "Repeated against complete final bytes.".into(),
            },
            Err(e) => Gate {
                name: name.into(),
                state: if e.code.starts_with("unknown_") {
                    GateState::Unknown
                } else {
                    GateState::Fail
                },
                detail: e.to_string(),
            },
        };
        let mut hard=vec![gate("full_final_donor_process",donor::process_gate(&p,policy)),
            gate("full_final_numeric_command_bounds",donor::process_bounds(&p,policy)),
            Gate{name:"finished_target_geometry".into(),state:GateState::Unknown,detail:"Process-only full donor invariant; actual target/bead geometry is not independently established.".into()}];
        let mut unknown = Vec::new();
        for (raw, action) in &effects.actions {
            for reason in &action.unresolved {
                unknown.push(format!("{raw}: {reason}"));
            }
        }
        if p.events.iter().any(|e| e.execution_uncertain) {
            unknown.push("Unknown inherited/persistent/asynchronous machine effects restrict the ENTIRE affected causal scope, including outside the edit window.".into());
        }
        if p.events.iter().any(|e| {
            e.volumes.deposited_command_mm3.is_some_and(|v| v > 0.)
                && (e.profile.extrusion_height.is_none() || e.profile.width.is_none())
        }) {
            unknown.push("Missing local bead dimensions restrict the ENTIRE affected causal scope; LAYER_HEIGHT is not local extrusion HEIGHT.".into());
        }
        let direct = DirectOptions {
            limits: p.options.limits.clone(),
            ..DirectOptions::default()
        };
        let prepared = direct::prepare_machine_observed_timing(&p, &self.machine, &direct)
            .map_err(|e| fail(e.code, e.message))?;
        let timing =
            direct::time_prepared(&prepared, motion).map_err(|e| fail(e.code, e.message))?;
        let material = prepared.accounting()["deposited_command_known_mm3"].as_f64();
        let material_known =
            prepared.accounting()["deposited_command_unknown_events"].as_u64() == Some(0);
        let mut opts = options.clone();
        opts.model = None;
        opts.model_value = Some(inputs.model.clone());
        opts.context = inputs.scope.clone();
        let physical = match direct::simulate_machine_observed(&p, &self.machine, &opts, &direct) {
            Ok(result) => json!({"state":"complete","report":result.report}),
            Err(error) => {
                hard.push(Gate {
                    name: "strict_physical_simulation".into(),
                    state: GateState::Unknown,
                    detail: format!("{}: {}", error.code, error.message),
                });
                json!({"state":"failed","code":error.code,"message":error.message})
            }
        };
        let soft=vec![Metric{name:"command_time_s".into(),unit:"s".into(),basis:"FS09 full source timing through captured FS03 effects".into(),
            interval:timing.complete.then_some(Interval::point(timing.known_time_s)),evidence:MetricEvidence::CommandModel,
            eligible:timing.complete && unknown.is_empty(),reason:"Incomplete timing is not a total duration or a guaranteed physical lower bound.".into()},
            Metric{name:"commanded_material_mm3".into(),unit:"mm3".into(),basis:"FS09 full source deposited-command accounting".into(),
            interval:material.filter(|v|v.is_finite()).map(Interval::point),evidence:MetricEvidence::CommandModel,
            eligible:material_known && unknown.is_empty(),reason:"Opaque macro deposition/material effects remain unknown outside the imported command ledger.".into()}];
        if simulation_binding(options, motion, &p.options.limits)? != runtime {
            return Err(fail(
                "model_input_changed",
                "Simulation dependencies changed during full donor evaluation.",
            ));
        }
        Ok(Evaluation {
            inputs_sha256: inputs.sha256().into(),
            gcode_sha256: p.source_sha256.clone(),
            hard,
            soft,
            unknown,
            evidence: json!({"scope":"full source-bound donor draft; not causally admitted", "captured_donor_sha256":self.sha256,
                "source_sha256":p.source_sha256,"original_source_sha256":self.original.source_sha256,"machine_sha256":effects.machine_sha256,
                "effects_sha256":super::search::digest_serialized(&effects)?.1,"prepared":prepared.identity(),"accounting":prepared.accounting(),
                "issues":prepared.issues(),"timing":{"complete":timing.complete,"known_time_s":timing.known_time_s,"unresolved":timing.unresolved,"issues":timing.issues},
                "strict_physical_simulation":physical}),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CampaignResources {
    /// Caller ceiling for all search-owned products, decode and child address space.
    /// This donor route has no FS01 target; it must not borrow a native budget.
    pub memory_bytes: usize,
    pub worker_memory_bytes: usize,
    pub worker: super::worker::Runtime,
}
#[derive(Serialize)]
pub struct CapturedRecord {
    pub ordinal: usize,
    pub edits: Vec<ProcessEdit>,
    pub proposal: Option<CapturedProposal>,
    pub rejection: Option<OptimizationFailure>,
}
#[derive(Serialize)]
pub struct CapturedCampaign {
    pub schema: String,
    pub search_sha256: String,
    pub donor: CapturedDonor,
    pub inputs: FrozenInputs,
    pub records: Vec<CapturedRecord>,
    pub trials: Vec<Trial>,
    pub proposed_denominator: usize,
    pub generation_denominator: usize,
    pub evaluation_denominator: usize,
    pub retention: RetentionAccounting,
    pub memory: super::native_search::MemoryAccounting,
    pub stop_reason: String,
    pub feasible_tradeoffs: Vec<usize>,
    pub baseline_ordinal: usize,
    pub selection_eligible: bool,
    pub dispatch_authorized: bool,
    pub resource_scope: String,
}
fn can_start(budget: &SearchBudget, end: Instant, cancel: &AtomicBool, slots: u64) -> bool {
    !cancel.load(Ordering::Relaxed)
        && end.saturating_duration_since(Instant::now())
            >= Duration::from_millis(budget.per_evaluation_ms.saturating_mul(slots))
}
fn reserved_future(
    report: &CapturedCampaign,
    max_trials: usize,
) -> Result<usize, OptimizationFailure> {
    add(
        mul(max_trials - report.trials.len(), SUMMARY_RESERVE)?,
        add(mul(report.records.len(), 2048)?, 8192)?,
    )
}
fn run_task(
    report: &CapturedCampaign,
    resources: &CampaignResources,
    budget: &SearchBudget,
    task: &super::worker::Task<'_>,
    end: Instant,
    cancel: &AtomicBool,
    max_trials: usize,
) -> Result<(super::worker::Reply, usize, usize), OptimizationFailure> {
    let retained = super::worker::checked_size(report, end, cancel)?;
    let task_bytes = super::worker::checked_size(task, end, cancel)?;
    // Reserve x16 for each retained typed product and borrowed request value.
    // Decode gets x32 because serde Value and the typed destination coexist.
    let overhead = add(
        64 * 1024,
        add(mul(report.records.len(), 256)?, mul(task_bytes, 16)?)?,
    )?;
    let used = add(mul(retained, 16)?, overhead)?;
    let remaining = resources.memory_bytes.checked_sub(used).ok_or_else(|| {
        fail(
            "memory_budget",
            "Retained donor data exhausted the total memory ceiling.",
        )
    })?;
    let child = resources.worker_memory_bytes.min(remaining / 2);
    if child < 64 * 1024 * 1024 {
        return Err(fail(
            "memory_budget",
            "No address-space bounded donor worker fits.",
        ));
    }
    let free = budget
        .max_retained_bytes
        .saturating_sub(add(retained, reserved_future(report, max_trials)?)?);
    let wire = ((remaining - child) / 32).min(free / 2);
    // Same original x32 memory/two-file retention allowance, now explicitly
    // partitioned for fixed worker observation metadata on failures too.
    super::worker::admit_wire(wire, task_bytes)?;
    let peak = add(used, add(child, mul(wire, 32)?)?)?;
    let reply = super::worker::run(&resources.worker, task, child, wire, end, cancel, None)?;
    Ok((reply, peak, mul(wire, 2)?))
}
/// Full-source donor exploration using the actual bounded companion. Proposals
/// retain exact source/effects; every reimport/process/timing/physics call is in
/// the child. No synchronous engine fallback or relaxed causal admission exists.
pub fn campaign(
    donor: CapturedDonor,
    inputs: FrozenInputs,
    alternatives: &[Vec<ProcessEdit>],
    policy: &EditPolicy,
    options: &SimOptions,
    motion: &MotionMachine,
    budget: &SearchBudget,
    resources: &CampaignResources,
    cancel: &AtomicBool,
) -> Result<CapturedCampaign, OptimizationFailure> {
    use super::worker::{Reply, Task};
    let count = add(alternatives.len(), 1)?;
    validate_budget(budget, count)?;
    let end = Instant::now()
        .checked_add(Duration::from_millis(budget.max_elapsed_ms))
        .ok_or_else(|| fail("invalid_budget", "Captured donor deadline overflow."))?;
    let max_trials = maximum_trials(budget, count)?;
    let minimum = add(
        add(
            super::worker::checked_size(&donor, end, cancel)?,
            super::worker::checked_size(&inputs, end, cancel)?,
        )?,
        add(
            super::worker::checked_size(
                &(
                    alternatives,
                    policy,
                    resources,
                    &options.features,
                    &options.loads,
                ),
                end,
                cancel,
            )?,
            add(
                mul(count, 2048)?,
                add(mul(max_trials, SUMMARY_RESERVE)?, 8192)?,
            )?,
        )?,
    )?;
    if resources.worker_memory_bytes < 64 * 1024 * 1024
        || resources.worker_memory_bytes > resources.memory_bytes
        || minimum > budget.max_retained_bytes
        || add(mul(minimum, 16)?, resources.worker_memory_bytes)? > resources.memory_bytes
    {
        return Err(fail(
            "memory_budget",
            "Full source, context, all denominator summaries and one worker cannot fit the caller ceilings.",
        ));
    }
    // Inputs transferred by the caller are charged before validation or cloning.
    inputs.validate()?;
    policy.validate()?;
    let runtime = simulation_binding(options, motion, &donor.original.options.limits)?;
    if inputs.target_bytes() != donor.original.source_text.as_bytes()
        || inputs
            .scope
            .get("captured_donor_sha256")
            .and_then(Value::as_str)
            != Some(donor.sha256())
        || inputs
            .scope
            .get("captured_runtime_sha256")
            .and_then(Value::as_str)
            != Some(runtime.as_str())
    {
        return Err(fail(
            "donor_binding_changed",
            "Campaign requires frozen complete source, machine/effects, feature/model/timing context.",
        ));
    }
    let search_sha256 = digest_serialized(&(
        &donor.sha256,
        inputs.sha256(),
        alternatives,
        policy,
        budget,
        resources,
        &runtime,
    ))?
    .1;
    super::worker::checkpoint(end, cancel)?;
    let mut report = CapturedCampaign {
        schema: "3dp/captured-donor-campaign/1".into(), search_sha256, donor, inputs,
        records: Vec::with_capacity(count), trials: Vec::with_capacity(max_trials),
        proposed_denominator: count, generation_denominator: 0, evaluation_denominator: 0,
        retention: RetentionAccounting { result_serialized_bytes: 0, reserved_staging_bytes: 0, maximum_bytes: budget.max_retained_bytes },
        memory: super::native_search::MemoryAccounting { maximum_bytes: resources.memory_bytes, retained_charge_bytes: 0, peak_reserved_bytes: 0 },
        stop_reason: "declared_alternatives_complete".into(), feasible_tradeoffs: vec![], baseline_ordinal: 0,
        selection_eligible: false, dispatch_authorized: false,
        resource_scope: "All full-source proposal, reimport, captured-effect resolution, timing and strict FS09 simulation calls execute in the companion with RLIMIT_AS/CPU/FSIZE and 10ms cancellation/deadline polling plus OS scheduling/kill latency. Retained typed products charged x16; reply decode x32; full caller memory ceiling includes child address space. Donor process-only invariant, no native FS01 target qualification.".into(),
    };
    for i in 0..count {
        report.records.push(CapturedRecord {
            ordinal: i,
            edits: if i == 0 {
                vec![]
            } else {
                alternatives[i - 1].clone()
            },
            proposal: None,
            rejection: None,
        });
    }
    let mut screens = 0;
    let mut confirmations = 0;
    for i in 0..count {
        // Reserve baseline/final evaluation in addition to proposal generation.
        if !can_start(budget, end, cancel, if i == 0 { 2 } else { 3 }) {
            let code = if cancel.load(Ordering::Relaxed) {
                "cancelled"
            } else {
                "time_budget"
            };
            report.records[i].rejection = Some(fail(
                code,
                "No full proposal and reserved confirmation slots remain.",
            ));
            report.stop_reason = code.into();
            continue;
        }
        let d = deadline(Instant::now(), budget.per_evaluation_ms, end)?;
        let task = Task::CapturedPropose {
            machine: &report.donor.machine,
            import: &report.donor.original.options,
            donor_sha256: report.donor.sha256(),
            edits: &report.records[i].edits,
            policy,
        };
        report.generation_denominator += 1;
        let reply = match run_task(&report, resources, budget, &task, d, cancel, max_trials) {
            Ok((reply, peak, staging)) => {
                report.memory.peak_reserved_bytes = report.memory.peak_reserved_bytes.max(peak);
                report.retention.reserved_staging_bytes =
                    report.retention.reserved_staging_bytes.max(staging);
                reply
            }
            Err(error) => Reply::Failed {
                error,
                stages: vec![],
            },
        };
        let reply = super::native_search::check_reply(reply, d, cancel)?;
        let proposal = match reply {
            Reply::Complete { mut payload, .. } if payload["kind"] == "captured_proposed" => {
                serde_json::from_value::<CapturedProposal>(payload["proposal"].take())
                    .map_err(|e| fail("invalid_worker_output", e.to_string()))
            }
            Reply::Complete { .. } => Err(fail(
                "invalid_worker_output",
                "Expected a full source-bound donor proposal.",
            )),
            Reply::Failed { error, .. } => Err(error),
            Reply::Timeout => Err(fail("timeout", "Bounded full donor proposal timed out.")),
            Reply::Cancelled => Err(fail("cancelled", "Bounded full donor proposal cancelled.")),
        };
        let proposal = match (proposal, super::worker::checkpoint(d, cancel)) {
            (Err(error), Err(stop)) => Err(super::native_search::stopped_failure(error, &stop)),
            (Ok(_), Err(stop)) => Err(stop),
            (result, Ok(())) => result,
        };
        match proposal {
            Ok(p)
                if p.donor_sha256 == report.donor.sha256 && p.edits == report.records[i].edits =>
            {
                let future = reserved_future(&report, max_trials)?;
                if add(add(size(&report)?, size(&p)?)?, future)? > budget.max_retained_bytes {
                    report.records[i].rejection = Some(fail(
                        "retention_budget",
                        "Complete donor proposal cannot fit while preserving every denominator.",
                    ));
                } else {
                    report.records[i].proposal = Some(p);
                }
            }
            Ok(_) => {
                report.records[i].rejection = Some(fail(
                    "proposal_identity",
                    "Worker proposal belongs to another donor or edit set.",
                ))
            }
            Err(e) => report.records[i].rejection = Some(bounded_failure(e)?),
        }
        if report.records[i].proposal.is_some() && (i == 0 || screens < budget.screen_evaluations) {
            let tier = if i == 0 { Tier::Confirm } else { Tier::Screen };
            evaluate_trial(
                &mut report,
                i,
                tier,
                policy,
                options,
                motion,
                budget,
                resources,
                end,
                max_trials,
                cancel,
            )?;
            if i == 0 {
                confirmations += 1;
            } else {
                screens += 1;
            }
        }
    }
    for i in 1..count {
        if confirmations >= budget.confirmation_evaluations {
            report.stop_reason = "confirmation_budget".into();
            break;
        }
        if report.records[i].proposal.is_none() {
            continue;
        }
        if !can_start(budget, end, cancel, 1) {
            report.stop_reason = if cancel.load(Ordering::Relaxed) {
                "cancelled"
            } else {
                "time_budget"
            }
            .into();
            break;
        }
        evaluate_trial(
            &mut report,
            i,
            Tier::Confirm,
            policy,
            options,
            motion,
            budget,
            resources,
            end,
            max_trials,
            cancel,
        )?;
        confirmations += 1;
    }
    // No tradeoff can be admitted while whole causal/finished-target scope is unknown.
    // Files are gone after each worker call, so final staging is zero; peak retained separately.
    report.retention.reserved_staging_bytes = 0;
    for _ in 0..12 {
        let bytes = size(&report)?;
        let heap = add(mul(bytes, 16)?, add(64 * 1024, mul(count, 256)?)?)?;
        if report.retention.result_serialized_bytes == bytes
            && report.memory.retained_charge_bytes == heap
        {
            if bytes > budget.max_retained_bytes || heap > resources.memory_bytes {
                return Err(fail(
                    "memory_budget",
                    "Final complete donor report exceeds caller ceiling.",
                ));
            }
            return Ok(report);
        }
        report.retention.result_serialized_bytes = bytes;
        report.memory.retained_charge_bytes = heap;
        report.memory.peak_reserved_bytes = report.memory.peak_reserved_bytes.max(heap);
    }
    Err(fail(
        "retention_budget",
        "Captured report accounting failed to converge.",
    ))
}
fn evaluate_trial(
    report: &mut CapturedCampaign,
    i: usize,
    tier: Tier,
    policy: &EditPolicy,
    options: &SimOptions,
    motion: &MotionMachine,
    budget: &SearchBudget,
    resources: &CampaignResources,
    end: Instant,
    max_trials: usize,
    cancel: &AtomicBool,
) -> Result<(), OptimizationFailure> {
    use super::worker::{Reply, Task, WorkerOptions};
    let d = deadline(Instant::now(), budget.per_evaluation_ms, end)?;
    let task = Task::CapturedEvaluate {
        machine: &report.donor.machine,
        import: &report.donor.original.options,
        proposal: report.records[i].proposal.as_ref().unwrap(),
        policy,
        inputs: &report.inputs,
        options: WorkerOptions::new(options)?,
        motion: MotionInput::new(motion)?,
        evaluation_ms: budget.per_evaluation_ms,
    };
    let reply = match run_task(report, resources, budget, &task, d, cancel, max_trials) {
        Ok((reply, peak, staging)) => {
            report.memory.peak_reserved_bytes = report.memory.peak_reserved_bytes.max(peak);
            report.retention.reserved_staging_bytes =
                report.retention.reserved_staging_bytes.max(staging);
            reply
        }
        Err(error) => Reply::Failed {
            error,
            stages: vec![],
        },
    };
    let reply = super::native_search::check_reply(reply, d, cancel)?;
    let outcome = match reply {
        Reply::Complete { mut payload, .. } if payload["kind"] == "evaluated" => {
            match serde_json::from_value::<Evaluation>(payload["evaluation"].take()) {
                Ok(result)
                    if result.inputs_sha256 == report.inputs.sha256()
                        && result.gcode_sha256
                            == report.records[i]
                                .proposal
                                .as_ref()
                                .unwrap()
                                .edited
                                .plan
                                .source_sha256 =>
                {
                    EvaluationOutcome::Complete { result }
                }
                Ok(_) => EvaluationOutcome::Failed {
                    error: fail(
                        "evaluation_identity",
                        "Bounded result has different full source or immutable context.",
                    ),
                },
                Err(e) => EvaluationOutcome::Failed {
                    error: fail("invalid_worker_output", e.to_string()),
                },
            }
        }
        Reply::Complete { .. } => EvaluationOutcome::Failed {
            error: fail(
                "invalid_worker_output",
                "Expected real complete donor evaluation.",
            ),
        },
        Reply::Failed { error, .. } => EvaluationOutcome::Failed { error },
        Reply::Timeout => EvaluationOutcome::Timeout { retained: None },
        Reply::Cancelled => EvaluationOutcome::Cancelled,
    };
    let outcome = super::native_search::check_outcome(outcome, d, cancel)?;
    // This trial consumes its own preflight summary slot; only later trials
    // remain reserved. Leave room for the surrounding Trial metadata too.
    let future = reserved_future(report, max_trials)?.saturating_sub(SUMMARY_RESERVE);
    let free = budget
        .max_retained_bytes
        .saturating_sub(add(size(report)?, future)?);
    report.trials.push(Trial {
        ordinal: report.trials.len(),
        candidate: i,
        tier,
        outcome: fit_outcome(outcome, free.saturating_sub(128))?,
    });
    report.evaluation_denominator = report.trials.len();
    Ok(())
}
