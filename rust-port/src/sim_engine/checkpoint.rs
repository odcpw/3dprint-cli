//! Single-owner, in-memory exact continuation of the existing prepared route.
//!
//! The cursor counts fully timed moves already applied to Engine. Timing runs
//! once, before Engine execution, just as in the fresh route. No Engine clone,
//! serialization, suffix edits, approximate reconvergence or cache speed claim.
//! `pause` records retained storage as a reported number (WorkBudget no longer
//! refuses on bytes or work, planar::budget); ongoing Engine growth and final
//! analysis retain the existing max_elements/max_lines and host resource
//! limits. The owned WorkBudget checks cancellation and the wall-time deadline
//! at each move and each pause. Its wall clock includes time spent paused.
use super::{
    direct::{PreparedEvents, TimingResult},
    engine::Engine,
    run::{self, SimOptions, SimResult},
};
use crate::{manufacturing::ResourceBudget, planar::WorkBudget, simulation::SimFailure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    sync::{Arc, atomic::AtomicBool},
};
pub(crate) mod memory;

/// Opaque and deliberately neither Clone nor Serialize. Moving this value
/// preserves Engine HashMap seeds/order, every internal physical state and the
/// already resolved timing. Future persistent/forked caches need another proof.
pub struct Checkpoint {
    pub(super) engine: Engine,
    pub(super) timed: TimingResult,
    pub(super) cursor: usize,
    pub(super) clock_end: f64,
    pub(super) seen_support_objects: BTreeSet<String>,
    pub(super) model_path_bounds_mm: Option<[[f64; 3]; 2]>,
    pub(super) binding: String,
    pub(super) timing_sha256: String,
    pub(super) prefix_sha256: String,
    pub(super) charged_bytes: u64,
    pub(super) retained_bytes: u64,
    pub(super) budget: WorkBudget,
}
pub enum Progress {
    Paused(Checkpoint),
    Complete(SimResult),
}
impl Checkpoint {
    pub fn applied_moves(&self) -> usize {
        self.cursor
    }
    pub fn deposited_elements(&self) -> usize {
        self.engine.view.len()
    }
    pub fn total_moves(&self) -> usize {
        self.timed.moves.len()
    }
    /// Observed capacities plus conservative opaque-map/tree storage overhead,
    /// not operating-system RSS or an admission of later Engine growth.
    pub fn retained_bytes(&self) -> u64 {
        self.retained_bytes
    }
    pub fn charged_bytes(&self) -> u64 {
        self.charged_bytes
    }
    pub fn prefix_sha256(&self) -> &str {
        &self.prefix_sha256
    }
    pub fn cancellation_handle(&self) -> Arc<AtomicBool> {
        self.budget.cancellation_handle()
    }
    pub(super) fn admit(mut self) -> Result<Self, SimFailure> {
        // The complete timed stream is bound once; the cursor identifies its
        // exact consumed prefix (including zero-duration state/barrier events).
        self.prefix_sha256 = hash(
            &(&self.binding, &self.timing_sha256, self.cursor),
            &mut self.budget,
        )?;
        let (bytes, work) = memory::retained(&self)?;
        self.budget
            .charge(bytes.saturating_sub(self.charged_bytes), work)
            .map_err(budget_error)?;
        self.charged_bytes = self.charged_bytes.max(bytes);
        self.retained_bytes = bytes;
        Ok(self)
    }
}
/// Pause after `after_moves` TimedMoves, including zero or the complete stream.
/// Even at the end, Engine::finish/analysis has NOT run until resume(None).
/// `resources.wall_time_seconds` starts at this call and includes time held
/// paused. Holding the checkpoint does not stop or reset its deadline.
/// Numeric options must be finite; prepared data comes from the validating
/// direct adapter. Non-finite values cannot establish a JSON-based identity.
pub fn pause(
    input: &PreparedEvents,
    options: &SimOptions,
    after_moves: usize,
    resources: &ResourceBudget,
) -> Result<Checkpoint, SimFailure> {
    let budget = WorkBudget::new(resources).map_err(budget_error)?;
    match run::run_checkpoint(
        input,
        options,
        Control::Start {
            after_moves,
            budget,
        },
    )? {
        Progress::Paused(state) => Ok(state),
        Progress::Complete(_) => Err(error(
            "checkpoint_boundary",
            "Pause unexpectedly finalized the run",
            4,
        )),
    }
}
/// Consume the checkpoint exactly once. Some(n) must advance to a later timed
/// cursor; None consumes the complete remainder and finalizes exactly once.
/// Any changed input, including later order/time, loaded profiles or options,
/// refuses. This is intentionally stricter than an edited-prefix cache.
/// The original wall-clock deadline includes time held paused. Expiry returns
/// `resource_budget`, even when the inputs still match; resume never resets it.
pub fn resume(
    input: &PreparedEvents,
    options: &SimOptions,
    checkpoint: Checkpoint,
    after_moves: Option<usize>,
) -> Result<Progress, SimFailure> {
    run::run_checkpoint(
        input,
        options,
        Control::Resume {
            checkpoint,
            after_moves,
        },
    )
}
pub(super) enum Control {
    Start {
        after_moves: usize,
        budget: WorkBudget,
    },
    Resume {
        checkpoint: Checkpoint,
        after_moves: Option<usize>,
    },
}
pub(super) fn error(code: &'static str, msg: impl Into<String>, exit: i32) -> SimFailure {
    SimFailure::new(code, msg, exit)
}
pub(crate) fn budget_error(e: crate::planar::PlanarError) -> SimFailure {
    if e.code == "cancelled" {
        error("cancelled", e.message, 130)
    } else {
        let message = if e.message.contains("wall-time allowance exhausted") {
            format!(
                "{} Checkpoint elapsed wall time includes time held paused; resume does not reset the deadline.",
                e.message
            )
        } else {
            e.message
        };
        error("resource_budget", message, 1)
    }
}
/// serde_json represents non-finite floats as null. The adapter already checks
/// ProcessMove floats; loaded Value trees cannot contain IEEE NaN/infinity.
/// Check the remaining caller-owned floating options before hashing them.
pub(super) fn validate_options(options: &SimOptions) -> Result<(), SimFailure> {
    if !options.element_mm.is_finite()
        || !options.raster_mm.is_finite()
        || options.ambient_c.is_some_and(|v| !v.is_finite())
        || options
            .region
            .iter()
            .flatten()
            .flatten()
            .any(|v| !v.is_finite())
    {
        return Err(error(
            "invalid_argument",
            "Checkpoint numerical options must be finite before identity binding",
            2,
        ));
    }
    Ok(())
}
/// Finite-input precondition: callers supply validated PreparedEvents, checked
/// SimOptions, finite loaded JSON Values and owned finite timing metadata.
/// Do not use this serializer as a hash of arbitrary IEEE non-finite numbers.
pub(super) fn hash<T: ?Sized + Serialize>(v: &T, b: &mut WorkBudget) -> Result<String, SimFailure> {
    // Exact serialization preserves f64 signed zero and source field ordering;
    // canonical_hash intentionally equates some of those representations. No
    // second Value tree or event vector is allocated for checkpoint identity.
    struct Sink<'a> {
        sha: Sha256,
        budget: &'a mut WorkBudget,
        failure: Option<crate::planar::PlanarError>,
    }
    impl std::io::Write for Sink<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if let Err(e) = self.budget.charge(0, bytes.len() as u64) {
                self.failure = Some(e);
                return Err(std::io::Error::other("checkpoint hash budget"));
            }
            self.sha.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Sink {
        sha: Sha256::new(),
        budget: b,
        failure: None,
    };
    let result = serde_json::to_writer(&mut sink, v);
    if let Some(e) = sink.failure {
        return Err(budget_error(e));
    }
    result.map_err(|e| error("checkpoint_identity", e.to_string(), 2))?;
    Ok(crate::evidence::hex_lower(&sink.sha.finalize()))
}
/// No materialization of a second event stream. Include actual IEEE timing
/// bits, junction phases and ProcessMove content, not only final elapsed time.
/// ProcessMove fields are finite by the validating adapter, and time_prepared
/// rejects a non-finite accumulated clock. Timing/phase floats above that
/// adapter boundary are explicitly encoded by their IEEE bits below.
pub(super) fn timing_hash(t: &TimingResult, b: &mut WorkBudget) -> Result<String, SimFailure> {
    struct Sink(Sha256);
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Sink(Sha256::new());
    sink.0.update(b"FS11 exact timed stream v1\0");
    for item in &t.moves {
        b.charge(0, 1).map_err(budget_error)?;
        serde_json::to_writer(&mut sink, &item.move_data)
            .map_err(|e| error("checkpoint_identity", e.to_string(), 2))?;
        for x in [
            item.started_s,
            item.duration_s,
            item.direction[0],
            item.direction[1],
            item.direction[2],
        ] {
            sink.0.update(x.to_bits().to_le_bytes());
        }
        if let Some(p) = &item.profile {
            sink.0.update([1]);
            sink.0.update(p.length_mm.to_bits().to_le_bytes());
            sink.0.update(p.duration_s.to_bits().to_le_bytes());
            sink.0.update((p.phases.len() as u64).to_le_bytes());
            for phase in &p.phases {
                for x in [
                    phase.seconds,
                    phase.entry_mm_s,
                    phase.exit_mm_s,
                    phase.distance_mm,
                ] {
                    sink.0.update(x.to_bits().to_le_bytes());
                }
            }
        } else {
            sink.0.update([0]);
        }
    }
    serde_json::to_writer(
        &mut sink,
        &(&t.unresolved, &t.issues, t.complete, t.known_time_s),
    )
    .map_err(|e| error("checkpoint_identity", e.to_string(), 2))?;
    Ok(crate::evidence::hex_lower(&sink.0.finalize()))
}
