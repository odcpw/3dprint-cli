//! The actual FS09 adapter. No surrogate physics or evaluator stub is installed.
use super::{search::*, *};
use crate::{
    deposition::{Event, ObservedCommandPlan},
    sim_engine::{
        direct::{self, DirectOptions},
        process::MotionMachine,
        run::SimOptions,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Instant};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelMetric {
    pub name: String,
    pub unit: String,
    pub pointer: String,
    /// Caller-declared discrepancy bounds are frozen before search. None means
    /// unknown, not a fabricated confidence interval around a point prediction.
    pub absolute_error: Option<f64>,
    pub evidence_sha256: Option<String>,
    pub required: bool,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationMode {
    CommandAccounting,
    Coupled,
}

pub struct Simulator {
    baseline: ObservedCommandPlan,
    inputs_sha256: String,
    options: SimOptions,
    direct: DirectOptions,
    machine: MotionMachine,
    mode: EvaluationMode,
    model_metrics: Vec<ModelMetric>,
}
// Hash just the semantic barrier, not its source-hash-derived ID. Duration
// assumptions may transfer ONLY across a unique unchanged barrier; changes to
// heater/tool/condition/timing or ambiguity refuse the transfer.
fn barrier_key(e: &Event) -> Result<String, OptimizationFailure> {
    hash(&(&e.kind, &e.timing, &e.raw_command, &e.tool))
}
impl Simulator {
    pub fn new(
        baseline: &ObservedCommandPlan,
        inputs: &FrozenInputs,
        mut options: SimOptions,
        direct: DirectOptions,
        machine: MotionMachine,
        mode: EvaluationMode,
        model_metrics: Vec<ModelMetric>,
    ) -> Result<Self, OptimizationFailure> {
        baseline.validate(&baseline.options.limits)?;
        if options.calibration.is_some()
            || options.printer_state.is_some()
            || options.region.is_some()
        {
            return Err(fail(
                "mutable_model_input",
                "Load/freeze calibration and initial conditions first; cropped simulation cannot rank full plans.",
            ));
        }
        if machine.macro_seconds.len() != 0 {
            return Err(fail(
                "unbound_duration",
                "Macro-wide duration defaults are not exact event evidence.",
            ));
        }
        for m in &model_metrics {
            if m.name.is_empty()
                || m.pointer.is_empty()
                || m.absolute_error.is_some_and(|v| !v.is_finite() || v < 0.)
                || m.evidence_sha256
                    .as_ref()
                    .is_some_and(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(fail(
                    "invalid_metric",
                    "Metrics need finite nonnegative discrepancy bounds and exact evidence identity.",
                ));
            }
        }
        options.model = None;
        options.model_value = Some(inputs.model.clone());
        options.context = inputs.scope.clone();
        Ok(Self {
            baseline: baseline.clone(),
            inputs_sha256: inputs.sha256().into(),
            options,
            direct,
            machine,
            mode,
            model_metrics,
        })
    }
    fn direct_for(&self, p: &ObservedCommandPlan) -> Result<DirectOptions, OptimizationFailure> {
        let mut result = self.direct.clone();
        if result.durations.is_empty() {
            result.duration_plan_sha256 = None;
            return Ok(result);
        }
        if self.direct.duration_plan_sha256.as_deref() != Some(self.baseline.sha256.as_str()) {
            return Err(fail(
                "duration_identity",
                "Original duration assumptions are not bound to this baseline.",
            ));
        }
        result.durations.clear();
        result.duration_plan_sha256 = Some(p.sha256.clone());
        for (id, resolution) in &self.direct.durations {
            let original = self
                .baseline
                .events
                .iter()
                .find(|e| &e.id == id)
                .ok_or_else(|| fail("duration_identity", "Duration event absent from baseline."))?;
            let original_hash = crate::manufacturing::canonical_hash(original)
                .map_err(|e| fail("duration_identity", e.message))?;
            if original_hash != resolution.event_sha256 {
                return Err(fail(
                    "duration_identity",
                    "Original duration evidence is stale.",
                ));
            }
            let key = barrier_key(original)?;
            if self
                .baseline
                .events
                .iter()
                .filter(|e| barrier_key(e).ok().as_ref() == Some(&key))
                .count()
                != 1
            {
                return Err(fail(
                    "duration_identity",
                    "Ambiguous baseline barrier cannot transfer duration evidence.",
                ));
            }
            let matching: Vec<_> = p
                .events
                .iter()
                .filter(|e| barrier_key(e).ok().as_ref() == Some(&key))
                .collect();
            if matching.len() != 1 {
                return Err(fail(
                    "duration_identity",
                    "Changed/ambiguous barrier cannot inherit duration evidence.",
                ));
            }
            let e = matching[0];
            let mut mapped = resolution.clone();
            mapped.event_sha256 = crate::manufacturing::canonical_hash(e)
                .map_err(|x| fail("duration_identity", x.message))?;
            result.durations.insert(e.id.clone(), mapped);
        }
        Ok(result)
    }
    fn run(
        &self,
        p: &ObservedCommandPlan,
        inputs: &FrozenInputs,
        deadline: Instant,
    ) -> Result<Evaluation, OptimizationFailure> {
        if inputs.sha256() != self.inputs_sha256 {
            return Err(fail(
                "model_changed",
                "Simulator is bound to another frozen model/target/scope.",
            ));
        }
        if Instant::now() >= deadline {
            return Err(fail(
                "timeout",
                "Deadline reached before simulator admission.",
            ));
        }
        let direct = self.direct_for(p)?;
        let prepared = direct::prepare_observed(p, &direct).map_err(|e| fail(e.code, e.message))?;
        let time =
            direct::time_prepared(&prepared, &self.machine).map_err(|e| fail(e.code, e.message))?;
        let mut unknown = prepared
            .issues()
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>();
        if !time.complete {
            unknown.push(
                "Total print duration unknown; unresolved waits remain in the report.".into(),
            );
        }
        let mut deposited = 0.;
        let mut peak = 0f64;
        let mut accounting_known = true;
        for e in &p.events {
            if matches!(
                e.kind,
                crate::deposition::EventKind::Motion
                    | crate::deposition::EventKind::Extruder { .. }
            ) {
                if let Some(v) = e.volumes.deposited_command_mm3 {
                    deposited += v;
                } else {
                    accounting_known = false;
                }
            }
            for s in &e.spans {
                if let Some(v) = s.volumes.deposited_command_mm3.filter(|v| *v > 0.) {
                    let length = s
                        .start
                        .0
                        .iter()
                        .zip(s.end.0)
                        .map(|(a, b)| (a - b).powi(2))
                        .sum::<f64>()
                        .sqrt();
                    if let Some(feed) = e.feed_mm_s.filter(|_| length > 0.) {
                        peak = peak.max(v * feed / length);
                    } else {
                        accounting_known = false;
                    }
                }
            }
        }
        let command_metric = |name: &str, unit: &str, basis: &str, value: f64, eligible: bool| {
            Metric{name:name.into(),unit:unit.into(),basis:basis.into(),interval:value.is_finite().then_some(Interval::point(value)),evidence:MetricEvidence::CommandModel,eligible:eligible&&value.is_finite(),reason:"Command accounting / existing bounded motion model, not measured physical performance.".into()}
        };
        let mut soft = vec![
            command_metric(
                "command_time_s",
                "s",
                "FS09 TimedStepper complete ordered command duration",
                time.known_time_s,
                time.complete,
            ),
            command_metric(
                "commanded_material_mm3",
                "mm3",
                "positive deposited-command volume; no delivered-volume claim",
                deposited,
                accounting_known,
            ),
            command_metric(
                "peak_commanded_flow_mm3_s",
                "mm3/s",
                "commanded deposited volume divided by nominal span/feed time",
                peak,
                accounting_known,
            ),
        ];
        let mut hard=vec![Gate{name:"parsed_command_accounting".into(),state:GateState::Pass,detail:"FS09 interpreted the exact observed plan; search separately repeats final-byte process gates.".into()},
            Gate{name:"feature_mapping".into(),state:if p.coverage.unresolved.is_empty(){GateState::Pass}else{GateState::Unknown},detail:format!("{} unresolved feature mappings",p.coverage.unresolved.len())}];
        let mut evidence = json!({"adapter":"FS09 direct::prepare_observed + time_prepared","prepared_sha256":prepared.sha256(),"identity":prepared.identity(),"accounting":prepared.accounting(),"timing":{"known_time_s":time.known_time_s,"unresolved":time.unresolved},"scope":"software command constraints only; physical acceptance remains unknown"});
        let report = match self.mode {
            EvaluationMode::CommandAccounting => None,
            EvaluationMode::Coupled => {
                if Instant::now() >= deadline {
                    return Err(fail(
                        "timeout",
                        "Deadline reached before coupled simulation.",
                    ));
                }
                Some(
                    direct::simulate_observed(p, &self.options, &direct)
                        .map_err(|e| fail(e.code, e.message))?
                        .report,
                )
            }
        };
        for m in &self.model_metrics {
            let value = report
                .as_ref()
                .and_then(|r| r.pointer(&m.pointer))
                .and_then(Value::as_f64);
            if value.is_some_and(|v| !v.is_finite()) {
                return Err(fail(
                    "nonfinite_prediction",
                    format!("{} is nonfinite", m.name),
                ));
            }
            let scope_ok = report
                .as_ref()
                .is_some_and(|r| r["optimizer_eligibility"]["eligible"] == true);
            let interval = value
                .zip(m.absolute_error)
                .filter(|_| m.evidence_sha256.is_some())
                .map(|(v, e)| Interval {
                    lower: v - e,
                    upper: v + e,
                });
            let eligible = scope_ok && interval.is_some();
            if !eligible {
                unknown.push(format!(
                    "{} lacks final calibration/scope or frozen discrepancy evidence",
                    m.name
                ));
            }
            if m.required {
                hard.push(Gate{name:format!("model_scope:{}",m.name),state:if eligible{GateState::Pass}else{GateState::Unknown},detail:"Final FS09 scope and discrepancy evidence required; a maturity string is insufficient.".into()});
            }
            soft.push(Metric {
                name: m.name.clone(),
                unit: m.unit.clone(),
                basis: format!("FS09:{}; discrepancy={:?}", m.pointer, m.evidence_sha256),
                interval,
                evidence: if eligible {
                    MetricEvidence::CalibratedInScope
                } else {
                    MetricEvidence::UnqualifiedModel
                },
                eligible,
                reason: if eligible {
                    "Final FS09 scope admitted, explicit discrepancy interval; still a prediction."
                } else {
                    "Unknown or unqualified physical prediction; cannot rank or promote."
                }
                .into(),
            });
        }
        if let Some(report) = report {
            evidence["simulation"] = report;
        }
        Ok(Evaluation {
            inputs_sha256: inputs.sha256().into(),
            gcode_sha256: p.source_sha256.clone(),
            hard,
            soft,
            unknown,
            evidence,
        })
    }
}
impl Evaluator for Simulator {
    fn identity(&self) -> Result<String, OptimizationFailure> {
        let o = &self.options;
        let mut files = BTreeMap::new();
        if matches!(self.mode, EvaluationMode::Coupled) {
            let path = o
                .thresholds
                .clone()
                .unwrap_or_else(|| o.root.join("profiles/thresholds-default.toml"));
            files.insert(
                path.clone(),
                crate::evidence::digest(&path)
                    .map_err(|e| fail("model_input_unavailable", e.to_string()))?,
            );
        }
        hash(
            &json!({"implementation":crate::sim_engine::run::implementation_signature(),"baseline":self.baseline.sha256,
            "inputs":self.inputs_sha256,"mode":self.mode,"direct":self.direct,"metrics":self.model_metrics,
            "options":{"model":o.model_value,"context":o.context,"features":o.features,"loads":o.loads,"ambient":o.ambient_c,"element":o.element_mm,"raster":o.raster_mm,"max_elements":o.max_elements,"max_lines":o.max_lines,"dynamics":o.dynamics,"allow_partial_parse":o.allow_partial_parse,"thermal":o.thermal,"files":files},
            "motion":{"corner":self.machine.square_corner_velocity_mm_s,"accel":self.machine.default_accel_mm_s2,"max_accel":self.machine.max_accel_mm_s2,"max_velocity":self.machine.max_velocity_mm_s,"cruise":self.machine.minimum_cruise_ratio}}),
        )
    }
    fn evaluate(
        &mut self,
        p: &ObservedCommandPlan,
        inputs: &FrozenInputs,
        _tier: Tier,
        deadline: Instant,
    ) -> EvaluationOutcome {
        // Current screen and confirmation deliberately execute the SAME real
        // adapter. No cheap-tier error model is invented or used for pruning.
        match self.run(p, inputs, deadline) {
            Ok(result) => EvaluationOutcome::Complete { result },
            Err(error) if error.code == "timeout" => EvaluationOutcome::Timeout { retained: None },
            Err(error) => EvaluationOutcome::Failed { error },
        }
    }
}
