//! Bind actual FS08 packages and regenerate available FS07/FS03 process knobs.
//! Native products never inherit eligibility merely from the archive existing.
use super::{
    donor::{EditPolicy, SettingsDelta},
    *,
};
use crate::{
    deposition::{Limits, ObservedCommandPlan, ScheduleSource},
    lowering,
    manufacturing::FrozenPlan,
    native_slice::{self, NativePolicy, PreparedNative},
    planar::WorkBudget,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

#[derive(Serialize)]
pub struct NativeBinding {
    binding_sha256: String,
    pub package_sha256: String,
    pub inputs: FrozenInputs,
    pub baseline: ObservedCommandPlan,
    pub execution: lowering::ExecutionPlan,
    pub inspection: Value,
    pub output: lowering::LoweredOutput,
    pub audit: lowering::AuditReport,
    pub policy: NativePolicy,
    pub reader_resources: native_slice::ReaderResources,
    pub command_accounting: flow::CommandedFlow,
}
impl NativeBinding {
    fn content_hash(&self) -> Result<String, OptimizationFailure> {
        super::search::digest_serialized(&(
            &self.package_sha256,
            &self.inputs,
            &self.baseline,
            &self.execution,
            &self.inspection,
            &self.output,
            &self.audit,
            &self.policy,
            &self.reader_resources,
            &self.command_accounting,
        ))
        .map(|(_, h)| h)
    }
    /// Internal transport from the actual hash-checked companion only. Public
    /// callers still obtain authority through full FS08 package replay.
    pub(crate) fn from_worker(value: Value) -> Result<Self, OptimizationFailure> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Transport {
            binding_sha256: String,
            package_sha256: String,
            inputs: FrozenInputs,
            baseline: ObservedCommandPlan,
            execution: lowering::ExecutionPlan,
            inspection: Value,
            output: lowering::LoweredOutput,
            audit: lowering::AuditReport,
            policy: NativePolicy,
            reader_resources: native_slice::ReaderResources,
            command_accounting: flow::CommandedFlow,
        }
        let t: Transport = serde_json::from_value(value)
            .map_err(|e| fail("invalid_worker_output", e.to_string()))?;
        let binding = Self {
            binding_sha256: t.binding_sha256,
            package_sha256: t.package_sha256,
            inputs: t.inputs,
            baseline: t.baseline,
            execution: t.execution,
            inspection: t.inspection,
            output: t.output,
            audit: t.audit,
            policy: t.policy,
            reader_resources: t.reader_resources,
            command_accounting: t.command_accounting,
        };
        binding.validate()?;
        Ok(binding)
    }
    pub(crate) fn validate(&self) -> Result<(), OptimizationFailure> {
        self.inputs.validate()?;
        if self.content_hash()? != self.binding_sha256 {
            return Err(fail(
                "native_package_changed",
                "Frozen source-bound native package was mutated after reopening.",
            ));
        }
        Ok(())
    }
}
/// Reopen the actual FS08 archive with exact archived-source semantic replay.
/// Comparative/physical gates remain evidence; they do not prevent evaluation.
pub fn open_package(
    directory: &Path,
    expected_sha256: &str,
    model: Value,
    scope: Value,
    limits: &Limits,
    resources: &native_slice::ReaderResources,
) -> Result<NativeBinding, OptimizationFailure> {
    let package =
        native_slice::read_package_with_resources(directory, expected_sha256, limits, resources)
            .map_err(|e| fail(&e.code, e.message))?;
    bind_reopened_package(package, expected_sha256, model, scope, limits, resources)
}

/// Only the bounded worker supplies an already replayed package here. This is
/// shared with the ordinary public opener; it is not a caller-forged binding API.
pub(crate) fn bind_reopened_package(
    package: native_slice::ReopenedNative,
    expected_sha256: &str,
    model: Value,
    scope: Value,
    limits: &Limits,
    resources: &native_slice::ReaderResources,
) -> Result<NativeBinding, OptimizationFailure> {
    let inspection = &package.inspection;
    if !inspection.byte_integrity_verified || !inspection.semantic_replay_verified {
        return Err(fail(
            "native_package_unqualified",
            "Native package byte integrity or archived-source semantic replay failed.",
        ));
    }
    if inspection.gcode_sha256 != crate::evidence::digest_bytes(package.output.gcode.as_bytes()) {
        return Err(fail(
            "native_package_changed",
            "Native final bytes/audit differ from the inspected package.",
        ));
    }
    let ScheduleSource::Native { intent } = &package.execution.schedule.source else {
        return Err(fail("not_native", "Package does not bind native intent."));
    };
    let inputs = FrozenInputs::from_native(
        intent.manufacturing.single()?,
        model,
        scope,
        Some(expected_sha256.into()),
    )?;
    // Read the actual importer policy used by FS03, rather than guessing
    // filament conversion. Construct only the explicit bindings available here.
    let mut options = crate::deposition::ImportOptions::default();
    options.limits = limits.clone();
    for e in &package.execution.events {
        // Conversion is recovered from actual final FS03 commanded/deposition
        // accounting only by the public emitter/parser route, below. A native
        // caller may use the execution directly without this observed adapter.
        if let Some(tool) = e.tool {
            let diameter = package.execution.machine.filament_diameter_mm();
            options.filament_diameter_mm.insert(tool, diameter);
        }
    }
    let baseline = crate::deposition::import_reader(package.output.gcode.as_bytes(), &options)?;
    let command_accounting =
        flow::after_audit(&package.execution, &package.output, &package.audit, limits)?;
    let mut binding = NativeBinding {
        binding_sha256: String::new(),
        package_sha256: expected_sha256.into(),
        inputs,
        baseline,
        execution: package.execution,
        inspection: serde_json::to_value(inspection)
            .map_err(|e| fail("serialization", e.to_string()))?,
        output: package.output,
        audit: package.audit,
        policy: package.policy,
        reader_resources: resources.clone(),
        command_accounting,
    };
    binding.binding_sha256 = binding.content_hash()?;
    Ok(binding)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeProcessChoice {
    pub deposition_feed_mm_s: f64,
    pub acceleration_mm_s2: f64,
}
#[derive(Serialize)]
pub struct NativeCandidate {
    pub target_sha256: String,
    pub manufacturing_candidate_sha256: String,
    pub policy_sha256: String,
    pub deltas: Vec<SettingsDelta>,
    pub product: PreparedNative,
    pub command_accounting: flow::CommandedFlow,
}
/// Real native regeneration through section/walls/fill/foundation/scheduler and
/// lowering. Retain is called by FS08 after each stage, including before a later
/// failure. Caller must retain every error as a candidate denominator entry.
pub fn generate(
    frozen: &FrozenPlan,
    baseline: &NativePolicy,
    machine: &lowering::MachineProfile,
    choice: &NativeProcessChoice,
    bounds: &EditPolicy,
    budget: &mut WorkBudget,
    retain: impl FnMut(&str, &[u8]) -> native_slice::Result<()>,
) -> Result<NativeCandidate, OptimizationFailure> {
    generate_observed(
        frozen,
        baseline,
        machine,
        choice,
        bounds,
        budget,
        retain,
        &mut super::timing::ChildPhases::default(),
    )
}
pub(crate) fn generate_observed(
    frozen: &FrozenPlan,
    baseline: &NativePolicy,
    machine: &lowering::MachineProfile,
    choice: &NativeProcessChoice,
    bounds: &EditPolicy,
    budget: &mut WorkBudget,
    retain: impl FnMut(&str, &[u8]) -> native_slice::Result<()>,
    phases: &mut super::timing::ChildPhases,
) -> Result<NativeCandidate, OptimizationFailure> {
    bounds.validate()?;
    if !choice.deposition_feed_mm_s.is_finite()
        || choice.deposition_feed_mm_s < bounds.feed_mm_s.min
        || choice.deposition_feed_mm_s > bounds.feed_mm_s.max
        || !choice.acceleration_mm_s2.is_finite()
        || choice.acceleration_mm_s2 < bounds.acceleration_mm_s2.min
        || choice.acceleration_mm_s2 > bounds.acceleration_mm_s2.max
    {
        return Err(fail(
            "native_process_bound",
            "Native controls exceed frozen permitted bounds.",
        ));
    }
    frozen.verify().map_err(|e| fail(&e.code, e.message))?;
    let target = frozen.plan().target_sha256().to_owned();
    let candidate = frozen.candidate_sha256().to_owned();
    let mut policy = baseline.clone();
    // The scheduler owns native process actions; matching lowering values cannot
    // replace or silently bypass its checked path-specific contact overrides.
    policy.scheduler.motion.deposition_feed_mm_s = choice.deposition_feed_mm_s;
    policy.scheduler.motion.acceleration_mm_s2 = choice.acceleration_mm_s2;
    policy.process.deposition_feed_mm_s = choice.deposition_feed_mm_s;
    policy.process.acceleration_mm_s2 = choice.acceleration_mm_s2;
    let policy_sha256 = hash(&policy)?;
    let product = phases
        .native_compose
        .measure(|| native_slice::compose(frozen, &policy, machine, budget, retain))
        .map_err(|e| fail(&e.code, e.message))?;
    let final_audit = phases
        .final_audit
        .measure(|| {
            lowering::audit(
                &product.execution,
                product.output.gcode.as_bytes(),
                &product.output.sidecar,
                &policy.limits,
            )
        })
        .map_err(|e| fail(&e.code, e.message))?;
    if final_audit != product.audit
        || product
            .intent
            .manufacturing
            .single()?
            .plan()
            .target_sha256()
            != target
        || product.intent.manufacturing.candidate_sha256() != candidate
    {
        return Err(fail(
            "native_identity_changed",
            "Reparsed native audit/target/manufacturing identity changed.",
        ));
    }
    let command_accounting = phases.commanded_flow.measure(|| {
        flow::after_audit(
            &product.execution,
            &product.output,
            &final_audit,
            &policy.limits,
        )
    })?;
    let process_gate = flow::bound_gate(
        Some(command_accounting.emitted.peak_mm3_s),
        bounds.max_commanded_flow_mm3_s,
    );
    if process_gate.state != GateState::Pass {
        return Err(fail("native_command_flow_bound", process_gate.detail));
    }
    let deltas = vec![
        SettingsDelta {
            source_line: 0,
            control: "native.scheduler.motion.deposition_feed_mm_s".into(),
            before: baseline.scheduler.motion.deposition_feed_mm_s,
            after: choice.deposition_feed_mm_s,
            unit: "mm/s".into(),
            restored_at_line: None,
        },
        SettingsDelta {
            source_line: 0,
            control: "native.scheduler.motion.acceleration_mm_s2".into(),
            before: baseline.scheduler.motion.acceleration_mm_s2,
            after: choice.acceleration_mm_s2,
            unit: "mm/s2".into(),
            restored_at_line: None,
        },
    ];
    Ok(NativeCandidate {
        target_sha256: target,
        manufacturing_candidate_sha256: candidate,
        policy_sha256,
        deltas,
        product,
        command_accounting,
    })
}

/// Evaluate a generated native candidate through the actual FS09 execution and
/// independently audited emitted-byte adapters. Both reports remain attached;
/// incomplete FS03/FS07/FS09 gates cannot become optimizer feasibility.
pub fn evaluate(
    candidate: &NativeCandidate,
    inputs: &FrozenInputs,
    options: &crate::sim_engine::run::SimOptions,
    direct: &crate::sim_engine::direct::DirectOptions,
) -> Result<Evaluation, OptimizationFailure> {
    inputs.validate()?;
    if inputs.target_sha256() != candidate.target_sha256 {
        return Err(fail(
            "native_target_changed",
            "Native candidate and frozen finished target differ.",
        ));
    }
    let p = &candidate.product;
    evaluate_parts(
        &p.execution,
        &p.output,
        &p.audit,
        &p.gates,
        &candidate.policy_sha256,
        inputs,
        options,
        direct,
    )
}
/// Evaluate the actual semantically reopened original archive as ordinal zero.
pub fn evaluate_package(
    binding: &NativeBinding,
    options: &crate::sim_engine::run::SimOptions,
    direct: &crate::sim_engine::direct::DirectOptions,
) -> Result<Evaluation, OptimizationFailure> {
    binding.validate()?;
    let gates: Vec<native_slice::Gate> =
        serde_json::from_value(binding.inspection["gates"].clone())
            .map_err(|e| fail("invalid_package_gates", e.to_string()))?;
    evaluate_parts(
        &binding.execution,
        &binding.output,
        &binding.audit,
        &gates,
        &hash(&binding.policy)?,
        &binding.inputs,
        options,
        direct,
    )
}
pub(crate) fn evaluate_parts(
    execution: &lowering::ExecutionPlan,
    output: &lowering::LoweredOutput,
    audit: &lowering::AuditReport,
    gates: &[native_slice::Gate],
    policy_sha256: &str,
    inputs: &FrozenInputs,
    options: &crate::sim_engine::run::SimOptions,
    direct: &crate::sim_engine::direct::DirectOptions,
) -> Result<Evaluation, OptimizationFailure> {
    evaluate_parts_observed(
        execution,
        output,
        audit,
        gates,
        policy_sha256,
        inputs,
        options,
        direct,
        &mut super::timing::ChildPhases::default(),
    )
}
pub(crate) fn evaluate_parts_observed(
    execution: &lowering::ExecutionPlan,
    output: &lowering::LoweredOutput,
    audit: &lowering::AuditReport,
    gates: &[native_slice::Gate],
    policy_sha256: &str,
    inputs: &FrozenInputs,
    options: &crate::sim_engine::run::SimOptions,
    direct: &crate::sim_engine::direct::DirectOptions,
    phases: &mut super::timing::ChildPhases,
) -> Result<Evaluation, OptimizationFailure> {
    let repeated = phases
        .final_audit
        .measure(|| lowering::audit_output(execution, output, &direct.limits))
        .map_err(|e| fail(&e.code, e.message))?;
    if repeated.report() != audit {
        return Err(fail(
            "native_audit_changed",
            "Repeated full final-byte audit differs.",
        ));
    }
    if options.calibration.is_some() || options.printer_state.is_some() || options.region.is_some()
    {
        return Err(fail(
            "mutable_model_input",
            "Native evaluation needs complete frozen model/initial conditions.",
        ));
    }
    // Recompute from the actual audited final bytes. Cached candidate/binding
    // accounting is retained evidence, never authority for this evaluation.
    let (command_accounting, flow_metric, flow_agreement) =
        phases.commanded_flow.measure(|| {
            let accounting =
                flow::after_audit(execution, output, repeated.report(), &direct.limits)?;
            let (metric, agreement) = flow::assess(&accounting, inputs)?;
            Ok::<_, OptimizationFailure>((accounting, metric, agreement))
        })?;
    // A process-only comparison may change feed, but it must not change any
    // located deposition path, volume, material, stratum or emitted segment
    // length. This digest comes from the independently audited command map;
    // event hashes include feed and therefore cannot express that invariant.
    let command_geometry_sha256 = hash(
        &command_accounting
            .rows
            .iter()
            .map(|row| {
                let event = &execution.events[row.event_index];
                (
                    &row.origin,
                    &event.object_id,
                    &event.material_id,
                    &event.tool,
                    &event.layer,
                    &event.stratum,
                    &event.extrusion_role,
                    &event.volumes,
                    &event.spans,
                    row.direct.volume_mm3,
                    row.direct.length_mm,
                    row.emitted.volume_mm3,
                    row.emitted.length_mm,
                )
            })
            .collect::<Vec<_>>(),
    )?;
    let mut opts = options.clone();
    opts.model = None;
    opts.model_value = Some(inputs.model.clone());
    opts.context = inputs.scope.clone();
    let mut original = phases
        .direct_simulation
        .measure(|| crate::sim_engine::direct::simulate_execution(execution, &opts, direct))
        .map_err(|e| fail(e.code, e.message))?
        .report;
    let (final_result, reuse) = phases
        .emitted_simulation
        .measure(|| crate::sim_engine::direct::simulate_emitted_audited(repeated, &opts, direct))
        .map_err(|e| fail(e.code, e.message))?;
    phases.emitted_audit_returns.record(reuse);
    let mut final_result = final_result.report;
    // Feed the existing frozen-pointer agreement gate the independently
    // audited command quantities too. These fields are explicitly FS10
    // annotations; original FS09 timing/material/physical outputs stay intact.
    for (report, totals) in [
        (&mut original, &command_accounting.direct),
        (&mut final_result, &command_accounting.emitted),
    ] {
        report["command_accounting"] = serde_json::json!({
            "source":"FS10 independently audited native deposition commands",
            "basis":flow::BASIS,"unit":"mm3/s",
            "native_body_peak_commanded_flow_mm3_s":totals.peak_mm3_s,
        });
    }
    let layer_gate = phases.layer_projection.measure(|| {
        attach_layer_predictions(
            execution,
            output,
            inputs,
            direct,
            &mut original,
            &mut final_result,
        )
    })?;
    let time = final_result["timing"]["total_time_s"].as_f64();
    let material = final_result["volume_accounting"]["deposited_command_known_mm3"].as_f64();
    let material_known =
        final_result["volume_accounting"]["deposited_command_unknown_events"].as_u64() == Some(0);
    let unknown = if final_result["optimizer_eligibility"]["eligible"] != true {
        vec!["Final native simulation is outside calibrated/execution scope; physical feature predictions cannot promote it.".into()]
    } else {
        vec![]
    };
    let soft = vec![
        flow_metric,
        Metric {
            name: "command_time_s".into(),
            unit: "s".into(),
            basis: "FS09 final emitted-byte complete command duration".into(),
            interval: time.map(Interval::point),
            evidence: MetricEvidence::CommandModel,
            eligible: final_result["timing"]["complete"] == true
                && time.is_some_and(|v| v.is_finite()),
            reason: "Bounded software motion model, not measured duration.".into(),
        },
        Metric {
            name: "commanded_material_mm3".into(),
            unit: "mm3".into(),
            basis: "FS09 final emitted deposited-command accounting".into(),
            interval: material.map(Interval::point),
            evidence: MetricEvidence::CommandModel,
            eligible: material_known && material.is_some_and(|v| v.is_finite()),
            reason: "Commanded material, not delivered material.".into(),
        },
    ];
    let mut hard = candidate_gates(gates, audit);
    hard.push(prediction_agreement(&original, &final_result, inputs)?);
    hard.push(layer_gate);
    hard.push(flow_agreement);
    Ok(Evaluation {
        inputs_sha256: inputs.sha256().into(),
        gcode_sha256: crate::evidence::digest_bytes(output.gcode.as_bytes()),
        hard,
        soft,
        unknown,
        evidence: serde_json::json!({"scope":"native software evaluation; original physical/target qualification gates remain","native_policy_sha256":policy_sha256,"command_geometry_sha256":command_geometry_sha256,"command_accounting":command_accounting,"gates":gates,"audit":audit,"direct_simulation":original,"simulation":final_result}),
    })
}

/// Only the FS08 route comparison OUTPUT is excluded from candidate constraints.
/// Every other route gate remains unknown; selection and dispatch are separate.
pub fn candidate_gates(gates: &[native_slice::Gate], audit: &lowering::AuditReport) -> Vec<Gate> {
    let mut result = vec![Gate {
        name: "native_final_byte_audit".into(),
        state: if audit.complete {
            GateState::Pass
        } else {
            GateState::Unknown
        },
        detail: "Full FS03 final-byte semantic audit, including unresolved machine effects.".into(),
    }];
    result.extend(
        gates
            .iter()
            .filter(|g| !(g.stage == "comparison" && g.code == "comparative_bounds_unverified"))
            .map(|g| Gate {
                name: format!("native.{}.{}", g.stage, g.code),
                state: GateState::Unknown,
                detail: g.message.clone(),
            }),
    );
    result
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictionTolerance {
    pub pointer: String,
    pub absolute: f64,
    pub relative: f64,
}
/// Validate every supplied entry before native search starts any evaluation or
/// generation. Missing predictions/tolerances remain Unknown in their gates.
/// Reused at evaluation boundaries; no alternate tolerance policy is introduced.
pub(crate) fn prediction_tolerances(
    inputs: &FrozenInputs,
) -> Result<Vec<PredictionTolerance>, OptimizationFailure> {
    inputs.validate()?;
    prediction_tolerances_from_scope(&inputs.scope)
}
/// The identical list policy for a context already snapshotted by the CLI,
/// before a source-bound FrozenInputs can exist. This validates declarations
/// only; package replay and final immutable context equality remain required.
pub(crate) fn prediction_tolerances_from_scope(
    scope: &Value,
) -> Result<Vec<PredictionTolerance>, OptimizationFailure> {
    let Some(value) = scope.get("native_prediction_agreement") else {
        return Ok(Vec::new());
    };
    let tolerances = Vec::<PredictionTolerance>::deserialize(value)
        .map_err(|e| fail("invalid_prediction_tolerance", e.to_string()))?;
    let mut pointers = std::collections::BTreeSet::new();
    for t in &tolerances {
        if !t.pointer.starts_with('/')
            || !t.absolute.is_finite()
            || t.absolute < 0.
            || !t.relative.is_finite()
            || t.relative < 0.
            || !pointers.insert(t.pointer.as_str())
        {
            return Err(fail(
                "invalid_prediction_tolerance",
                "Distinct pointers and finite nonnegative declared tolerances required before native generation/evaluation.",
            ));
        }
    }
    drop(pointers);
    Ok(tolerances)
}
/// Tolerances must be in immutable scope.native_prediction_agreement BEFORE
/// generation/evaluation. There is no post-result tolerance argument or default.
pub fn prediction_agreement(
    direct: &Value,
    emitted: &Value,
    inputs: &FrozenInputs,
) -> Result<Gate, OptimizationFailure> {
    let mut gate = Gate {
        name: "direct_emitted_prediction_agreement".into(),
        state: GateState::Unknown,
        detail: "Predeclared tolerances for all ranked command predictions are required.".into(),
    };
    let tolerances = prediction_tolerances(inputs)?;
    let pointers: std::collections::BTreeSet<_> =
        tolerances.iter().map(|t| t.pointer.as_str()).collect();
    let mut unknown = [
        "/timing/total_time_s",
        "/volume_accounting/deposited_command_known_mm3",
    ]
    .iter()
    .any(|p| !pointers.contains(p));
    let mut failed = false;
    for t in &tolerances {
        match (
            direct.pointer(&t.pointer).and_then(Value::as_f64),
            emitted.pointer(&t.pointer).and_then(Value::as_f64),
        ) {
            (Some(a), Some(b)) if a.is_finite() && b.is_finite() => {
                let allowed = t.absolute + t.relative * a.abs().max(b.abs());
                if !allowed.is_finite() || (a - b).abs() > allowed {
                    failed = true;
                }
            }
            _ => unknown = true,
        }
    }
    gate.state = if failed {
        GateState::Fail
    } else if unknown {
        GateState::Unknown
    } else {
        GateState::Pass
    };
    gate.detail="Compared exact direct/emitted reports against frozen native_prediction_agreement; missing/nonfinite predictions remain unknown; any exceeded tolerance fails.".into();
    Ok(gate)
}

/// Per-layer agreement and cooling bounds come from actual FS09 direct/emitted
/// preparation and TimedStepper, with every installed machine effect retained.
/// Global unresolved timing keeps every affected per-layer total unknown.
fn attach_layer_predictions(
    execution: &lowering::ExecutionPlan,
    output: &lowering::LoweredOutput,
    inputs: &FrozenInputs,
    options: &crate::sim_engine::direct::DirectOptions,
    direct_report: &mut Value,
    emitted_report: &mut Value,
) -> Result<Gate, OptimizationFailure> {
    let mut gate=Gate{name:"native_layer_timing_and_cooling".into(),state:GateState::Unknown,
        detail:"Actual checked layers need complete FS09 timing, frozen layer tolerances and minimum lower-bound agreement.".into()};
    let Some(schedule) = execution.options.native_schedule.as_ref() else {
        return Ok(gate);
    };
    let model = &inputs.model["machine"];
    let (Some(corner), Some(acceleration), Some(cruise)) = (
        model["square_corner_velocity_mm_s"].as_f64(),
        model["default_accel_mm_s2"].as_f64(),
        model["minimum_cruise_ratio"].as_f64(),
    ) else {
        return Ok(gate);
    };
    if model["macro_seconds"]
        .as_object()
        .is_some_and(|m| !m.is_empty())
    {
        return Ok(gate);
    }
    let motion = crate::sim_engine::process::MotionMachine {
        square_corner_velocity_mm_s: corner,
        default_accel_mm_s2: acceleration,
        max_accel_mm_s2: model["max_accel_mm_s2"].as_f64(),
        max_velocity_mm_s: model["max_velocity_mm_s"].as_f64(),
        minimum_cruise_ratio: cruise,
        macro_seconds: Default::default(),
    };
    let direct = crate::sim_engine::direct::prepare_execution(execution, options)
        .map_err(|e| fail(e.code, e.message))?;
    let emitted = crate::sim_engine::direct::prepare_emitted(execution, output, options)
        .map_err(|e| fail(e.code, e.message))?;
    let ScheduleSource::Native { intent } = &execution.schedule.source else {
        return Err(fail(
            "not_native",
            "Layer projection requires immutable native sources.",
        ));
    };
    let mut budget = crate::planar::WorkBudget::new(&intent.manufacturing.resources())
        .map_err(|e| fail(&e.code, e.message))?;
    // One projection owned by FS07: exact FS09 calling-event hashes/layers,
    // complete chronology partition (including layer zero) and exact G4 waits.
    let direct =
        crate::native_schedule::time_execution_layers(execution, &direct, &motion, &mut budget)
            .map_err(|e| fail(&e.code, e.message))?;
    let emitted =
        crate::native_schedule::time_execution_layers(execution, &emitted, &motion, &mut budget)
            .map_err(|e| fail(&e.code, e.message))?;
    for (report, projection) in [
        (&mut *direct_report, direct),
        (&mut *emitted_report, emitted),
    ] {
        let mut value =
            serde_json::to_value(projection).map_err(|e| fail("serialization", e.to_string()))?;
        report["timing"]["layers"] = value["layers"].take();
        report["timing"]["layer_projection"] = value;
    }
    gate = layer_prediction_gate(
        direct_report,
        emitted_report,
        inputs,
        &schedule.layers,
        schedule.profile.motion.minimum_layer_time_s,
    )?;
    Ok(gate)
}
/// Numeric agreement is reusable, but only the actual FS07 projection above is
/// authoritative in evaluation. Every checked row comes from the verified
/// schedule. Unknown/missing partition, attribution, row or timing stays Unknown.
pub fn layer_prediction_gate(
    direct: &Value,
    emitted: &Value,
    inputs: &FrozenInputs,
    checked_layers: &[crate::native_schedule::LayerTiming],
    minimum_layer_time_s: f64,
) -> Result<Gate, OptimizationFailure> {
    if !minimum_layer_time_s.is_finite() || minimum_layer_time_s < 0. {
        return Err(fail(
            "invalid_layer_policy",
            "Finite checked minimum-layer time required.",
        ));
    }
    let mut unknown = checked_layers.is_empty();
    let mut failed = false;
    let tolerances: Vec<PredictionTolerance> = inputs
        .scope
        .get("native_prediction_agreement")
        .map(|v| {
            serde_json::from_value(v.clone())
                .map_err(|e| fail("invalid_prediction_tolerance", e.to_string()))
        })
        .transpose()?
        .unwrap_or_default();
    let partition_known = [direct, emitted].iter().all(|r| {
        r["timing"]["layer_projection"]["partition_complete"] == true
            && r["timing"]["layer_projection"]["complete"] == true
            && r["timing"]["layers"]
                .as_array()
                .is_some_and(|a| a.len() == checked_layers.len())
    });
    unknown |= !partition_known;
    for (i, layer) in checked_layers.iter().enumerate() {
        let pointer = format!("/timing/layers/{i}/total_time_s");
        let Some(t) = tolerances.iter().find(|t| t.pointer == pointer) else {
            unknown = true;
            continue;
        };
        if !t.absolute.is_finite() || t.absolute < 0. || !t.relative.is_finite() || t.relative < 0.
        {
            return Err(fail(
                "invalid_prediction_tolerance",
                "Invalid predeclared layer tolerance.",
            ));
        }
        let dr = &direct["timing"]["layers"][i];
        let er = &emitted["timing"]["layers"][i];
        let provenance = [dr, er].iter().all(|r| {
            r["layer"].as_u64() == Some((i + 1) as u64)
                && r["top_z_mm"].as_f64() == Some(layer.top_z_mm)
                && r["minimum_time_required"].as_bool() == Some(layer.minimum_time_required)
                && r["minimum_layer_time_s"].as_f64() == Some(minimum_layer_time_s)
                && r["scheduled_motion_s"].as_f64() == Some(layer.nominal_motion_s)
                && r["scheduled_wait_s"].as_f64() == Some(layer.wait_s)
                && r["source_events"].as_array().is_some_and(|a| !a.is_empty())
        }) && dr["source_events"] == er["source_events"];
        if !partition_known || !provenance {
            unknown = true;
            continue;
        }
        let pair = (
            dr["total_time_s"].as_f64(),
            er["total_time_s"].as_f64(),
            dr["modeled_lower_bound_s"].as_f64(),
            er["modeled_lower_bound_s"].as_f64(),
        );
        match pair {
            (Some(a), Some(b), Some(da), Some(eb))
                if [a, b, da, eb].iter().all(|v| v.is_finite() && *v >= 0.) =>
            {
                let scheduled = layer.nominal_motion_s + layer.wait_s;
                let agrees = |x: f64, y: f64| {
                    let allowance = t.absolute + t.relative * x.abs().max(y.abs());
                    allowance.is_finite() && (x - y).abs() <= allowance
                };
                // Same frozen tolerance checks both FS09 routes and the actual
                // scheduled motion+wait sum. Never tune it after predictions.
                failed |= !scheduled.is_finite()
                    || !agrees(a, b)
                    || !agrees(a, scheduled)
                    || !agrees(b, scheduled);
                // FS07 already applies uncertainty to non-dwell motion only,
                // then adds exact G4 dwell with outward arithmetic. Final layer
                // is exempt only through its actual verified schedule flag.
                if layer.minimum_time_required
                    && (da < minimum_layer_time_s || eb < minimum_layer_time_s)
                {
                    failed = true;
                }
            }
            _ => unknown = true,
        }
    }
    Ok(Gate {
        name:"native_layer_timing_and_cooling".into(),
        state: if failed {GateState::Fail} else if unknown {GateState::Unknown} else {GateState::Pass},
        detail:"Every verified FS07 layer is compared at frozen tolerances using the shared complete FS09 chronology partition and exact calling-event provenance. Disagreement between the declared FS07/FS09 models is a hard Fail for model consistency; it is not a measured physical cooling violation. Minimum checks consume actual minimum_time_required and FS07 motion-uncertainty-plus-exact-dwell lower bounds. Missing/global unresolved timing (including actual Q2 macro/ACCEL_TO_DECEL state) remains Unknown; see each timing.layer_projection.issues/unresolved for located causes.".into(),
    })
}
