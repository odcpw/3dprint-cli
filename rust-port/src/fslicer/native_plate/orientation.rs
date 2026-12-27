//! Bounded evaluation of declared poses of ONE complete plate instance.
//! Cost order describes completed software products, never print eligibility.
use super::{FrozenPlate, compose_plate, freeze_plate, verify_plate};
use crate::{lowering, manufacturing as m, native_placement, native_slice as n, planar as p};
use serde::Serialize;

// Reserve every diagnostic before evaluation. Filling these buffers also works
// after the cooperative deadline/cancellation fires; no post-stop allocation or
// new budget is needed to account for the remaining declared alternatives.
const CODE_BYTES: usize = 256;
const MESSAGE_BYTES: usize = 2048;

#[derive(Debug, Serialize)]
pub struct OrientationFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub code_truncated: bool,
    pub message_truncated: bool,
}
impl OrientationFailure {
    fn reserved() -> Self {
        Self {
            code: String::with_capacity(CODE_BYTES),
            message: String::with_capacity(MESSAGE_BYTES),
            exit_code: 0,
            code_truncated: false,
            message_truncated: false,
        }
    }
    fn set(&mut self, code: &str, message: &str, exit_code: i32) {
        fn copy(out: &mut String, input: &str, maximum: usize) -> bool {
            let mut end = input.len().min(maximum);
            while !input.is_char_boundary(end) {
                end -= 1;
            }
            out.clear();
            out.push_str(&input[..end]);
            end != input.len()
        }
        self.code_truncated = copy(&mut self.code, code, CODE_BYTES);
        self.message_truncated = copy(&mut self.message, message, MESSAGE_BYTES);
        self.exit_code = exit_code;
    }
    fn native(&mut self, error: &n::NativeFailure) {
        self.set(&error.code, &error.message, error.exit_code);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrientationState {
    /// Not executed because the shared input or cumulative allowance failed.
    NotAttempted,
    /// Evaluation stopped without a decision about this pose.
    Interrupted,
    /// A completed attempt refused this pose or its retention.
    Rejected,
    Complete,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrientationStop {
    AlternativesComplete,
    InvalidSource,
    Budget,
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct OrientationCost {
    /// FS07 modeled body duration, not full-program or measured print duration.
    pub nominal_schedule_seconds: f64,
    pub travel_mm: f64,
    /// FS03 final-output audit accounting, not simulated delivered volume.
    pub deposited_command_mm3: f64,
}
#[derive(Serialize)]
pub struct OrientationAlternative {
    pub choice_index: usize,
    pub state: OrientationState,
    /// Empty for Complete; NotAttempted retains the precise stopping cause.
    pub failure: OrientationFailure,
    pub cost: Option<OrientationCost>,
    /// Entire product and ALL gates/unresolved/model disclosures are retained.
    pub product: Option<n::PreparedPlate>,
}
#[derive(Serialize)]
pub struct OrientationReport {
    pub schema: &'static str,
    /// Evaluator source identity, independent of frozen-plate generation.
    pub implementation_sha256: String,
    pub plate_implementation_sha256: String,
    pub base_candidate_sha256: String,
    pub instance_id: String,
    /// Absent only when the admitted ledger survives a stop during input hashing.
    pub policy_sha256: Option<String>,
    pub machine_sha256: Option<String>,
    /// Canonical choice-index order, including every requested failed choice.
    pub alternatives: Vec<OrientationAlternative>,
    /// Choice indices of COMPLETE products, ordered by (nominal schedule time,
    /// travel, commanded material, index). This is not a feasible/qualified set.
    pub cost_order: Vec<usize>,
    /// Budget/Cancelled can also report a failure surfaced at outer scope
    /// close after every row was attempted; terminal_failure records that cause.
    pub stop: OrientationStop,
    pub terminal_failure: OrientationFailure,
    pub selection_eligible: bool,
}

/// Crate version identity of the orientation evaluator; no source text is hashed.
fn implementation() -> String {
    crate::evidence::implementation_identity("native_plate_orientation")
}

fn stop(code: &str) -> Option<OrientationStop> {
    match code {
        "cancelled" | "interrupted" => Some(OrientationStop::Cancelled),
        "resource_budget" => Some(OrientationStop::Budget),
        _ => None,
    }
}
fn finish_stop(report: &mut OrientationReport, reason: OrientationStop, error: &n::NativeFailure) {
    report.stop = reason;
    report.terminal_failure.native(error);
    for row in &mut report.alternatives {
        if row.state == OrientationState::NotAttempted {
            row.failure.native(error);
        }
    }
}

/// Evaluate distinct requested indices from the selected instance's EXISTING
/// PlacementDomain. No pose, source, target, assembly, profile or budget edit is
/// accepted. All other instance choices remain fixed. No product is regenerated
/// from a deserialized report; normal freeze/compose replay is always required.
///
/// A single caller WorkBudget and a single outer document allowance cover input
/// verification and every trial. Original child parser ceilings still nest under
/// that allowance. Report admission can fail before trials begin; after admission,
/// every requested index has a record, even on cancellation or timeout. Unknown
/// or oversized callback diagnostics retain a bounded prefix with explicit flags.
/// The callback retains each real stage under its choice index, including stages
/// produced before a later failure. It must bound its own external storage.
pub fn evaluate_orientations(
    base: &FrozenPlate,
    instance_id: &str,
    choices: &[usize],
    policy: &n::NativePolicy,
    machine: &lowering::MachineProfile,
    budget: &mut p::WorkBudget,
    mut retain: impl FnMut(usize, &str, &[u8]) -> n::Result<()>,
) -> n::Result<OrientationReport> {
    budget.checkpoint()?;
    // Borrowed identities can be unverified deserialized data. Charge each
    // comparison and the actual escaping strings before lookup or cloning.
    budget.metadata(&(
        base.candidate_sha256(),
        &base.implementation_sha256,
        instance_id,
    ))?;
    let mut instance_position = None;
    for (position, instance) in base.request().instances.iter().enumerate() {
        budget.charge(0, instance.id.len() as u64 + 1)?;
        if instance.id == instance_id {
            instance_position = Some(position);
            break;
        }
    }
    let instance_position = instance_position
        .ok_or_else(|| p::error("plate_binding", "Unknown orientation instance"))?;
    if choices.is_empty()
        || choices.len() as u64 > u64::from(base.request().resources.max_candidates)
    {
        return Err(p::error(
            "placement_domain",
            "Orientation count exceeds the unchanged plate candidate allowance or is empty",
        )
        .into());
    }
    let count = choices.len() as u64;
    // Fixed failure buffers + all row/index capacity are admitted before any
    // allocation. Quadratic comparison work bounds both sorts and duplicate
    // checks, including the bounded final ordering after a stop.
    let row_bytes = (std::mem::size_of::<OrientationAlternative>()
        + std::mem::size_of::<usize>()
        + CODE_BYTES
        + MESSAGE_BYTES) as u64;
    let reserve = count
        .checked_mul(row_bytes)
        .and_then(|n| n.checked_add((CODE_BYTES + MESSAGE_BYTES + 1024) as u64))
        .ok_or_else(|| p::error("resource_budget", "Orientation report allocation overflow"))?;
    budget.charge(
        reserve,
        count
            .checked_mul(count)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| p::error("resource_budget", "Orientation ordering work overflow"))?,
    )?;
    let mut alternatives = Vec::with_capacity(choices.len());
    for &choice_index in choices {
        alternatives.push(OrientationAlternative {
            choice_index,
            state: OrientationState::NotAttempted,
            failure: OrientationFailure::reserved(),
            cost: None,
            product: None,
        });
    }
    alternatives.sort_unstable_by_key(|r| r.choice_index);
    if alternatives
        .windows(2)
        .any(|w| w[0].choice_index == w[1].choice_index)
    {
        return Err(p::error("placement_domain", "Repeated orientation choice").into());
    }
    let mut report = OrientationReport {
        schema: "3dp/native-plate-orientations/1",
        implementation_sha256: implementation(),
        plate_implementation_sha256: base.implementation_sha256.clone(),
        base_candidate_sha256: base.candidate_sha256().into(),
        instance_id: instance_id.into(),
        policy_sha256: None,
        machine_sha256: None,
        alternatives,
        cost_order: Vec::with_capacity(choices.len()),
        stop: OrientationStop::AlternativesComplete,
        terminal_failure: OrientationFailure::reserved(),
        selection_eligible: false,
    };
    let hashes: p::Result<()> = (|| {
        report.policy_sha256 = Some(m::canonical_hash_bounded(policy, budget)?);
        report.machine_sha256 = Some(m::canonical_hash_bounded(machine, budget)?);
        Ok(())
    })();
    if let Err(error) = hashes {
        let error: n::NativeFailure = error.into();
        finish_stop(
            &mut report,
            stop(&error.code).unwrap_or(OrientationStop::InvalidSource),
            &error,
        );
        return Ok(report);
    }
    // Keep the precharged report OUTSIDE this scope. A final deadline or source
    // allowance error must not discard already complete products/failed trials.
    let scoped =
        m::validation_reads::with_budget(base.request().resources.max_input_bytes, budget, |b| {
            if let Err(error) = verify_plate(base, b) {
                finish_stop(
                    &mut report,
                    stop(&error.code).unwrap_or(OrientationStop::InvalidSource),
                    &error,
                );
                return Ok(());
            }
            for ordinal in 0..report.alternatives.len() {
                let row = &mut report.alternatives[ordinal];
                let index = row.choice_index;
                if index
                    >= base.request().instances[instance_position]
                        .placement
                        .allowed
                        .len()
                {
                    row.state = OrientationState::Rejected;
                    row.failure.set(
                        "placement_domain",
                        "Choice is absent from the unchanged allowed domain",
                        2,
                    );
                    continue;
                }
                let result = b.temporary(|b| {
                    let generated = (|| -> n::Result<n::PreparedPlate> {
                        b.metadata(base.request())?;
                        let mut request = base.request().clone();
                        request.instances[instance_position].choice_index = index;
                        let plate = freeze_plate(request, b)?;
                        compose_plate(&plate, policy, machine, b, |name, bytes| {
                            retain(index, name, bytes)
                        })
                    })();
                    match generated {
                        Ok(product) => {
                            let schedule =
                                product.route.scheduled.best.as_ref().ok_or_else(|| {
                                    p::error(
                                        "native_schedule_incomplete",
                                        "Complete orientation lacks a schedule",
                                    )
                                })?;
                            let cost = OrientationCost {
                                nominal_schedule_seconds: schedule.nominal_duration_s,
                                travel_mm: schedule.travel_mm,
                                deposited_command_mm3: product.route.audit.deposited_command_mm3,
                            };
                            if [
                                cost.nominal_schedule_seconds,
                                cost.travel_mm,
                                cost.deposited_command_mm3,
                            ]
                            .iter()
                            .any(|v| !v.is_finite() || *v < 0.)
                            {
                                return Err(p::error(
                                    "orientation_cost",
                                    "Nonfinite or negative audited scheduling cost",
                                ));
                            }
                            // Own all escaping buffers. Original temporary geometry
                            // dies before the scope releases its accounting. Actual
                            // input/work/time consumed by failed trials never refunds.
                            let retained = native_placement::retained(&product, b)?;
                            b.charge(retained, 0)?;
                            Ok(((product, cost), retained))
                        }
                        Err(error) => {
                            row.failure.native(&error);
                            Err(p::error(
                                "orientation_attempt_failed",
                                "See pre-reserved original failure",
                            ))
                        }
                    }
                });
                match result {
                    Ok((product, cost)) => {
                        row.state = OrientationState::Complete;
                        row.cost = Some(cost);
                        row.product = Some(product);
                    }
                    Err(error) => {
                        if row.failure.code.is_empty() {
                            row.failure.native(&error.into());
                        }
                        row.state = if stop(&row.failure.code).is_some() {
                            OrientationState::Interrupted
                        } else {
                            OrientationState::Rejected
                        };
                    }
                }
                if let Some(reason) = stop(&row.failure.code) {
                    report.stop = reason;
                    report.terminal_failure.set(
                        &row.failure.code,
                        &row.failure.message,
                        row.failure.exit_code,
                    );
                    for pending in &mut report.alternatives[ordinal + 1..] {
                        pending.failure.set(
                            &report.terminal_failure.code,
                            &report.terminal_failure.message,
                            report.terminal_failure.exit_code,
                        );
                    }
                    break;
                }
            }
            Ok(())
        });
    if let Err(error) = scoped {
        let error: n::NativeFailure = error.into();
        finish_stop(
            &mut report,
            stop(&error.code).unwrap_or(OrientationStop::InvalidSource),
            &error,
        );
    }
    // No new allocations/checkpoints here: finishing the pre-admitted ledger
    // remains possible on an expired caller budget. Only complete products rank.
    for (ordinal, row) in report.alternatives.iter().enumerate() {
        if row.state == OrientationState::Complete {
            report.cost_order.push(ordinal);
        }
    }
    report.cost_order.sort_unstable_by(|&a, &z| {
        let a = &report.alternatives[a];
        let z = &report.alternatives[z];
        let x = a.cost.as_ref().expect("Complete product has costs");
        let y = z.cost.as_ref().expect("Complete product has costs");
        x.nominal_schedule_seconds
            .total_cmp(&y.nominal_schedule_seconds)
            .then(x.travel_mm.total_cmp(&y.travel_mm))
            .then(x.deposited_command_mm3.total_cmp(&y.deposited_command_mm3))
            .then(a.choice_index.cmp(&z.choice_index))
    });
    for index in &mut report.cost_order {
        *index = report.alternatives[*index].choice_index;
    }
    Ok(report)
}
