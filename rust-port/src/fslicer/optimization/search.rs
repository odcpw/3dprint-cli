use super::{
    OptimizationFailure,
    donor::{self, EditPolicy, EditedPlan, ProcessEdit},
    fail, hash,
};
use crate::deposition::{self, ObservedCommandPlan};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// Bytes, rather than mutable paths, freeze the desired target, physical model,
/// model scope and settings for the complete search. Private fields prevent a
/// candidate from replacing the target to make its score look better.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrozenInputs {
    sha256: String,
    target_sha256: String,
    target_bytes: Vec<u8>,
    target_bytes_sha256: String,
    model_sha256: String,
    scope_sha256: String,
    pub(crate) model: Value,
    pub(crate) scope: Value,
    native_package_sha256: Option<String>,
}
impl FrozenInputs {
    pub fn new(
        target_bytes: &[u8],
        model: Value,
        scope: Value,
        native_package_sha256: Option<String>,
    ) -> Result<Self, OptimizationFailure> {
        if target_bytes.is_empty()
            || !model.is_object()
            || !scope.is_object()
            || native_package_sha256
                .as_ref()
                .is_some_and(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(fail(
                "invalid_identity",
                "Target bytes, model/scope objects and valid optional package SHA are required.",
            ));
        }
        let mut f = Self {
            sha256: String::new(),
            target_sha256: crate::evidence::digest_bytes(target_bytes),
            target_bytes: target_bytes.to_vec(),
            target_bytes_sha256: crate::evidence::digest_bytes(target_bytes),
            model_sha256: hash(&model)?,
            scope_sha256: hash(&scope)?,
            model,
            scope,
            native_package_sha256,
        };
        f.sha256 = f.content_hash()?;
        Ok(f)
    }
    pub fn from_native(
        frozen: &crate::manufacturing::FrozenPlan,
        model: Value,
        scope: Value,
        package_sha256: Option<String>,
    ) -> Result<Self, OptimizationFailure> {
        frozen.verify().map_err(|e| fail(&e.code, e.message))?;
        let target = serde_json::to_vec(&frozen.request().declaration().finished_target)
            .map_err(|e| fail("invalid_identity", e.to_string()))?;
        let mut value = Self::new(&target, model, scope, package_sha256)?;
        value.target_sha256 = frozen.plan().target_sha256().into();
        value.sha256 = value.content_hash()?;
        Ok(value)
    }
    fn content_hash(&self) -> Result<String, OptimizationFailure> {
        hash(&(
            &self.target_sha256,
            &self.target_bytes_sha256,
            &self.model_sha256,
            &self.scope_sha256,
            &self.native_package_sha256,
        ))
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    pub fn target_sha256(&self) -> &str {
        &self.target_sha256
    }
    pub fn target_bytes(&self) -> &[u8] {
        &self.target_bytes
    }
    pub fn model_sha256(&self) -> &str {
        &self.model_sha256
    }
    pub(crate) fn validate(&self) -> Result<(), OptimizationFailure> {
        if crate::evidence::digest_bytes(&self.target_bytes) != self.target_bytes_sha256
            || hash(&self.model)? != self.model_sha256
            || hash(&self.scope)? != self.scope_sha256
            || self.content_hash()? != self.sha256
        {
            Err(fail(
                "frozen_input_changed",
                "Target/model/scope identity changed.",
            ))
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Interval {
    pub lower: f64,
    pub upper: f64,
}
impl Interval {
    pub fn point(v: f64) -> Self {
        Self { lower: v, upper: v }
    }
    fn valid(&self) -> bool {
        self.lower.is_finite() && self.upper.is_finite() && self.lower <= self.upper
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricEvidence {
    CommandModel,
    CalibratedInScope,
    UnqualifiedModel,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metric {
    pub name: String,
    pub unit: String,
    pub basis: String,
    pub interval: Option<Interval>,
    pub evidence: MetricEvidence,
    /// Final post-scope eligibility, not an earlier model maturity label.
    pub eligible: bool,
    pub reason: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateState {
    Pass,
    Fail,
    Unknown,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gate {
    pub name: String,
    pub state: GateState,
    pub detail: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evaluation {
    pub inputs_sha256: String,
    pub gcode_sha256: String,
    pub hard: Vec<Gate>,
    pub soft: Vec<Metric>,
    pub unknown: Vec<String>,
    /// Complete original model report retained, including ineligible predictions.
    pub evidence: Value,
}
impl Evaluation {
    pub fn feasible(&self) -> bool {
        !self.hard.is_empty() && self.hard.iter().all(|g| g.state == GateState::Pass)
    }
    fn validate(
        &self,
        inputs: &FrozenInputs,
        plan: &ObservedCommandPlan,
        objectives: &[String],
    ) -> Result<(), OptimizationFailure> {
        if self.inputs_sha256 != inputs.sha256 || self.gcode_sha256 != plan.source_sha256 {
            return Err(fail(
                "evaluation_identity",
                "Evaluator returned different input or final-byte identities.",
            ));
        }
        let mut keys = BTreeSet::new();
        for m in &self.soft {
            if !keys.insert(&m.name)
                || m.interval.as_ref().is_some_and(|i| !i.valid())
                || (m.eligible
                    && (m.interval.is_none() || m.evidence == MetricEvidence::UnqualifiedModel))
            {
                return Err(fail(
                    "invalid_prediction",
                    "Duplicate/nonfinite metric or unsupported eligibility.",
                ));
            }
        }
        if objectives.iter().any(|n| !keys.contains(n)) {
            return Err(fail(
                "missing_objective",
                "Evaluator omitted a requested objective; unknowns must be explicit.",
            ));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Screen,
    Confirm,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EvaluationOutcome {
    Complete {
        result: Evaluation,
    },
    Failed {
        error: OptimizationFailure,
    },
    Timeout {
        retained: Option<Evaluation>,
    },
    Cancelled,
    /// Payload exhausted retention. The disposition/count and exact serialized
    /// payload digest survive; this summary cannot establish feasibility.
    Summarized {
        summary: OutcomeSummary,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Complete,
    Failed,
    Timeout,
    Cancelled,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutcomeSummary {
    pub disposition: Disposition,
    pub serialized_bytes: usize,
    pub sha256: String,
    pub reason: String,
}
/// One call is one case x scenario x resolution evaluation. Implementations must
/// expose additional scenarios as separate calls, not hide them in this count.
/// Deadline is cooperative; search also retains late returns as Timeout. The
/// simulator adapter bounds elements/events and documents its nonpreemptive call.
pub trait Evaluator {
    fn identity(&self) -> Result<String, OptimizationFailure>;
    fn evaluate(
        &mut self,
        plan: &ObservedCommandPlan,
        inputs: &FrozenInputs,
        tier: Tier,
        deadline: Instant,
    ) -> EvaluationOutcome;
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchBudget {
    pub max_candidates: usize,
    pub screen_evaluations: usize,
    pub confirmation_evaluations: usize,
    /// Bounds the complete serialized result plus reserved search-owned staging
    /// (candidate/reimport and index buffers). Evaluator internal workspace has
    /// its own engine resource limits; this is not an allocator/RSS limit.
    pub max_retained_bytes: usize,
    pub max_elapsed_ms: u64,
    pub per_evaluation_ms: u64,
    pub max_tradeoffs: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchRequest {
    pub baseline: ObservedCommandPlan,
    pub inputs: FrozenInputs,
    pub policy: EditPolicy,
    /// Ordered coordinate alternatives. Baseline is always ordinal zero. No
    /// randomized exploration or undeclared Cartesian expansion is performed.
    pub alternatives: Vec<Vec<ProcessEdit>>,
    /// All objectives minimized; units/basis must match for interval dominance.
    pub objectives: Vec<String>,
    pub budget: SearchBudget,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Trial {
    pub ordinal: usize,
    pub candidate: usize,
    pub tier: Tier,
    pub outcome: EvaluationOutcome,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateRecord {
    pub ordinal: usize,
    pub edits: Vec<ProcessEdit>,
    pub plan: Option<EditedPlan>,
    pub rejection: Option<OptimizationFailure>,
    pub duplicate_of: Option<usize>,
    pub confirmed_feasible: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchReport {
    pub schema: String,
    pub search_sha256: String,
    pub inputs: FrozenInputs,
    pub candidates: Vec<CandidateRecord>,
    pub trials: Vec<Trial>,
    pub proposed_denominator: usize,
    pub evaluation_denominator: usize,
    pub tradeoffs: Vec<usize>,
    pub stop_reason: String,
    pub feasibility_scope: String,
    pub time_budget_scope: String,
    pub physical_superiority_claimed: bool,
    pub dispatch_authorized: bool,
    pub retention: RetentionAccounting,
}
/// Exact final wire size and the separately reserved staging allowance. Neither
/// fields nor evidence are omitted from the final counting pass.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RetentionAccounting {
    pub result_serialized_bytes: usize,
    pub reserved_staging_bytes: usize,
    pub maximum_bytes: usize,
}
/// Conservative interval dominance only. Unknown, unqualified, mismatched or
/// overlapping objectives cannot establish a strict ordering.
pub fn interval_dominates(a: &Evaluation, b: &Evaluation, objectives: &[String]) -> bool {
    if objectives.is_empty() || a.inputs_sha256 != b.inputs_sha256 {
        return false;
    }
    let mut strict = false;
    for n in objectives {
        let (Some(x), Some(y)) = (
            a.soft.iter().find(|m| &m.name == n),
            b.soft.iter().find(|m| &m.name == n),
        ) else {
            return false;
        };
        if !x.eligible
            || !y.eligible
            || x.evidence == MetricEvidence::UnqualifiedModel
            || y.evidence == MetricEvidence::UnqualifiedModel
            || x.unit != y.unit
            || x.basis != y.basis
        {
            return false;
        }
        let (Some(ix), Some(iy)) = (x.interval, y.interval) else {
            return false;
        };
        if !ix.valid() || !iy.valid() || ix.upper > iy.lower {
            return false;
        }
        strict |= ix.upper < iy.lower;
    }
    strict
}
fn checked_evaluate<E: Evaluator>(
    request: &SearchRequest,
    evaluator: &mut E,
    identity: &str,
    plan: &ObservedCommandPlan,
    tier: Tier,
    deadline: Instant,
) -> EvaluationOutcome {
    let result = (|| {
        request.inputs.validate()?;
        if evaluator.identity()? != identity {
            return Err(fail(
                "evaluator_changed",
                "Frozen evaluator implementation/settings changed during search.",
            ));
        }
        // Reparse exact final bytes and repeat all independent process gates for
        // every tier. Even a malicious adapter cannot hand us an IR-only winner.
        let reopened = deposition::import_reader(plan.source_text.as_bytes(), &plan.options)?
            .with_features(plan.features.clone())?;
        if reopened != *plan {
            return Err(fail(
                "final_bytes_changed",
                "Reparsed final bytes differ from candidate plan.",
            ));
        }
        donor::process_gate(&reopened, &request.policy)?;
        Ok(reopened)
    })();
    let reopened = match result {
        Ok(p) => p,
        Err(error) => return EvaluationOutcome::Failed { error },
    };
    let outcome = evaluator.evaluate(&reopened, &request.inputs, tier, deadline);
    if evaluator.identity().ok().as_deref() != Some(identity) {
        return EvaluationOutcome::Failed {
            error: fail(
                "evaluator_changed",
                "Evaluator changed its inputs during evaluation.",
            ),
        };
    }
    match outcome {
        EvaluationOutcome::Complete { result } => {
            if let Err(error) = result.validate(&request.inputs, &reopened, &request.objectives) {
                return EvaluationOutcome::Failed { error };
            }
            if Instant::now() > deadline {
                EvaluationOutcome::Timeout {
                    retained: Some(result),
                }
            } else {
                EvaluationOutcome::Complete { result }
            }
        }
        other => other,
    }
}
fn confirmed(report: &SearchReport, id: usize) -> Option<&Evaluation> {
    report.trials.iter().rev().find_map(|t| {
        if t.candidate == id && t.tier == Tier::Confirm {
            if let EvaluationOutcome::Complete { result } = &t.outcome {
                Some(result)
            } else {
                None
            }
        } else {
            None
        }
    })
}

pub(crate) const SUMMARY_RESERVE: usize = 1024;

/// Every requested candidate and every possible evaluation receives space for a
/// bounded summary before any full payload is retained. No silent truncation.
pub(crate) fn add(a: usize, b: usize) -> Result<usize, OptimizationFailure> {
    a.checked_add(b)
        .ok_or_else(|| fail("retention_budget", "Retention size overflow."))
}
pub(crate) fn mul(a: usize, b: usize) -> Result<usize, OptimizationFailure> {
    a.checked_mul(b)
        .ok_or_else(|| fail("retention_budget", "Retention size overflow."))
}
pub(crate) fn size(value: &impl Serialize) -> Result<usize, OptimizationFailure> {
    super::serialized_size(value, usize::MAX)
}
pub(crate) fn deadline(
    now: Instant,
    milliseconds: u64,
    end: Instant,
) -> Result<Instant, OptimizationFailure> {
    now.checked_add(Duration::from_millis(milliseconds))
        .map(|v| v.min(end))
        .ok_or_else(|| fail("invalid_budget", "Per-evaluation deadline overflow."))
}
pub(crate) fn validate_budget(b: &SearchBudget, count: usize) -> Result<(), OptimizationFailure> {
    if count == 0
        || count > b.max_candidates
        || b.confirmation_evaluations < 2
        || b.max_tradeoffs == 0
        || b.max_elapsed_ms == 0
        || b.per_evaluation_ms == 0
    {
        return Err(fail(
            "invalid_budget",
            "Positive bounded candidate counts and baseline plus final confirmation slots required.",
        ));
    }
    let now = Instant::now();
    let end = now
        .checked_add(Duration::from_millis(b.max_elapsed_ms))
        .ok_or_else(|| fail("invalid_budget", "Search deadline overflow."))?;
    deadline(now, b.per_evaluation_ms, end)?;
    Ok(())
}
pub(crate) fn maximum_trials(b: &SearchBudget, count: usize) -> Result<usize, OptimizationFailure> {
    add(
        b.screen_evaluations.min(count.saturating_sub(1)),
        b.confirmation_evaluations.min(count),
    )
}
/// Streaming digest: a failed evaluator cannot force a second giant allocation
/// just to preserve the disposition and identity of its rejected payload.
pub(crate) fn digest_serialized(
    value: &impl Serialize,
) -> Result<(usize, String), OptimizationFailure> {
    use sha2::{Digest, Sha256};
    struct Writer {
        count: usize,
        hash: Sha256,
    }
    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.count = self
                .count
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("size overflow"))?;
            self.hash.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Writer {
        count: 0,
        hash: Sha256::new(),
    };
    serde_json::to_writer(&mut writer, value).map_err(|e| fail("serialization", e.to_string()))?;
    Ok((
        writer.count,
        crate::evidence::hex_lower(&writer.hash.finalize()),
    ))
}
pub(crate) fn summarize(
    outcome: &EvaluationOutcome,
) -> Result<OutcomeSummary, OptimizationFailure> {
    let disposition = match outcome {
        EvaluationOutcome::Complete { .. } => Disposition::Complete,
        EvaluationOutcome::Failed { .. } => Disposition::Failed,
        EvaluationOutcome::Timeout { .. } => Disposition::Timeout,
        EvaluationOutcome::Cancelled => Disposition::Cancelled,
        EvaluationOutcome::Summarized { summary } => return Ok(summary.clone()),
    };
    let (serialized_bytes, sha256) = digest_serialized(outcome)?;
    Ok(OutcomeSummary {
        disposition,
        serialized_bytes,
        sha256,
        reason: "retention_budget: original payload not retained; summary is ineligible".into(),
    })
}
pub(crate) fn bounded_failure(
    error: OptimizationFailure,
) -> Result<OptimizationFailure, OptimizationFailure> {
    if size(&error)? <= SUMMARY_RESERVE {
        return Ok(error);
    }
    let (bytes, sha) = digest_serialized(&error)?;
    Ok(fail(
        "failure_payload_exceeds_budget",
        format!("Original failure: {bytes} serialized bytes, SHA256 {sha}."),
    ))
}
/// Retain full evidence if possible, otherwise retain the complete decision
/// fields with a digest of omitted evidence. If decision fields do not fit,
/// preserve only the original disposition. Summaries never become winners.
pub(crate) fn fit_outcome(
    mut outcome: EvaluationOutcome,
    allowance: usize,
) -> Result<EvaluationOutcome, OptimizationFailure> {
    if size(&outcome)? <= allowance {
        return Ok(outcome);
    }
    let summary = summarize(&outcome)?;
    let result = match &mut outcome {
        EvaluationOutcome::Complete { result } => Some(result),
        EvaluationOutcome::Timeout {
            retained: Some(result),
        } => Some(result),
        _ => None,
    };
    if let Some(result) = result {
        let (bytes, sha) = digest_serialized(&result.evidence)?;
        result.evidence = serde_json::json!({"retention":"evidence_digest_only", "serialized_bytes":bytes,"sha256":sha});
        // Decision fields were already checked; compacting evidence does not
        // alter gates, intervals, final-byte identity or scope eligibility.
        if size(&outcome)? <= allowance {
            return Ok(outcome);
        }
    }
    let compact = EvaluationOutcome::Summarized { summary };
    super::serialized_size(&compact, allowance)?;
    Ok(compact)
}
fn screened(report: &SearchReport, id: usize) -> Option<&Evaluation> {
    report.trials.iter().find_map(|t| match &t.outcome {
        EvaluationOutcome::Complete { result } if t.candidate == id && t.tier == Tier::Screen => {
            Some(result)
        }
        _ => None,
    })
}
fn finish_accounting(report: &mut SearchReport) -> Result<(), OptimizationFailure> {
    // Decimal length of this very counter can change the serialized length.
    for _ in 0..8 {
        let bytes = size(report)?;
        if report.retention.result_serialized_bytes == bytes {
            if add(bytes, report.retention.reserved_staging_bytes)? > report.retention.maximum_bytes
            {
                return Err(fail(
                    "retention_budget",
                    "Complete report and staging exceed retention cap.",
                ));
            }
            return Ok(());
        }
        report.retention.result_serialized_bytes = bytes;
    }
    Err(fail(
        "retention_budget",
        "Serialized accounting failed to converge.",
    ))
}

pub fn search<E: Evaluator>(
    request: &SearchRequest,
    evaluator: &mut E,
    cancel: &AtomicBool,
) -> Result<SearchReport, OptimizationFailure> {
    let b = &request.budget;
    let count = add(request.alternatives.len(), 1)?;
    validate_budget(b, count)?;
    if request.objectives.is_empty()
        || request.objectives.iter().collect::<BTreeSet<_>>().len() != request.objectives.len()
    {
        return Err(fail(
            "invalid_budget",
            "Distinct nonempty objectives required.",
        ));
    }
    let trials = maximum_trials(b, count)?;
    // Count before cloning frozen targets or candidate edits. Even cancelled
    // requests must fit a complete denominator record. All arithmetic checked.
    let fixed = add(
        add(size(&request.inputs)?, size(&request.alternatives)?)?,
        add(8192, mul(add(count, trials)?, SUMMARY_RESERVE)?)?,
    )?;
    // At most one edited plan and one exact final reimport coexist. Additional
    // line/event text caused by bounded serialized numeric setters is reserved.
    let staging = add(
        add(
            mul(size(&request.baseline)?, 3)?,
            mul(
                add(size(&request.inputs)?, size(&request.alternatives)?)?,
                3,
            )?,
        )?,
        add(
            mul(request.policy.max_edits, 4096)?,
            mul(count, 4 * std::mem::size_of::<usize>())?,
        )?,
    )?;
    let minimum = add(fixed, staging)?;
    if minimum > b.max_retained_bytes {
        return Err(fail(
            "retention_budget",
            format!(
                "Requested {count} candidate / {trials} possible evaluation summaries and staging require at least {minimum} bytes; cap is {}.",
                b.max_retained_bytes
            ),
        ));
    }
    request.inputs.validate()?;
    request.policy.validate()?;
    request
        .baseline
        .validate(&request.baseline.options.limits)?;
    let evaluator_identity = evaluator.identity()?;
    // Use already validated immutable input hashes; do not clone the entire
    // source/target into a canonical JSON value just to name the search.
    let search_sha256 = hash(&(
        &request.baseline.sha256,
        request.inputs.sha256(),
        &request.policy,
        &request.alternatives,
        &request.objectives,
        b,
        &evaluator_identity,
    ))?;
    let start = Instant::now();
    let end = start
        .checked_add(Duration::from_millis(b.max_elapsed_ms))
        .ok_or_else(|| fail("invalid_budget", "Search deadline overflow."))?;
    let mut out = SearchReport {
        schema:"3dp/optimization/2".into(),search_sha256,inputs:request.inputs.clone(),
        candidates:Vec::with_capacity(count),trials:Vec::with_capacity(trials),
        proposed_denominator:count,evaluation_denominator:0,tradeoffs:vec![],stop_reason:"complete".into(),
        time_budget_scope:"Cooperative deadlines; late nonpreemptive calls are Timeout. Engine workspace is bounded separately from serialized search retention.".into(),
        feasibility_scope:"donor_process_only: final command bounds and unchanged donor geometry/order/volume; finished-target geometry and physical acceptance are not established".into(),
        physical_superiority_claimed:false,dispatch_authorized:false,
        retention:RetentionAccounting { result_serialized_bytes:0,reserved_staging_bytes:staging,maximum_bytes:b.max_retained_bytes },
    };
    // Install every minimal row first, so later choices cannot consume its space.
    for i in 0..count {
        out.candidates.push(CandidateRecord {
            ordinal: i,
            edits: if i == 0 {
                vec![]
            } else {
                request.alternatives[i - 1].clone()
            },
            plan: None,
            rejection: None,
            duplicate_of: None,
            confirmed_feasible: false,
        });
    }
    // Reserve all possible outcome summaries and metadata, the complete result's
    // changing counters/tradeoff list, and one transient owned outcome. Final
    // results get compacted rather than losing an evaluation denominator.
    let tail = add(mul(trials, SUMMARY_RESERVE)?, add(mul(count, 24)?, 1024)?)?;
    let retained_limit = b.max_retained_bytes - staging;
    for i in 0..count {
        let failure = if cancel.load(Ordering::Relaxed) {
            Some(fail("cancelled", "Generation cancelled."))
        } else if Instant::now() >= end {
            Some(fail("time_budget", "Search elapsed budget exhausted."))
        } else {
            None
        };
        if let Some(error) = failure {
            out.stop_reason = error.code.clone();
            out.candidates[i].rejection = Some(error);
            continue;
        }
        // Conservatively reserve a complete plan before constructing one.
        let plan_reserve = add(
            size(&request.baseline)?,
            mul(out.candidates[i].edits.len(), 4096)?,
        )?;
        let future_rejections = mul(count - i, SUMMARY_RESERVE)?;
        let available =
            retained_limit.saturating_sub(add(add(size(&out)?, tail)?, future_rejections)?);
        if plan_reserve > available {
            out.candidates[i].rejection = Some(fail(
                "retention_budget",
                "No space for a full candidate plus every outcome summary.",
            ));
            out.stop_reason = "retention_budget".into();
            continue;
        }
        match donor::apply(&request.baseline, &out.candidates[i].edits, &request.policy) {
            Err(error) => out.candidates[i].rejection = Some(bounded_failure(error)?),
            Ok(plan) => {
                let duplicate = out.candidates[..i].iter().position(|c| {
                    c.plan
                        .as_ref()
                        .is_some_and(|p| p.plan.source_sha256 == plan.plan.source_sha256)
                });
                out.candidates[i].duplicate_of = duplicate;
                if duplicate.is_none() {
                    if size(&plan)? > available {
                        out.candidates[i].rejection = Some(fail(
                            "retention_budget",
                            "Final candidate exceeds reserved storage.",
                        ));
                        out.stop_reason = "retention_budget".into();
                    } else {
                        out.candidates[i].plan = Some(plan);
                    }
                }
            }
        }
    }
    let mut used_confirm = 0;
    let mut used_screen = 0;
    for i in 0..count {
        let tier = if i == 0 { Tier::Confirm } else { Tier::Screen };
        if out.candidates[i].plan.is_none()
            || (tier == Tier::Screen && used_screen >= b.screen_evaluations)
        {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            out.stop_reason = "cancelled".into();
            break;
        }
        if Instant::now() >= end {
            out.stop_reason = "time_budget".into();
            break;
        }
        if tier == Tier::Screen
            && end.saturating_duration_since(Instant::now())
                < Duration::from_millis(b.per_evaluation_ms.saturating_mul(2))
        {
            break;
        }
        let limit = deadline(Instant::now(), b.per_evaluation_ms, end)?;
        let outcome = checked_evaluate(
            request,
            evaluator,
            &evaluator_identity,
            &out.candidates[i].plan.as_ref().unwrap().plan,
            tier,
            limit,
        );
        if tier == Tier::Confirm {
            used_confirm += 1;
        } else {
            used_screen += 1;
        }
        push_trial(&mut out, i, tier, outcome, trials, retained_limit)?;
    }
    // Only small ordinal vectors are allocated. Screens remain borrowed in the
    // trial ledger; no complete report/evidence copies for ranking.
    let mut pending: Vec<usize> = (1..count)
        .filter(|i| out.candidates[*i].plan.is_some())
        .collect();
    pending.sort_by_key(|i| {
        let rank = screened(&out, *i).map_or(usize::MAX, |s| {
            (1..count)
                .filter(|j| {
                    *j != *i
                        && screened(&out, *j)
                            .is_some_and(|r| interval_dominates(r, s, &request.objectives))
                })
                .count()
        });
        (rank, *i)
    });
    for i in pending {
        if used_confirm >= b.confirmation_evaluations {
            out.stop_reason = "confirmation_budget".into();
            break;
        }
        if cancel.load(Ordering::Relaxed) {
            out.stop_reason = "cancelled".into();
            break;
        }
        if Instant::now() >= end {
            out.stop_reason = "time_budget".into();
            break;
        }
        let limit = deadline(Instant::now(), b.per_evaluation_ms, end)?;
        let outcome = checked_evaluate(
            request,
            evaluator,
            &evaluator_identity,
            &out.candidates[i].plan.as_ref().unwrap().plan,
            Tier::Confirm,
            limit,
        );
        push_trial(&mut out, i, Tier::Confirm, outcome, trials, retained_limit)?;
        used_confirm += 1;
    }
    if Instant::now() > end {
        out.stop_reason = "time_budget_after_nonpreemptive_evaluation".into();
    }
    out.evaluation_denominator = out.trials.len();
    for i in 0..count {
        out.candidates[i].confirmed_feasible = confirmed(&out, i).is_some_and(Evaluation::feasible);
    }
    out.tradeoffs.push(0);
    for i in 1..count {
        let Some(result) = confirmed(&out, i).filter(|r| r.feasible()) else {
            continue;
        };
        if (0..count).any(|j| {
            j != i
                && confirmed(&out, j).is_some_and(|r| {
                    r.feasible() && interval_dominates(r, result, &request.objectives)
                })
        }) {
            continue;
        }
        if out.tradeoffs.len() < b.max_tradeoffs {
            out.tradeoffs.push(i);
        }
    }
    finish_accounting(&mut out)?;
    Ok(out)
}
fn push_trial(
    out: &mut SearchReport,
    candidate: usize,
    tier: Tier,
    outcome: EvaluationOutcome,
    maximum_trials: usize,
    limit: usize,
) -> Result<(), OptimizationFailure> {
    let remaining = maximum_trials.saturating_sub(out.trials.len() + 1);
    let reserve = add(
        mul(remaining, SUMMARY_RESERVE)?,
        add(mul(out.candidates.len(), 24)?, 1024)?,
    )?;
    let allowance = limit.saturating_sub(add(size(out)?, reserve)?);
    // Divide slack with future confirmations so early screens cannot consume
    // every full decision slot. Only a bounded summary is guaranteed by preflight.
    let fair = allowance
        .saturating_sub(SUMMARY_RESERVE)
        .checked_div(remaining + 1)
        .unwrap_or(0)
        + SUMMARY_RESERVE;
    let outcome = fit_outcome(outcome, fair.min(allowance).saturating_sub(128))?;
    out.trials.push(Trial {
        ordinal: out.trials.len(),
        candidate,
        tier,
        outcome,
    });
    Ok(())
}
