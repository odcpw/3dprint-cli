use super::*;
use crate::sim_engine::process::MotionMachine;
use std::collections::HashMap;

// Shared by cooling admission and the source-bound layer projector. Exact
// additions stay exact; inexact lower bounds round outward, never to nearest.
pub(super) fn add_lower(a: f64, b: f64) -> f64 {
    let s = a + b;
    let bv = s - a;
    let error = (a - (s - bv)) + (b - bv);
    if error < 0. { s.next_down() } else { s }
}
pub(super) fn add_upper(a: f64, b: f64) -> f64 {
    -add_lower(-a, -b)
}
fn multiply_lower(a: f64, b: f64) -> f64 {
    if a == 0. || b == 0. {
        0.
    } else if b == 1. {
        a
    } else if a == 1. {
        b
    } else {
        (a * b).next_down().max(0.)
    }
}
pub(super) fn cooling_lower_bound(motion: f64, dwell: f64, uncertainty: f64) -> f64 {
    let factor = add_lower(1., -uncertainty).max(0.);
    add_lower(multiply_lower(motion, factor), dwell)
}

pub(super) struct EventTimeBounds {
    pub nominal_s: f64,
    motion_lower_s: f64,
    dwell_lower_s: f64,
}
impl EventTimeBounds {
    pub fn cooling_lower_s(&self, uncertainty: f64) -> f64 {
        cooling_lower_bound(self.motion_lower_s, self.dwell_lower_s, uncertainty)
    }
}

/// The exact emitted integer P command and its parsed seconds must satisfy
/// the conservative deficit, including subtraction/division rounding. No
/// numerical tolerance is substituted for the declared minimum interval.
pub(super) fn cooling_wait(minimum: f64, lower: f64) -> p::Result<(f64, f64)> {
    if lower >= minimum {
        return Ok((0., 0.));
    }
    let deficit = add_upper(minimum, -lower);
    let mut millis = (deficit * 1000.).ceil();
    // Integer millisecond increments must remain exactly representable.
    const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.;
    for _ in 0..2 {
        if !positive(millis) || millis > MAX_EXACT_INTEGER {
            break;
        }
        let seconds = millis / 1000.;
        if add_lower(lower, seconds) >= minimum {
            return Ok((millis, seconds));
        }
        millis += 1.;
    }
    Err(p::error(
        "cooling_duration_range",
        "No bounded integer-millisecond wait establishes the declared minimum layer time",
    ))
}

pub(crate) fn acceleration(m: &MotionPolicy) -> f64 {
    m.max_axis_acceleration_mm_s2
        .iter()
        .copied()
        .fold(m.acceleration_mm_s2, f64::min)
}
pub(crate) fn machine(m: &MotionPolicy) -> MotionMachine {
    MotionMachine {
        square_corner_velocity_mm_s: m.square_corner_velocity_mm_s,
        default_accel_mm_s2: acceleration(m),
        max_accel_mm_s2: Some(acceleration(m)),
        max_velocity_mm_s: None,
        minimum_cruise_ratio: m.minimum_cruise_ratio,
        macro_seconds: HashMap::new(),
    }
}
/// Shared FS09 adapter and TimedStepper; PRE-lowering timing only. Unknown
/// durations fail cooling admission rather than becoming zero-time intervals.
pub fn time_events(events: &[d::Event], m: &MotionPolicy, b: &mut p::WorkBudget) -> p::Result<f64> {
    Ok(time_event_bounds(events, m, b)?.nominal_s)
}
pub(super) fn time_event_bounds(
    events: &[d::Event],
    m: &MotionPolicy,
    b: &mut p::WorkBudget,
) -> p::Result<EventTimeBounds> {
    b.temporary(|b| Ok((time_inner(events, m, b)?, 0)))
}
fn time_inner(
    events: &[d::Event],
    m: &MotionPolicy,
    b: &mut p::WorkBudget,
) -> p::Result<EventTimeBounds> {
    use crate::sim_engine::direct::{DirectOptions, prepare_schedule_events, time_prepared};
    b.metadata(&events)?;
    b.charge(4096, 1)?;
    // A per-layer timing window inherits the one global emitted acceleration.
    // Seed that state explicitly through the shared adapter rather than relying
    // on its absent-state fallback. It is not an extra elapsed-time interval.
    let accel = acceleration(m);
    let mut seed = super::planner::control(
        &format!("M204 S{accel:.6}"),
        d::EventKind::State {
            command: "M204".into(),
            parameters: std::collections::BTreeMap::from([("S".into(), accel)]),
            raw_arguments: format!("S{accel:.6}"),
        },
        d::Timing::OrderedState,
    );
    seed.id = "fs07-timing-inherited-acceleration".into();
    let mut seeded = Vec::with_capacity(events.len() + 1);
    seeded.push(seed);
    seeded.extend_from_slice(events);
    let events = seeded.as_slice();
    b.charge(
        events.iter().map(|e| e.spans.len() as u64 + 1).sum::<u64>() * 4096,
        events.len() as u64,
    )?;
    let h = hash(&events, b)?;
    // Diameter is irrelevant to PRE-lowering geometry timing and is explicitly
    // a conversion placeholder, never admitted for physical simulation.
    let input = prepare_schedule_events(events, &h, 1., &DirectOptions::default())
        .map_err(|e| p::error("scheduler_timing", format!("{}: {}", e.code, e.message)))?;
    let result = time_prepared(&input, &machine(m))
        .map_err(|e| p::error("scheduler_timing", format!("{}: {}", e.code, e.message)))?;
    if !result.complete {
        return Err(p::error(
            "unresolved_timing",
            "Incomplete motion durations cannot establish minimum layer time",
        ));
    }
    let mut bounds = EventTimeBounds {
        nominal_s: result.known_time_s,
        motion_lower_s: 0.,
        dwell_lower_s: 0.,
    };
    for timed in result.moves {
        b.charge(0, 1)?;
        if !nonnegative(timed.duration_s) {
            return Err(p::error(
                "scheduler_timing",
                "Invalid actual timed interval",
            ));
        }
        let lower = if timed.move_data.kind == crate::sim_engine::process::Kind::Dwell {
            &mut bounds.dwell_lower_s
        } else {
            &mut bounds.motion_lower_s
        };
        *lower = add_lower(*lower, timed.duration_s);
    }
    Ok(bounds)
}
