// FSlicer execution-meter patch to crates.io clipper2-rust 1.1.0.
// Upstream package checksum:
// 0fd663fe209e7030c956e3be4c051dcc20cdb73da794f31466762cff12ca11bf
// Original source, copyright notices and Boost 1.0 LICENSE are retained.
// This module meters execution; it changes no geometric predicate/construction.

use crate::{ClipType, Clipper64, ClipperOffset, EndType, FillRule, JoinType, Paths64};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionError {
    WorkLimit,
    Deadline,
    Cancelled,
    EngineFailure,
    NestedExecution,
}

impl std::fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::WorkLimit => "polygon execution work allowance exhausted",
            Self::Deadline => "polygon execution deadline exhausted",
            Self::Cancelled => "polygon execution cancelled",
            Self::EngineFailure => "polygon engine failed",
            Self::NestedExecution => "nested budgeted polygon execution is unsupported",
        })
    }
}
impl std::error::Error for ExecutionError {}

struct MeterState {
    limit: u64,
    consumed: AtomicU64,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    failure: AtomicU8,
}

/// A shared, cumulative work meter. Reusing a meter never refunds work, including
/// failed calls. Deadline/cancellation are checked at every instrumented loop
/// step and before precharged bulk work. Memory reservation belongs to callers.
#[derive(Clone)]
pub struct ExecutionMeter(Arc<MeterState>);

impl ExecutionMeter {
    pub fn new(work_limit: u64, deadline: Instant, cancelled: Arc<AtomicBool>) -> Self {
        Self(Arc::new(MeterState {
            limit: work_limit,
            consumed: AtomicU64::new(0),
            deadline,
            cancelled,
            failure: AtomicU8::new(0),
        }))
    }

    pub fn consumed_work(&self) -> u64 {
        self.0.consumed.load(Ordering::Relaxed)
    }

    pub fn failure(&self) -> Option<ExecutionError> {
        match self.0.failure.load(Ordering::Acquire) {
            0 => None,
            1 => Some(ExecutionError::WorkLimit),
            2 => Some(ExecutionError::Deadline),
            3 => Some(ExecutionError::Cancelled),
            _ => Some(ExecutionError::EngineFailure),
        }
    }

    fn stop(&self, reason: ExecutionError) -> ExecutionError {
        let code = match reason {
            ExecutionError::WorkLimit => 1,
            ExecutionError::Deadline => 2,
            ExecutionError::Cancelled => 3,
            _ => 4,
        };
        let _ = self
            .0
            .failure
            .compare_exchange(0, code, Ordering::AcqRel, Ordering::Acquire);
        self.failure().unwrap_or(reason)
    }

    fn charge(&self, units: u64) -> Result<(), ExecutionError> {
        if let Some(reason) = self.failure() {
            return Err(reason);
        }
        if self.0.cancelled.load(Ordering::Acquire) {
            return Err(self.stop(ExecutionError::Cancelled));
        }
        if Instant::now() >= self.0.deadline {
            return Err(self.stop(ExecutionError::Deadline));
        }
        self.0
            .consumed
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(units).filter(|&next| next <= self.0.limit)
            })
            .map(|_| ())
            .map_err(|_| self.stop(ExecutionError::WorkLimit))
    }
}

// The pinned engine is synchronous and starts no threads. A scoped thread-local
// meter lets all its free arena/list helpers share the SAME control without
// changing their public signatures or introducing unsafe borrowed callbacks.
// Only the explicit budgeted entrypoints install it. Offset's internal
// ordinary Clipper64 union inherits the scope. Drop restores the previous state
// even if an unrelated engine panic unwinds; budget cancellation never panics.
thread_local! {
    static ACTIVE: RefCell<Option<ExecutionMeter>> = const { RefCell::new(None) };
}

struct Scope;
impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.with(|slot| {
            slot.replace(None);
        });
    }
}

fn run<T>(
    meter: &ExecutionMeter,
    operation: impl FnOnce() -> Result<T, ExecutionError>,
) -> Result<T, ExecutionError> {
    meter.charge(0)?;
    ACTIVE.with(|slot| {
        let mut active = slot.borrow_mut();
        if active.is_some() {
            return Err(ExecutionError::NestedExecution);
        }
        *active = Some(meter.clone());
        Ok(())
    })?;
    let _scope = Scope;
    let result = operation();
    // A helper may return early through an ordinary Option/bool API. Never let
    // that partial result escape, even if a parent otherwise reports success.
    meter.charge(0)?;
    result
}

#[inline]
pub(crate) fn charge(units: u64) -> bool {
    ACTIVE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or(true, |meter| meter.charge(units).is_ok())
    })
}

pub(crate) fn engine_failure() {
    ACTIVE.with(|slot| {
        if let Some(meter) = slot.borrow().as_ref() {
            meter.stop(ExecutionError::EngineFailure);
        }
    });
}

fn work_overflow() -> bool {
    ACTIVE.with(|slot| {
        if let Some(meter) = slot.borrow().as_ref() {
            meter.stop(ExecutionError::WorkLimit);
        }
    });
    false
}

pub(crate) fn charge_sort(count: usize) -> bool {
    let n = count as u64;
    let units = n
        .checked_mul(u64::from(n.max(1).ilog2()) + 1)
        .and_then(|v| v.checked_mul(2));
    match units {
        Some(units) => charge(units.max(1)),
        None => work_overflow(),
    }
}

pub(crate) fn charge_paths(paths: &Paths64, passes: u64) -> bool {
    for path in paths {
        let units = (path.len() as u64)
            .checked_mul(passes)
            .and_then(|n| n.checked_add(1));
        match units {
            Some(units) if charge(units) => (),
            Some(_) => return false,
            None => return work_overflow(),
        }
    }
    charge(0)
}

/// Closed integer-path Boolean operation. Err never contains partial paths.
pub fn boolean_op_64_budgeted(
    clip_type: ClipType,
    fill_rule: FillRule,
    subjects: &Paths64,
    clips: &Paths64,
    meter: &ExecutionMeter,
) -> Result<Paths64, ExecutionError> {
    run(meter, || {
        let mut output = Paths64::new();
        let mut engine = Clipper64::new();
        engine.add_subject(subjects);
        engine.add_clip(clips);
        if !charge(0) {
            return Err(ExecutionError::EngineFailure);
        }
        if !engine.execute(clip_type, fill_rule, &mut output, None) {
            return Err(ExecutionError::EngineFailure);
        }
        Ok(output)
    })
}

/// Closed Polygon offset, sharing the meter with its cleanup Boolean union.
pub fn inflate_paths_64_budgeted(
    paths: &Paths64,
    delta: f64,
    join_type: JoinType,
    miter_limit: f64,
    arc_tolerance: f64,
    meter: &ExecutionMeter,
) -> Result<Paths64, ExecutionError> {
    run(meter, || {
        if !delta.is_finite() || !miter_limit.is_finite() || !arc_tolerance.is_finite() {
            return Err(ExecutionError::EngineFailure);
        }
        if delta == 0.0 {
            if !charge_paths(paths, 1) {
                return Err(ExecutionError::EngineFailure);
            }
            return Ok(paths.clone());
        }
        let mut engine = ClipperOffset::new(miter_limit, arc_tolerance, false, false);
        engine.add_paths(paths, join_type, EndType::Polygon);
        if !charge(0) {
            return Err(ExecutionError::EngineFailure);
        }
        let mut output = Paths64::new();
        engine.execute(delta, &mut output);
        if engine.error_code() != 0 {
            return Err(ExecutionError::EngineFailure);
        }
        Ok(output)
    })
}

/// Cleanup settings selected by the original ClipperOffset orientation logic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OffsetCleanup64 {
    pub fill_rule: FillRule,
    pub reverse_solution: bool,
    pub preserve_collinear: bool,
}

/// Intermediate construction data, not validated printable polygon boundaries.
/// `None` means the original operation skips cleanup: notably the convenience
/// API's exact delta-zero copy, or an empty raw result. Input order, duplicate
/// coordinates and degenerate raw paths are deliberately retained.
#[derive(Clone, Debug, PartialEq)]
pub struct RawOffset64 {
    pub paths: Paths64,
    pub cleanup: Option<OffsetCleanup64>,
}

/// Generate closed Miter/Square offset construction paths without performing
/// their finishing union. No callback or deferred borrow is involved. Each
/// nonzero input path must contain at least three source vertices; in this
/// scope the original offset generator emits at most three raw points per
/// source vertex (including any duplicate stripping or point degeneration).
/// The caller reserves generation/copies before this call, then reserves the
/// returned actual edges before `finish_raw_offset_budgeted`.
pub fn generate_raw_offset_budgeted(
    paths: &Paths64,
    delta: f64,
    join_type: JoinType,
    miter_limit: f64,
    arc_tolerance: f64,
    meter: &ExecutionMeter,
) -> Result<RawOffset64, ExecutionError> {
    run(meter, || {
        if !delta.is_finite()
            || !miter_limit.is_finite()
            || !arc_tolerance.is_finite()
            || !matches!(join_type, JoinType::Miter | JoinType::Square)
        {
            return Err(ExecutionError::EngineFailure);
        }
        // Match inflate_paths_64's early return, including repeated closing
        // vertices and empty path records. Executing even a zero-delta union
        // here would change that public behavior.
        if delta == 0.0 {
            if !charge_paths(paths, 1) {
                return Err(ExecutionError::EngineFailure);
            }
            return Ok(RawOffset64 {
                paths: paths.clone(),
                cleanup: None,
            });
        }
        for path in paths {
            if !charge(1) || path.len() < 3 {
                return Err(ExecutionError::EngineFailure);
            }
        }
        let mut engine = ClipperOffset::new(miter_limit, arc_tolerance, false, false);
        engine.add_paths(paths, join_type, EndType::Polygon);
        if !charge(0) {
            return Err(ExecutionError::EngineFailure);
        }
        let raw = engine.take_raw_offset(delta);
        if engine.error_code() != 0 {
            return Err(ExecutionError::EngineFailure);
        }
        Ok(raw)
    })
}

/// Generate the two sides of closed round strokes with the original Joined
/// algorithm. The caller bounds both directions, normal/path copies and round
/// subdivision before execution, and reserves cleanup from the actual output.
/// These are construction paths: Joined selects Positive cleanup irrespective
/// of source winding. In particular, unioning them with NonZero is NOT equivalent.
/// No geometry or numeric certification is implied by this low-level entrypoint.
/// Positive radius/tolerance and >=3 vertices without consecutive duplicates
/// (including a repeated closing vertex) are required. Unsupported numerical
/// joins must be screened by the caller before invoking the pinned generator.
pub fn generate_raw_joined_round_offset_budgeted(
    paths: &Paths64,
    radius_ticks: f64,
    arc_tolerance_ticks: f64,
    meter: &ExecutionMeter,
) -> Result<RawOffset64, ExecutionError> {
    generate_raw_round_stroke(paths, radius_ticks, arc_tolerance_ticks, true, meter)
}

/// Original open Round joins/caps, staged before its Positive cleanup. No edge
/// closes the supplied chain: each path requires >=2 vertices and no adjacent
/// duplicates. Equal first/last points are allowed and explicitly supply the
/// closing segment. The caller reserves both caps, both directions and copies,
/// and certifies their arc/rotation bounds before execution.
pub fn generate_raw_open_round_offset_budgeted(
    paths: &Paths64,
    radius_ticks: f64,
    arc_tolerance_ticks: f64,
    meter: &ExecutionMeter,
) -> Result<RawOffset64, ExecutionError> {
    generate_raw_round_stroke(paths, radius_ticks, arc_tolerance_ticks, false, meter)
}

fn generate_raw_round_stroke(
    paths: &Paths64,
    radius_ticks: f64,
    arc_tolerance_ticks: f64,
    closed: bool,
    meter: &ExecutionMeter,
) -> Result<RawOffset64, ExecutionError> {
    run(meter, || {
        if !radius_ticks.is_finite()
            || radius_ticks <= 0.0
            || !arc_tolerance_ticks.is_finite()
            || arc_tolerance_ticks <= 0.0
        {
            return Err(ExecutionError::EngineFailure);
        }
        for path in paths {
            if !charge(1) || path.len() < if closed { 3 } else { 2 } {
                return Err(ExecutionError::EngineFailure);
            }
            for i in 0..if closed { path.len() } else { path.len() - 1 } {
                if !charge(1) || path[i] == path[(i + 1) % path.len()] {
                    return Err(ExecutionError::EngineFailure);
                }
            }
        }
        let mut engine = ClipperOffset::new(2.0, arc_tolerance_ticks, false, false);
        engine.add_paths(
            paths,
            JoinType::Round,
            if closed {
                EndType::Joined
            } else {
                EndType::Round
            },
        );
        if !charge(0) {
            return Err(ExecutionError::EngineFailure);
        }
        let raw = engine.take_raw_offset(radius_ticks);
        if engine.error_code() != 0 {
            return Err(ExecutionError::EngineFailure);
        }
        Ok(raw)
    })
}

/// Finish previously generated raw paths with precisely the original union
/// fill/orientation/collinearity settings. The consumed raw input cannot escape
/// alongside a failure; the result is either complete paths or a typed error.
/// A fresh meter may carry the caller's remaining cumulative work allowance.
pub fn finish_raw_offset_budgeted(
    raw: RawOffset64,
    meter: &ExecutionMeter,
) -> Result<Paths64, ExecutionError> {
    run(meter, || {
        let Some(options) = raw.cleanup else {
            return Ok(raw.paths);
        };
        let mut engine = Clipper64::new();
        engine.set_preserve_collinear(options.preserve_collinear);
        engine.set_reverse_solution(options.reverse_solution);
        engine.add_subject(&raw.paths);
        if !charge(0) {
            return Err(ExecutionError::EngineFailure);
        }
        let mut output = Paths64::new();
        if !engine.execute(ClipType::Union, options.fill_rule, &mut output, None) {
            return Err(ExecutionError::EngineFailure);
        }
        Ok(output)
    })
}
