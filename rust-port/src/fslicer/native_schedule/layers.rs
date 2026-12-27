//! Layer timing is a projection of FS09's complete prepared chronology. The
//! calling FS02 event supplies the layer, including resolved machine effects.
//! Model/clearance qualification is independent from timing completeness.
use super::timing::{add_lower, add_upper, cooling_lower_bound};
use super::*;
use crate::{
    lowering as l,
    sim_engine::{direct, process},
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize)]
pub struct PreparedLayer {
    pub layer: usize,
    pub top_z_mm: f64,
    pub minimum_time_required: bool,
    pub minimum_layer_time_s: f64,
    pub scheduled_motion_s: f64,
    pub scheduled_wait_s: f64,
    /// Sum of modeled non-dwell intervals; not a complete physical elapsed time.
    pub known_motion_s: f64,
    pub known_dwell_s: f64,
    /// Absent when any timing gap/state uncertainty affects the full chronology.
    pub total_time_s: Option<f64>,
    pub modeled_lower_bound_s: Option<f64>,
    /// Actual calling-event identities, in first-occurrence chronological order.
    pub source_events: Vec<(String, String)>,
}
#[derive(Clone, Debug, Serialize)]
pub struct PreparedLayerTiming {
    pub execution_sha256: Option<String>,
    pub native_schedule_sha256: String,
    pub prepared_sha256: String,
    pub motion_model_sha256: String,
    pub known_time_s: f64,
    pub layer_zero_known_s: f64,
    pub startup_known_s: f64,
    pub reset_known_s: f64,
    pub ending_known_s: f64,
    pub non_body_source_events: Vec<(String, String, l::Phase)>,
    pub unattributed_known_s: f64,
    pub partition_lower_s: f64,
    pub partition_upper_s: f64,
    pub partition_complete: bool,
    /// Shared FS09 timing completeness only, not physical eligibility.
    pub complete: bool,
    pub layers: Vec<PreparedLayer>,
    pub unresolved: Vec<process::TimingGap>,
    pub issues: Vec<Value>,
    pub scope_unresolved: Vec<String>,
}

/// Project a validated FS09 native or independently audited emitted stream.
/// The private PreparedEvents retains its original source identity. Reopening
/// the schedule and matching every calling-event hash rejects stale policy,
/// changed layer metadata, or a stream prepared for a different execution.
/// Actual startup/reset/ending phases remain in the shared timing chronology;
/// even a nonzero caller layer cannot turn ending time into body cooling time.
pub fn time_execution_layers(
    execution: &l::ExecutionPlan,
    prepared: &direct::PreparedEvents,
    motion: &process::MotionMachine,
    budget: &mut p::WorkBudget,
) -> p::Result<PreparedLayerTiming> {
    let schedule = execution.options.native_schedule.as_ref().ok_or_else(|| {
        p::error(
            "missing_schedule",
            "Per-layer timing requires the actual FS07 schedule",
        )
    })?;
    let identity = prepared.identity();
    let (execution_hash, schedule_hash) = match identity["kind"].as_str() {
        Some("execution_plan") => (
            identity["plan_sha256"].as_str(),
            identity["process"]["native_schedule"]["sha256"].as_str(),
        ),
        Some("audited_emitted_observation") => (
            identity["execution_sha256"].as_str(),
            identity["audit"]["native_process"]["operating_conformance"]["clearance"]["native_schedule_sha256"].as_str(),
        ),
        _ => (None, None),
    };
    if execution_hash != Some(execution.sha256.as_str())
        || schedule_hash != Some(schedule.sha256.as_str())
        || execution.schedule != schedule.schedule
    {
        return Err(p::error(
            "layer_timing_source",
            "Prepared timing is not bound to this execution and native schedule",
        ));
    }
    let limits: d::Limits =
        serde_json::from_value(identity["options"]["limits"].clone()).map_err(|e| {
            p::error(
                "layer_timing_source",
                format!("Missing validated prepared limits: {e}"),
            )
        })?;
    budget.temporary(|budget| {
        // The adapters bind this digest only after full source validation/audit.
        // Match the existing actual origins; do not duplicate phase in MoveOrigin.
        if execution.origins.len() != execution.events.len()
            || identity["execution_origins_sha256"].as_str()
                != Some(hash(&execution.origins, budget)?.as_str())
        {
            return Err(p::error(
                "layer_timing_source",
                "Execution phase origins differ from the validated prepared source",
            ));
        }
        verify(schedule, &limits, budget)?;
        let report = project(
            schedule,
            Some(&execution.sha256),
            &execution.events,
            Some(&execution.origins),
            prepared,
            motion,
            budget,
        )?;
        let retained = retained_bytes(&report, budget)?;
        budget.charge(retained, 0)?;
        Ok((report, retained))
    })
}

/// Compare FS07's retained layer policy against the same complete FS09 event
/// chronology before material conversion. This remains explicitly timing-only.
pub fn time_native_layers(
    schedule: &NativeSchedule,
    motion: &process::MotionMachine,
    limits: &d::Limits,
    budget: &mut p::WorkBudget,
) -> p::Result<PreparedLayerTiming> {
    budget.temporary(|budget| {
        verify(schedule, limits, budget)?;
        let events = &schedule.events;
        budget.charge(
            (events.len() as u64).saturating_mul(4096),
            events.len() as u64,
        )?;
        let events_hash = hash(events, budget)?;
        let prepared = direct::prepare_schedule_events(
            events,
            &events_hash,
            1.,
            &direct::DirectOptions {
                limits: limits.clone(),
                ..Default::default()
            },
        )
        .map_err(sim_error)?;
        let report = project(schedule, None, events, None, &prepared, motion, budget)?;
        let retained = retained_bytes(&report, budget)?;
        budget.charge(retained, 0)?;
        Ok((report, retained))
    })
}
fn sim_error(error: crate::simulation::SimFailure) -> p::PlanarError {
    p::error(
        "scheduler_timing",
        format!("{}: {}", error.code, error.message),
    )
}

fn project(
    schedule: &NativeSchedule,
    execution_sha256: Option<&str>,
    source: &[d::Event],
    phases: Option<&[l::CommandOrigin]>,
    prepared: &direct::PreparedEvents,
    motion: &process::MotionMachine,
    budget: &mut p::WorkBudget,
) -> p::Result<PreparedLayerTiming> {
    budget.charge(
        (source.len() as u64).saturating_mul(256),
        source.len() as u64,
    )?;
    let by_id: BTreeMap<_, _> = source
        .iter()
        .enumerate()
        .map(|(index, event)| (event.id.as_str(), (index, event)))
        .collect();
    if by_id.len() != source.len() {
        return Err(p::error(
            "layer_timing_source",
            "Source event IDs are not unique",
        ));
    }
    budget.charge(
        (prepared.moves().len() as u64).saturating_mul(4096),
        prepared.moves().len() as u64,
    )?;
    let timing = direct::time_prepared(prepared, motion).map_err(sim_error)?;
    let mut hashes = BTreeMap::new();
    // Match every prepared row, even if the stepper omits a zero-length/state
    // row. The calling event, not the effect parser's ProcessMove.layer, owns it.
    let mut issues = timing.issues.clone();
    let mut partition_complete = true;
    for (index, row) in prepared.moves().iter().enumerate() {
        let origin = &row.origin;
        let (_, event) = by_id
            .get(origin.layer_source_event_id.as_str())
            .ok_or_else(|| {
                p::error(
                    "layer_timing_source",
                    "Prepared caller event is absent from the exact source",
                )
            })?;
        if !hashes.contains_key(event.id.as_str()) {
            hashes.insert(event.id.as_str(), hash(event, budget)?);
        }
        if event.layer != origin.layer
            || hashes[event.id.as_str()] != origin.layer_source_event_sha256
        {
            return Err(p::error(
                "layer_timing_source",
                "Prepared caller event hash or layer changed",
            ));
        }
        if origin.layer > schedule.layers.len() {
            partition_complete = false;
            issues.push(serde_json::json!({"code":"layer_origin_out_of_range", "prepared_line":index+1,
                "event_id":origin.layer_source_event_id, "layer":origin.layer, "checked_layers":schedule.layers.len()}));
        }
    }
    budget.charge((schedule.layers.len() as u64).saturating_mul(1024), 1)?;
    let mut layers: Vec<_> = schedule
        .layers
        .iter()
        .enumerate()
        .map(|(i, layer)| PreparedLayer {
            layer: i + 1,
            top_z_mm: layer.top_z_mm,
            minimum_time_required: layer.minimum_time_required,
            minimum_layer_time_s: schedule.profile.motion.minimum_layer_time_s,
            scheduled_motion_s: layer.nominal_motion_s,
            scheduled_wait_s: layer.wait_s,
            known_motion_s: 0.,
            known_dwell_s: 0.,
            total_time_s: None,
            modeled_lower_bound_s: None,
            source_events: vec![],
        })
        .collect();
    let mut lower = vec![[0.; 2]; layers.len()];
    let mut upper = vec![[0.; 2]; layers.len()];
    let mut layer_zero_known_s = 0.;
    let mut zero_bounds = [0.; 2];
    let mut phase_known = [0.; 3];
    let mut phase_bounds = [[0.; 2]; 3];
    let mut non_body_source_events = Vec::new();
    let mut non_body_seen = BTreeSet::new();
    let mut unattributed_known_s = 0.;
    let mut unattributed_bounds = [0.; 2];
    let mut chronology_bounds = [0.; 2];
    let mut seen = BTreeSet::new();
    let mut timed_lines = BTreeSet::new();
    for timed in &timing.moves {
        budget.charge(64, 1)?;
        if !nonnegative(timed.duration_s) {
            return Err(p::error(
                "layer_timing_source",
                "Nonfinite/negative timed interval",
            ));
        }
        chronology_bounds[0] = add_lower(chronology_bounds[0], timed.duration_s);
        chronology_bounds[1] = add_upper(chronology_bounds[1], timed.duration_s);
        let index = timed.move_data.line.checked_sub(1);
        let row = index.and_then(|index| prepared.moves().get(index));
        let valid = row.is_some_and(|row| row.origin.layer <= layers.len())
            && index.is_some_and(|index| timed_lines.insert(index));
        if !valid {
            partition_complete = false;
            unattributed_known_s += timed.duration_s;
            unattributed_bounds[0] = add_lower(unattributed_bounds[0], timed.duration_s);
            unattributed_bounds[1] = add_upper(unattributed_bounds[1], timed.duration_s);
            issues.push(serde_json::json!({"code":"timed_origin_missing_duplicate_or_out_of_range", "prepared_line":timed.move_data.line}));
            continue;
        }
        let origin = &row.unwrap().origin;
        let source_id = origin.layer_source_event_id.as_str();
        let (source_index, _) = by_id[source_id];
        let phase = phases.map(|origins| &origins[source_index].phase);
        let outside = match phase {
            Some(l::Phase::Startup) => Some(0),
            Some(l::Phase::Reset) => Some(1),
            Some(l::Phase::Ending) => Some(2),
            _ => None,
        };
        if let Some(index) = outside {
            phase_known[index] += timed.duration_s;
            phase_bounds[index][0] = add_lower(phase_bounds[index][0], timed.duration_s);
            phase_bounds[index][1] = add_upper(phase_bounds[index][1], timed.duration_s);
            if non_body_seen.insert(source_id) {
                budget.charge((source_id.len() as u64 + 64) * 16, 1)?;
                non_body_source_events.push((
                    source_id.into(),
                    origin.layer_source_event_sha256.clone(),
                    phase.unwrap().clone(),
                ));
            }
            continue;
        }
        if origin.layer == 0 {
            layer_zero_known_s += timed.duration_s;
            zero_bounds[0] = add_lower(zero_bounds[0], timed.duration_s);
            zero_bounds[1] = add_upper(zero_bounds[1], timed.duration_s);
            continue;
        }
        let layer = &mut layers[origin.layer - 1];
        let source_id = origin.layer_source_event_id.as_str();
        if seen.insert(source_id) {
            budget.charge((source_id.len() as u64 + 64) * 16, 1)?;
            layer
                .source_events
                .push((source_id.into(), origin.layer_source_event_sha256.clone()));
        }
        if timed.move_data.kind == process::Kind::Dwell {
            layer.known_dwell_s += timed.duration_s;
            lower[origin.layer - 1][1] = add_lower(lower[origin.layer - 1][1], timed.duration_s);
            upper[origin.layer - 1][1] = add_upper(upper[origin.layer - 1][1], timed.duration_s);
        } else {
            layer.known_motion_s += timed.duration_s;
            lower[origin.layer - 1][0] = add_lower(lower[origin.layer - 1][0], timed.duration_s);
            upper[origin.layer - 1][0] = add_upper(upper[origin.layer - 1][0], timed.duration_s);
        }
    }
    for event in &schedule.events {
        let elapsed = !event.spans.is_empty()
            || matches!(event.kind, d::EventKind::Extruder { .. })
            || matches!(
                event.timing,
                d::Timing::Dwell { .. } | d::Timing::Barrier { .. }
            );
        if event.layer > 0 && elapsed && !seen.contains(event.id.as_str()) {
            partition_complete = false;
            issues.push(serde_json::json!({"code":"checked_layer_action_missing", "event_id":event.id, "layer":event.layer}));
        }
    }
    let mut partition_lower_s = add_lower(zero_bounds[0], unattributed_bounds[0]);
    let mut partition_upper_s = add_upper(zero_bounds[1], unattributed_bounds[1]);
    for bounds in phase_bounds {
        partition_lower_s = add_lower(partition_lower_s, bounds[0]);
        partition_upper_s = add_upper(partition_upper_s, bounds[1]);
    }
    for (lo, hi) in lower.iter().zip(&upper) {
        partition_lower_s = add_lower(partition_lower_s, add_lower(lo[0], lo[1]));
        partition_upper_s = add_upper(partition_upper_s, add_upper(hi[0], hi[1]));
    }
    // Include both actual chronological and grouped addition orders. Neither
    // silently drops startup/ending, unattributed, dwell, or retract intervals.
    partition_lower_s = partition_lower_s.min(chronology_bounds[0]);
    partition_upper_s = partition_upper_s.max(chronology_bounds[1]);
    if !nonnegative(partition_lower_s)
        || !nonnegative(partition_upper_s)
        || timing.known_time_s < partition_lower_s
        || timing.known_time_s > partition_upper_s
    {
        partition_complete = false;
        issues.push(
            serde_json::json!({"code":"layer_timing_partition", "known_time_s":timing.known_time_s,
            "partition_lower_s":partition_lower_s, "partition_upper_s":partition_upper_s}),
        );
    }
    if layers.iter().any(|layer| layer.source_events.is_empty()) {
        partition_complete = false;
        issues.push(serde_json::json!({"code":"checked_layer_missing"}));
    }
    let complete = timing.complete && partition_complete;
    for (layer, [motion_lower, dwell_lower]) in layers.iter_mut().zip(lower) {
        if !nonnegative(layer.known_motion_s + layer.known_dwell_s) {
            return Err(p::error(
                "layer_timing_source",
                "Checked layer lacks finite actual timed actions",
            ));
        }
        if complete {
            layer.total_time_s = Some(layer.known_motion_s + layer.known_dwell_s);
            layer.modeled_lower_bound_s = Some(cooling_lower_bound(
                motion_lower,
                dwell_lower,
                schedule.profile.motion.duration_uncertainty_fraction,
            ));
        }
    }
    let motion_model_sha256 = hash(
        &(
            motion.square_corner_velocity_mm_s,
            motion.default_accel_mm_s2,
            motion.max_accel_mm_s2,
            motion.max_velocity_mm_s,
            motion.minimum_cruise_ratio,
            &motion.macro_seconds,
        ),
        budget,
    )?;
    Ok(PreparedLayerTiming {
        execution_sha256: execution_sha256.map(str::to_owned),
        native_schedule_sha256: schedule.sha256.clone(),
        prepared_sha256: prepared.sha256().into(),
        motion_model_sha256,
        known_time_s: timing.known_time_s,
        layer_zero_known_s,
        startup_known_s: phase_known[0],
        reset_known_s: phase_known[1],
        ending_known_s: phase_known[2],
        non_body_source_events,
        unattributed_known_s,
        partition_lower_s,
        partition_upper_s,
        partition_complete,
        complete,
        layers,
        unresolved: timing.unresolved,
        issues,
        scope_unresolved: schedule.unresolved.clone(),
    })
}
