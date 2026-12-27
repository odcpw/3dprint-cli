//! Native campaign with OS-enforced generation/evaluation bounds and x16 retained
//! typed-data charges. Worker failure/timeout/cancellation never loses a trial.
pub use super::worker::StageIdentity;
use super::{
    native::{self, NativeBinding, NativeProcessChoice},
    search::*,
    worker::{self, Reply, Runtime, Task, WorkerOptions},
    *,
};
use crate::{
    deposition::ScheduleSource,
    sim_engine::{direct::DirectOptions, run::SimOptions},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeSearchRequest {
    pub choices: Vec<NativeProcessChoice>,
    pub bounds: donor::EditPolicy,
    pub budget: SearchBudget,
    /// Whole search-owned retained heap + decode + child address-space reserve.
    /// Must be no greater than the immutable FS01 memory declaration.
    pub memory_bytes: usize,
    /// Maximum address space of ONE worker, carved from remaining total memory.
    pub generation_memory_bytes: usize,
    pub worker: Runtime,
}
#[derive(Serialize)]
pub struct NativeRecord {
    pub ordinal: usize,
    pub choice: Option<NativeProcessChoice>,
    /// Complete PreparedNative plus exact identity/deltas, as emitted by the
    /// bounded worker. No stage is thrown away when serializing this product.
    pub product: Option<Value>,
    pub stages: Vec<StageIdentity>,
    pub rejection: Option<OptimizationFailure>,
    pub duplicate_of: Option<usize>,
    pub confirmed_feasible: bool,
}
#[derive(Serialize)]
pub struct MemoryAccounting {
    pub maximum_bytes: usize,
    pub retained_charge_bytes: usize,
    pub peak_reserved_bytes: usize,
}
/// A body-deposition command choice only. This never changes native hard gates,
/// eligibility or the feasibility Pareto set.
#[derive(Serialize)]
pub struct CommandComparison {
    pub schema: &'static str,
    pub scope: &'static str,
    pub baseline: usize,
    pub faster_variant: Option<usize>,
    pub rows: Vec<CommandComparisonRow>,
    pub selection_eligible: bool,
    pub physical_superiority_claimed: bool,
}
#[derive(Serialize)]
pub struct CommandComparisonRow {
    pub candidate: usize,
    pub disposition: &'static str,
    pub reason: &'static str,
    pub nominal_body_feed_time_s: Option<f64>,
    pub commanded_body_material_mm3: Option<f64>,
    pub peak_commanded_body_flow_mm3_s: Option<f64>,
}
/// Minimize all three comparable command quantities; no scalar quality score.
pub const OBJECTIVES: [&str; 3] = [
    "command_time_s",
    "commanded_material_mm3",
    super::flow::METRIC,
];
#[derive(Serialize)]
pub struct NativeSearchReport {
    pub schema: String,
    pub search_sha256: String,
    pub objectives: Vec<String>,
    pub baseline: NativeBinding,
    pub candidates: Vec<NativeRecord>,
    pub trials: Vec<Trial>,
    pub proposed_denominator: usize,
    pub generation_denominator: usize,
    pub evaluation_denominator: usize,
    pub tradeoffs: Vec<usize>,
    pub command_comparison: Option<CommandComparison>,
    pub stop_reason: String,
    pub retention: RetentionAccounting,
    pub memory: MemoryAccounting,
    pub source_scope: String,
    pub time_budget_scope: String,
    pub selection_eligible: bool,
    pub dispatch_authorized: bool,
    pub physical_superiority_claimed: bool,
    /// Fixed-size observational data only; excluded from search/content identity.
    pub meta: timing::CampaignMeta,
}
fn prediction(r: &NativeSearchReport, id: usize, tier: Tier) -> Option<&Evaluation> {
    r.trials.iter().rev().find_map(|t| match &t.outcome {
        EvaluationOutcome::Complete { result } if t.candidate == id && t.tier == tier => {
            Some(result)
        }
        _ => None,
    })
}
#[derive(Clone, Copy)]
struct CommandObservation<'a> {
    geometry: &'a str,
    machine: &'a str,
    model: &'a str,
    mode: &'a Value,
    execution_scope: &'a Value,
    source_sha16: &'a str,
    optimizer_eligible: bool,
    full_audit_complete: bool,
    unresolved_execution_count: u64,
    time: f64,
    material: f64,
    peak_flow: f64,
}
fn source_sha16(sha: &str) -> Result<&str, &'static str> {
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("execution_scope_event_id_invalid");
    }
    Ok(&sha[..16])
}
fn canonical_index(text: &str, allow_zero: bool) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
        && text
            .parse::<usize>()
            .is_ok_and(|number| allow_zero || number > 0)
}
/// FS02 emits `sha16:line[/effect/index]` from the exact imported G-code.
/// Only the verified source prefix is variable between process variants.
fn source_event_suffix<'a>(
    value: Option<&'a Value>,
    source_sha16: &str,
) -> Result<Option<Option<&'a str>>, &'static str> {
    let Some(value) = value else { return Ok(None) };
    if value.is_null() {
        return Ok(Some(None));
    }
    let id = value.as_str().ok_or("execution_scope_event_id_invalid")?;
    let (prefix, suffix) = id
        .split_once(':')
        .ok_or("execution_scope_event_id_invalid")?;
    if prefix != source_sha16 {
        return Err("execution_scope_event_id_invalid");
    }
    let (line, effect) = suffix
        .split_once('/')
        .map_or((suffix, None), |(line, effect)| (line, Some(effect)));
    if !canonical_index(line, false)
        || effect.is_some_and(|effect| {
            effect
                .strip_prefix("effect/")
                .is_none_or(|index| !canonical_index(index, true))
        })
    {
        return Err("execution_scope_event_id_invalid");
    }
    Ok(Some(Some(suffix)))
}
/// Keep every issue field and row order exact; compare only the authenticated
/// source-hash component of located IDs through their preserved suffixes.
fn same_execution_scope(
    left: &Value,
    left_sha16: &str,
    right: &Value,
    right_sha16: &str,
) -> Result<bool, &'static str> {
    let left = left.as_object().ok_or("physics_scope_missing")?;
    let right = right.as_object().ok_or("physics_scope_missing")?;
    if left.len() != right.len()
        || left
            .iter()
            .any(|(key, value)| key != "reasons" && right.get(key) != Some(value))
    {
        return Ok(false);
    }
    let left_rows = left
        .get("reasons")
        .and_then(Value::as_array)
        .ok_or("physics_scope_missing")?;
    let right_rows = right
        .get("reasons")
        .and_then(Value::as_array)
        .ok_or("physics_scope_missing")?;
    if left_rows.len() != right_rows.len() {
        return Ok(false);
    }
    for (left, right) in left_rows.iter().zip(right_rows) {
        let left = left.as_object().ok_or("physics_scope_missing")?;
        let right = right.as_object().ok_or("physics_scope_missing")?;
        if left.len() != right.len() {
            return Ok(false);
        }
        for (key, value) in left {
            if key == "first_event_id" || key == "last_event_id" {
                if source_event_suffix(Some(value), left_sha16)?
                    != source_event_suffix(right.get(key), right_sha16)?
                {
                    return Ok(false);
                }
            } else if right.get(key) != Some(value) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
fn command_observation(
    report: &NativeSearchReport,
    id: usize,
    max_flow: f64,
) -> Result<CommandObservation<'_>, &'static str> {
    let result = prediction(report, id, Tier::Confirm).ok_or("confirmation_missing")?;
    if result.inputs_sha256 != report.baseline.inputs.sha256()
        || result.gcode_sha256
            != if id == 0 {
                report.baseline.audit.gcode_sha256.as_str()
            } else {
                report.candidates[id]
                    .product
                    .as_ref()
                    .and_then(|p| p["product"]["audit"]["gcode_sha256"].as_str())
                    .ok_or("product_identity_missing")?
            }
    {
        return Err("evaluation_identity_changed");
    }
    if result.hard.iter().any(|gate| gate.state == GateState::Fail) {
        return Err("hard_gate_failed");
    }
    for name in ["native_command_flow_agreement", "native_command_flow_bound"] {
        if !result
            .hard
            .iter()
            .any(|gate| gate.name == name && gate.state == GateState::Pass)
        {
            return Err("command_gate_not_passed");
        }
    }
    let evidence = &result.evidence;
    let flow = &evidence["command_accounting"];
    let execution_sha = if id == 0 {
        report.baseline.execution.sha256.as_str()
    } else {
        report.candidates[id]
            .product
            .as_ref()
            .and_then(|p| p["product"]["execution"]["sha256"].as_str())
            .ok_or("product_identity_missing")?
    };
    if flow["schema"] != "3dp/native-command-flow/1"
        || flow["scope"] != super::flow::BASIS
        || flow["target_sha256"] != report.baseline.inputs.target_sha256()
        || flow["gcode_sha256"] != result.gcode_sha256
        || flow["execution_sha256"] != execution_sha
        || flow["rows"].as_array().is_none_or(Vec::is_empty)
    {
        return Err("command_accounting_unbound");
    }
    let geometry = evidence["command_geometry_sha256"]
        .as_str()
        .filter(|v| v.len() == 64)
        .ok_or("geometry_scope_missing")?;
    let machine = flow["machine_sha256"]
        .as_str()
        .filter(|v| v.len() == 64)
        .ok_or("machine_scope_missing")?;
    let direct = &evidence["direct_simulation"];
    let emitted = &evidence["simulation"];
    let model = emitted["model_input_sha256"]
        .as_str()
        .filter(|v| v.len() == 64)
        .ok_or("physics_scope_missing")?;
    let mode = &emitted["numerical_mode"];
    if !mode.is_object()
        || direct["model_input_sha256"] != emitted["model_input_sha256"]
        || direct["numerical_mode"] != *mode
    {
        return Err("physics_scope_mismatch");
    }
    let execution_scope = &emitted["execution_scope"];
    let source_sha16 = source_sha16(&result.gcode_sha256)?;
    if !execution_scope.is_object()
        || execution_scope["complete"].as_bool().is_none()
        || !execution_scope["reasons"].is_array()
    {
        return Err("physics_scope_missing");
    }
    for reason in execution_scope["reasons"].as_array().unwrap() {
        let row = reason.as_object().ok_or("physics_scope_missing")?;
        for field in ["first_event_id", "last_event_id"] {
            source_event_suffix(row.get(field), source_sha16)?;
        }
    }
    let optimizer_eligible = emitted["optimizer_eligibility"]["eligible"]
        .as_bool()
        .ok_or("physics_scope_missing")?;
    let full_audit_complete = flow["full_audit_complete"]
        .as_bool()
        .ok_or("command_accounting_unbound")?;
    let unresolved_execution_count = flow["unresolved_execution_count"]
        .as_u64()
        .ok_or("command_accounting_unbound")?;
    let time = flow["emitted"]["nominal_feed_time_s"]
        .as_f64()
        .ok_or("command_quantity_missing")?;
    let material = flow["emitted"]["volume_mm3"]
        .as_f64()
        .ok_or("command_quantity_missing")?;
    let peak_flow = flow["emitted"]["peak_mm3_s"]
        .as_f64()
        .ok_or("command_quantity_missing")?;
    if ![time, material, peak_flow]
        .iter()
        .all(|v| v.is_finite() && *v > 0.)
        || peak_flow > max_flow
    {
        return Err("command_quantity_outside_bound");
    }
    Ok(CommandObservation {
        geometry,
        machine,
        model,
        mode,
        execution_scope,
        source_sha16,
        optimizer_eligible,
        full_audit_complete,
        unresolved_execution_count,
        time,
        material,
        peak_flow,
    })
}
/// Choose the shortest audited nominal deposition-feed time subject to identical
/// per-command geometry/material, machine and physics scope, unchanged material
/// volume and the ORIGINAL flow cap. Unknown whole-machine/physical gates remain.
pub fn compare_verified_commands(report: &NativeSearchReport, max_flow: f64) -> CommandComparison {
    let baseline = if max_flow.is_finite() && max_flow > 0. {
        command_observation(report, 0, max_flow)
    } else {
        Err("invalid_flow_limit")
    };
    let mut best = baseline.as_ref().ok().map(|v| v.time);
    let mut faster_variant = None;
    let mut rows = Vec::with_capacity(report.candidates.len());
    for id in 0..report.candidates.len() {
        let outcome = if id == 0 {
            baseline
                .as_ref()
                .map(|value| *value)
                .map_err(|reason| *reason)
        } else {
            command_observation(report, id, max_flow).and_then(|candidate| {
                let original = baseline.as_ref().map_err(|_| "baseline_unchecked")?;
                if candidate.geometry != original.geometry
                    || candidate.machine != original.machine
                    || candidate.material != original.material
                {
                    return Err("deposition_geometry_or_material_changed");
                }
                if candidate.model != original.model
                    || candidate.mode != original.mode
                    || !same_execution_scope(
                        candidate.execution_scope,
                        candidate.source_sha16,
                        original.execution_scope,
                        original.source_sha16,
                    )?
                    || candidate.optimizer_eligible != original.optimizer_eligible
                    || candidate.full_audit_complete != original.full_audit_complete
                    || candidate.unresolved_execution_count != original.unresolved_execution_count
                {
                    return Err("physics_or_execution_scope_changed");
                }
                Ok(candidate)
            })
        };
        match outcome {
            Ok(value) => {
                if id != 0 && best.is_some_and(|old| value.time < old) {
                    best = Some(value.time);
                    faster_variant = Some(id);
                }
                rows.push(CommandComparisonRow {
                    candidate: id,
                    disposition: if id == 0 { "baseline" } else { "comparable" },
                    reason: "audited_body_commands_only",
                    nominal_body_feed_time_s: Some(value.time),
                    commanded_body_material_mm3: Some(value.material),
                    peak_commanded_body_flow_mm3_s: Some(value.peak_flow),
                });
            }
            Err(reason) => rows.push(CommandComparisonRow {
                candidate: id,
                disposition: "excluded",
                reason,
                nominal_body_feed_time_s: None,
                commanded_body_material_mm3: None,
                peak_commanded_body_flow_mm3_s: None,
            }),
        }
    }
    CommandComparison {
        schema: "3dp/native-command-comparison/1",
        scope: "Audited nominal body deposition L/F only; unchanged deposited geometry/material and model/machine/numerical scope. Excludes travel, acceleration, waits, prime, ending, delivered flow, physical quality and selection.",
        baseline: 0,
        faster_variant,
        rows,
        selection_eligible: false,
        physical_superiority_claimed: false,
    }
}
fn runtime_identity(
    options: &SimOptions,
    direct: &DirectOptions,
) -> Result<String, OptimizationFailure> {
    if options.calibration.is_some() || options.printer_state.is_some() || options.region.is_some()
    {
        return Err(fail(
            "mutable_model_input",
            "Native campaign requires frozen complete model/initial state.",
        ));
    }
    let thresholds = options
        .thresholds
        .clone()
        .unwrap_or_else(|| options.root.join("profiles/thresholds-default.toml"));
    let thresholds_sha = crate::evidence::digest(&thresholds)
        .map_err(|e| fail("model_input_unavailable", e.to_string()))?;
    hash(
        &serde_json::json!({"implementation":crate::sim_engine::run::implementation_signature(),"direct":direct,
        "thresholds_sha256":thresholds_sha,"features":options.features,"loads":options.loads,"ambient_c":options.ambient_c,
        "element_mm":options.element_mm,"raster_mm":options.raster_mm,"max_elements":options.max_elements,
        "max_lines":options.max_lines,"dynamics":options.dynamics,"allow_partial_parse":options.allow_partial_parse,"thermal":options.thermal}),
    )
}
fn admitted(
    report: &NativeSearchReport,
    request: &NativeSearchRequest,
    future: usize,
    task: &Task<'_>,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<(usize, usize, usize), OptimizationFailure> {
    let retained = worker::checked_size(report, deadline, cancel)?;
    let heap = mul(retained, 16)?;
    let task_bytes = worker::checked_size(task, deadline, cancel)?;
    // Fixed stack/indices/serialization-control allowance, reserved separately
    // from typed data; output Value decoding is precharged at x16 too.
    let overhead = add(
        add(mul(request.choices.len() + 1, 256)?, 64 * 1024)?,
        mul(task_bytes, 16)?,
    )?;
    let used = add(heap, overhead)?;
    let remaining = request.memory_bytes.checked_sub(used).ok_or_else(|| {
        fail(
            "memory_budget",
            "Retained native products exhausted total memory.",
        )
    })?;
    let child = request.generation_memory_bytes.min(remaining / 2);
    if child < 64 * 1024 * 1024 {
        return Err(fail(
            "memory_budget",
            "No bounded worker address space remains.",
        ));
    }
    let report_free = request
        .budget
        .max_retained_bytes
        .saturating_sub(add(retained, future)?);
    // During execution both bounded request/reply files coexist; disk/wire cap
    // includes them. A child can never force unbounded output or error strings.
    let wire = (remaining - child) / 16;
    let wire = wire.min(report_free / 2);
    // Wire is the total envelope allowance, already charged to original memory
    // and retention above. Its fixed observation share cannot crowd out the
    // admitted request or a failed-summary response after the child starts.
    worker::admit_wire(wire, task_bytes)?;
    Ok((child, wire, add(used, add(child, mul(wire, 16)?)?)?))
}
/// Parent stop conditions cannot erase an already-decoded child failure. Keep
/// its code and located cause, with a bounded parent annotation. This remains a
/// failed trial and cannot enter prediction()/tradeoff admission.
pub(crate) fn stopped_failure(
    mut error: OptimizationFailure,
    stop: &OptimizationFailure,
) -> OptimizationFailure {
    let note = if stop.code == "cancelled" {
        " [Parent cancellation observed after this failure.]"
    } else {
        " [Parent deadline expired after this failure.]"
    };
    if !error.message.ends_with(note) {
        error.message.push_str(note);
    }
    error
}
pub(crate) fn check_reply(
    reply: Reply,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<Reply, OptimizationFailure> {
    let stopped = worker::checkpoint(deadline, cancel).err();
    Ok(match reply {
        Reply::Failed { error, stages } => {
            let error = bounded_failure(error)?;
            Reply::Failed {
                error: match stopped {
                    Some(stop) => stopped_failure(error, &stop),
                    None => error,
                },
                stages,
            }
        }
        Reply::Complete { .. } if stopped.as_ref().is_some_and(|s| s.code == "cancelled") => {
            Reply::Cancelled
        }
        Reply::Complete { .. } if stopped.is_some() => Reply::Timeout,
        // A previously observed stop outcome remains in its original denominator.
        earlier => earlier,
    })
}
pub(crate) fn check_outcome(
    outcome: EvaluationOutcome,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<EvaluationOutcome, OptimizationFailure> {
    let Err(stop) = worker::checkpoint(deadline, cancel) else {
        return Ok(outcome);
    };
    Ok(match outcome {
        EvaluationOutcome::Failed { error } => EvaluationOutcome::Failed {
            error: stopped_failure(error, &stop),
        },
        EvaluationOutcome::Complete { .. } if stop.code == "cancelled" => {
            EvaluationOutcome::Cancelled
        }
        EvaluationOutcome::Complete { result } => EvaluationOutcome::Timeout {
            retained: Some(result),
        },
        earlier => earlier,
    })
}
fn reply_outcome(
    reply: Reply,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<EvaluationOutcome, OptimizationFailure> {
    let outcome = match check_reply(reply, deadline, cancel)? {
        Reply::Timeout => EvaluationOutcome::Timeout { retained: None },
        Reply::Cancelled => EvaluationOutcome::Cancelled,
        Reply::Failed { error, .. } => EvaluationOutcome::Failed { error },
        Reply::Complete { mut payload, .. } => {
            if payload["kind"] != "evaluated" {
                EvaluationOutcome::Failed {
                    error: fail("invalid_worker_output", "Expected actual FS09 evaluation."),
                }
            } else {
                match serde_json::from_value(payload["evaluation"].take()) {
                    Ok(result) => EvaluationOutcome::Complete { result },
                    Err(error) => EvaluationOutcome::Failed {
                        error: fail("invalid_worker_output", error.to_string()),
                    },
                }
            }
        }
    };
    // Decoding can itself produce a useful located failure just as the deadline
    // expires. Preserve it instead of converting the entire campaign to Err.
    check_outcome(outcome, deadline, cancel)
}
fn evaluate(
    report: &mut NativeSearchReport,
    id: usize,
    tier: Tier,
    request: &NativeSearchRequest,
    options: &SimOptions,
    direct: &DirectOptions,
    identity: &str,
    end: Instant,
    cancel: &AtomicBool,
    max_trials: usize,
) -> Result<(), OptimizationFailure> {
    let future = add(
        mul(max_trials - report.trials.len(), SUMMARY_RESERVE)?,
        add(mul(report.candidates.len(), 128)?, 8192)?,
    )?;
    let deadline = deadline(Instant::now(), request.budget.per_evaluation_ms, end)?;
    let baseline_policy = hash(&report.baseline.policy)?;
    let gates = &report.baseline.inspection["gates"];
    let options_charge = mul(size(&(&options.features, &options.loads))?, 16)?;
    if add(mul(size(report)?, 16)?, options_charge)? > request.memory_bytes {
        report.trials.push(Trial {
            ordinal: report.trials.len(),
            candidate: id,
            tier,
            outcome: EvaluationOutcome::Failed {
                error: fail("memory_budget", "No memory for frozen evaluation options."),
            },
        });
        report.evaluation_denominator = report.trials.len();
        return Ok(());
    }
    let task = if id == 0 {
        Task::Evaluate {
            execution: &report.baseline.execution,
            output: &report.baseline.output,
            audit: &report.baseline.audit,
            gates,
            policy_sha256: &baseline_policy,
            inputs: &report.baseline.inputs,
            options: WorkerOptions::new(options)?,
            direct,
        }
    } else {
        Task::EvaluateProduct {
            product: report.candidates[id].product.as_ref().unwrap(),
            inputs: &report.baseline.inputs,
            options: WorkerOptions::new(options)?,
            direct,
        }
    };
    let mut observation = timing::WorkerObservation::default();
    let (reply, reserved) = match admitted(report, request, future, &task, deadline, cancel) {
        Err(error) => (
            Reply::Failed {
                error,
                stages: vec![],
            },
            0,
        ),
        Ok((memory, wire, peak)) => {
            if runtime_identity(options, direct)? != identity {
                return Err(fail("evaluator_changed", "Frozen model inputs changed."));
            }
            let reply = worker::run_observed(
                &request.worker,
                &task,
                memory,
                wire,
                deadline,
                cancel,
                None,
                &mut observation,
            )
            .unwrap_or_else(|error| Reply::Failed {
                error,
                stages: vec![],
            });
            (reply, peak)
        }
    };
    report.meta.worker_observation.merge(observation);
    report.memory.peak_reserved_bytes = report.memory.peak_reserved_bytes.max(reserved);
    let mut outcome = reply_outcome(reply, deadline, cancel)?;
    if runtime_identity(options, direct)? != identity {
        outcome = EvaluationOutcome::Failed {
            error: fail(
                "evaluator_changed",
                "Model/thresholds changed during bounded evaluation.",
            ),
        };
    }
    outcome = check_outcome(outcome, deadline, cancel)?;
    if let EvaluationOutcome::Complete { result } = &outcome {
        let expected = if id == 0 {
            report.baseline.audit.gcode_sha256.as_str()
        } else {
            report.candidates[id].product.as_ref().unwrap()["product"]["audit"]["gcode_sha256"]
                .as_str()
                .unwrap_or("")
        };
        if result.inputs_sha256 != report.baseline.inputs.sha256()
            || result.gcode_sha256 != expected
        {
            outcome = EvaluationOutcome::Failed {
                error: fail(
                    "evaluation_identity",
                    "Worker prediction belongs to different final bytes/context.",
                ),
            };
        }
    }
    if let EvaluationOutcome::Complete { result } = &mut outcome {
        result.hard.push(super::flow::bound_gate(
            result.evidence["command_accounting"]["emitted"]["peak_mm3_s"].as_f64(),
            request.bounds.max_commanded_flow_mm3_s,
        ));
    }
    let free = request
        .budget
        .max_retained_bytes
        .saturating_sub(add(size(report)?, future)?);
    let outcome = fit_outcome(outcome, free)?;
    report.trials.push(Trial {
        ordinal: report.trials.len(),
        candidate: id,
        tier,
        outcome,
    });
    report.evaluation_denominator = report.trials.len();
    Ok(())
}
fn can_start(b: &SearchBudget, end: Instant, cancel: &AtomicBool) -> bool {
    !cancel.load(Ordering::Relaxed)
        && end.saturating_duration_since(Instant::now())
            >= Duration::from_millis(b.per_evaluation_ms)
}
/// All costly stage code runs behind rlimits + an independently polled deadline.
/// The caller transfers its exact reopened binding; no baseline tree is cloned.
pub fn search(
    binding: NativeBinding,
    request: &NativeSearchRequest,
    options: &SimOptions,
    direct: &DirectOptions,
    cancel: &AtomicBool,
) -> Result<NativeSearchReport, OptimizationFailure> {
    let b = &request.budget;
    let count = add(request.choices.len(), 1)?;
    validate_budget(b, count)?;
    let ScheduleSource::Native { intent } = &binding.execution.schedule.source else {
        return Err(fail("not_native", "Native archive required."));
    };
    if request.memory_bytes as u64 > intent.manufacturing.resources().memory_bytes
        || request.generation_memory_bytes < 64 * 1024 * 1024
        || request.generation_memory_bytes > request.memory_bytes
    {
        return Err(fail(
            "memory_budget",
            "Whole search memory must fit original FS01 memory; positive bounded worker reservation required.",
        ));
    }
    let trials = maximum_trials(b, count)?;
    let minimum = add(
        size(&binding)?,
        add(
            size(request)?,
            add(
                mul(count, 34_816)?,
                add(
                    mul(trials, SUMMARY_RESERVE)?,
                    add(16_384, size(&timing::CampaignMeta::default())?)?,
                )?,
            )?,
        )?,
    )?;
    if minimum > b.max_retained_bytes
        || add(mul(minimum, 16)?, request.generation_memory_bytes)? > request.memory_bytes
    {
        return Err(fail(
            "memory_budget",
            "Exact baseline, all summaries and one worker do not fit declared whole-search memory/wire cap.",
        ));
    }
    binding.validate()?;
    // Reject a malformed whole agreement list before evaluator setup, any
    // baseline trial or generation. Missing entries still become Unknown.
    drop(native::prediction_tolerances(&binding.inputs)?);
    request.bounds.validate()?;
    let runtime = runtime_identity(options, direct)?;
    let search_sha256 = hash(&(
        &binding.package_sha256,
        binding.inputs.sha256(),
        request,
        &runtime,
        OBJECTIVES,
    ))?;
    let end = Instant::now()
        .checked_add(Duration::from_millis(b.max_elapsed_ms))
        .ok_or_else(|| fail("invalid_budget", "Native deadline overflow."))?;
    let mut report=NativeSearchReport {schema:"3dp/native-optimization/2".into(),search_sha256,objectives:OBJECTIVES.iter().map(|s| s.to_string()).collect(),baseline:binding,candidates:Vec::with_capacity(count),trials:Vec::with_capacity(trials),
        proposed_denominator:count,generation_denominator:0,evaluation_denominator:0,tradeoffs:vec![],command_comparison:None,stop_reason:"declared_alternatives_complete".into(),
        retention:RetentionAccounting{maximum_bytes:b.max_retained_bytes,result_serialized_bytes:0,reserved_staging_bytes:0},
        memory:MemoryAccounting{maximum_bytes:request.memory_bytes,retained_charge_bytes:0,peak_reserved_bytes:0},
        source_scope:"Original FS01 sources required for native variants; archive baseline identity and all full products retained.".into(),
        time_budget_scope:"All generation/audit/FS09 calls run in an isolated process group with RLIMIT_AS/CPU/FSIZE; parent cancellation/deadline poll interval <=10ms plus OS scheduling/kill latency. Every confirmation requires its full declared slot. No synchronous physics fallback.".into(),
        selection_eligible:false,dispatch_authorized:false,physical_superiority_claimed:false,meta:timing::CampaignMeta::default()};
    for i in 0..count {
        report.candidates.push(NativeRecord {
            ordinal: i,
            choice: if i == 0 {
                None
            } else {
                Some(request.choices[i - 1].clone())
            },
            product: None,
            stages: vec![],
            rejection: None,
            duplicate_of: None,
            confirmed_feasible: false,
        });
    }
    let mut confirmations = 0;
    let mut screens = 0;
    if can_start(b, end, cancel) {
        evaluate(
            &mut report,
            0,
            Tier::Confirm,
            request,
            options,
            direct,
            &runtime,
            end,
            cancel,
            trials,
        )?;
        confirmations += 1;
    }
    for i in 1..count {
        // Generation and final confirmation each get one complete slot.
        if !can_start(b, end, cancel)
            || end.saturating_duration_since(Instant::now())
                < Duration::from_millis(b.per_evaluation_ms.saturating_mul(2))
        {
            let code = if cancel.load(Ordering::Relaxed) {
                "cancelled"
            } else {
                "time_budget"
            };
            report.candidates[i].rejection = Some(fail(
                code,
                "No complete generation and reserved confirmation slots remain.",
            ));
            report.stop_reason = code.into();
            continue;
        }
        let choice = &request.choices[i - 1];
        if let Some(j) = request.choices[..i - 1].iter().position(|c| {
            c.deposition_feed_mm_s == choice.deposition_feed_mm_s
                && c.acceleration_mm_s2 == choice.acceleration_mm_s2
        }) {
            report.candidates[i].duplicate_of = Some(j + 1);
            continue;
        }
        let ScheduleSource::Native { intent } = &report.baseline.execution.schedule.source else {
            unreachable!()
        };
        let mut resources = intent.manufacturing.resources().clone();
        // Physical address-space cap also covers native library allocations that
        // have not yet adopted WorkBudget; the logical budget is a subset.
        resources.memory_bytes = (request.generation_memory_bytes / 2) as u64;
        resources.wall_time_seconds = resources
            .wall_time_seconds
            .min(b.per_evaluation_ms / 1000 + 1);
        let task = Task::Generate {
            frozen: intent.manufacturing.single()?,
            policy: &report.baseline.policy,
            machine: &report.baseline.execution.machine,
            choice,
            bounds: &request.bounds,
            resources: &resources,
        };
        let future = add(
            mul(count - i, 34_816)?,
            add(mul(trials - report.trials.len(), SUMMARY_RESERVE)?, 16_384)?,
        )?;
        let d = deadline(Instant::now(), b.per_evaluation_ms, end)?;
        let admission = admitted(&report, request, future, &task, d, cancel);
        let mut observation = timing::WorkerObservation::default();
        let (reply, peak) = match admission {
            Err(error) => (
                Reply::Failed {
                    error,
                    stages: vec![],
                },
                0,
            ),
            Ok((memory, wire, peak)) => {
                report.generation_denominator += 1;
                (
                    worker::run_observed(
                        &request.worker,
                        &task,
                        memory,
                        wire,
                        d,
                        cancel,
                        None,
                        &mut observation,
                    )
                    .unwrap_or_else(|error| Reply::Failed {
                        error,
                        stages: vec![],
                    }),
                    peak,
                )
            }
        };
        report.meta.worker_observation.merge(observation);
        report.memory.peak_reserved_bytes = report.memory.peak_reserved_bytes.max(peak);
        let reply = check_reply(reply, d, cancel)?;
        match reply {
            Reply::Complete {
                mut payload,
                stages,
            } => {
                if payload["kind"] != "generated" {
                    return Err(fail(
                        "invalid_worker_output",
                        "Expected complete native product.",
                    ));
                }
                let product = payload["candidate"].take();
                if product["target_sha256"] != report.baseline.inputs.target_sha256()
                    || product["manufacturing_candidate_sha256"]
                        != report.baseline.inspection["candidate_sha256"]
                {
                    return Err(fail(
                        "native_target_changed",
                        "Worker replaced original target/manufacturing identity.",
                    ));
                }
                let sha = &product["product"]["audit"]["gcode_sha256"];
                let duplicate = if *sha == report.baseline.audit.gcode_sha256 {
                    Some(0)
                } else {
                    report.candidates[..i]
                        .iter()
                        .find(|c| {
                            c.product
                                .as_ref()
                                .is_some_and(|p| p["product"]["audit"]["gcode_sha256"] == *sha)
                        })
                        .map(|c| c.ordinal)
                };
                report.candidates[i].duplicate_of = duplicate;
                report.candidates[i].stages = stages;
                if duplicate.is_none() {
                    report.candidates[i].product = Some(product);
                }
            }
            Reply::Failed { error, stages } => {
                report.candidates[i].stages = stages;
                report.candidates[i].rejection = Some(bounded_failure(error)?);
            }
            Reply::Timeout => {
                report.candidates[i].rejection = Some(fail(
                    "timeout",
                    "OS-bounded native generation reached its deadline.",
                ))
            }
            Reply::Cancelled => {
                report.candidates[i].rejection = Some(fail(
                    "cancelled",
                    "Native generation process group cancelled.",
                ))
            }
        }
        if report.candidates[i].product.is_some()
            && screens < b.screen_evaluations
            && can_start(b, end, cancel)
            && end.saturating_duration_since(Instant::now())
                >= Duration::from_millis(b.per_evaluation_ms.saturating_mul(2))
        {
            evaluate(
                &mut report,
                i,
                Tier::Screen,
                request,
                options,
                direct,
                &runtime,
                end,
                cancel,
                trials,
            )?;
            screens += 1;
        }
    }
    let objectives = report.objectives.clone();
    let mut pending: Vec<_> = (1..count)
        .filter(|i| report.candidates[*i].product.is_some())
        .collect();
    pending.sort_by_key(|i| {
        let rank = prediction(&report, *i, Tier::Screen).map_or(usize::MAX, |s| {
            (1..count)
                .filter(|j| {
                    *j != *i
                        && prediction(&report, *j, Tier::Screen)
                            .is_some_and(|r| interval_dominates(r, s, &objectives))
                })
                .count()
        });
        (rank, *i)
    });
    for i in pending {
        if confirmations >= b.confirmation_evaluations {
            report.stop_reason = "confirmation_budget".into();
            break;
        }
        if !can_start(b, end, cancel) {
            report.stop_reason = if cancel.load(Ordering::Relaxed) {
                "cancelled"
            } else {
                "time_budget"
            }
            .into();
            break;
        }
        evaluate(
            &mut report,
            i,
            Tier::Confirm,
            request,
            options,
            direct,
            &runtime,
            end,
            cancel,
            trials,
        )?;
        confirmations += 1;
    }
    report.tradeoffs.push(0);
    for i in 0..count {
        report.candidates[i].confirmed_feasible =
            prediction(&report, i, Tier::Confirm).is_some_and(Evaluation::feasible);
    }
    for i in 1..count {
        let Some(result) = prediction(&report, i, Tier::Confirm).filter(|r| r.feasible()) else {
            continue;
        };
        if !(0..count).any(|j| {
            j != i
                && prediction(&report, j, Tier::Confirm)
                    .is_some_and(|r| r.feasible() && interval_dominates(r, result, &objectives))
        }) && report.tradeoffs.len() < b.max_tradeoffs
        {
            report.tradeoffs.push(i);
        }
    }
    report.command_comparison = Some(compare_verified_commands(
        &report,
        request.bounds.max_commanded_flow_mm3_s,
    ));
    for _ in 0..12 {
        let wire = size(&report)?;
        let heap = mul(wire, 16)?;
        if report.retention.result_serialized_bytes == wire
            && report.memory.retained_charge_bytes == heap
        {
            if wire > b.max_retained_bytes || heap > request.memory_bytes {
                return Err(fail(
                    "memory_budget",
                    "Complete native report exceeds declared cap.",
                ));
            }
            return Ok(report);
        }
        report.retention.result_serialized_bytes = wire;
        report.memory.retained_charge_bytes = heap;
    }
    Err(fail(
        "retention_budget",
        "Native accounting did not converge.",
    ))
}

#[cfg(test)]
mod failure_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decoded_child_failure_keeps_location_and_stages_after_parent_expiry_or_cancel() {
        let expired = Instant::now();
        let cancel = AtomicBool::new(false);
        let cause = "event native-body/417: heater component intersects protected feature pin-2";
        let reply = check_reply(
            Reply::Failed {
                error: fail("emitted_clearance_collision", cause),
                stages: vec![StageIdentity {
                    name: "emitted-audit".into(),
                    sha256: "retained-stage-identity".into(),
                    serialized_bytes: 123,
                }],
            },
            expired,
            &cancel,
        )
        .unwrap();
        let Reply::Failed { error, stages } = reply else {
            panic!("Failure must survive expiry");
        };
        assert_eq!(stages.len(), 1);
        assert_eq!(stages[0].name, "emitted-audit");
        assert_eq!(error.code, "emitted_clearance_collision");
        assert!(error.message.starts_with(cause));
        assert!(error.message.contains("Parent deadline"));
        // The later check after identity validation also must keep the cause.
        cancel.store(true, Ordering::Relaxed);
        let outcome = check_outcome(EvaluationOutcome::Failed { error }, expired, &cancel).unwrap();
        let EvaluationOutcome::Failed { error } = outcome else {
            panic!("Cancellation cannot erase an existing failure");
        };
        assert_eq!(error.code, "emitted_clearance_collision");
        assert!(error.message.starts_with(cause));
        assert!(error.message.contains("Parent deadline"));
        assert!(error.message.contains("Parent cancellation"));
    }

    #[test]
    fn malformed_decoded_reply_remains_a_failed_trial_and_late_success_cannot_promote() {
        let cancel = AtomicBool::new(false);
        let future = Instant::now().checked_add(Duration::from_secs(5)).unwrap();
        let outcome = reply_outcome(
            Reply::Complete {
                payload: json!({"kind":"evaluated","evaluation":{"hard":"malformed"}}),
                stages: vec![],
            },
            future,
            &cancel,
        )
        .unwrap();
        assert!(
            matches!(outcome, EvaluationOutcome::Failed {ref error} if error.code == "invalid_worker_output")
        );
        let failed = check_outcome(outcome, Instant::now(), &cancel).unwrap();
        assert!(
            matches!(failed, EvaluationOutcome::Failed {ref error} if error.code == "invalid_worker_output")
        );
        let result = Evaluation {
            inputs_sha256: "original-input".into(),
            gcode_sha256: "final-bytes".into(),
            hard: vec![],
            soft: vec![],
            unknown: vec![],
            evidence: json!({"located":"candidate-2"}),
        };
        let late = check_outcome(
            EvaluationOutcome::Complete { result },
            Instant::now(),
            &cancel,
        )
        .unwrap();
        let EvaluationOutcome::Timeout {
            retained: Some(result),
        } = late
        else {
            panic!("Late success cannot be a winner");
        };
        assert_eq!(result.gcode_sha256, "final-bytes");
        assert_eq!(result.evidence["located"], "candidate-2");
    }
}
