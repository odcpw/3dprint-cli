//! Cooperative deadline and cancellation for the native route.
//!
//! `WorkBudget` used to be a per-allocation accounting ledger: every producer
//! charged an estimated byte and work count for each clone, hash and polygon
//! call, and any estimate that outran the declared `memory_bytes` refused the
//! whole run with `resource_budget` (the "allocation allowance" refusals that
//! stopped the body under the corpus-frozen 2 GiB declaration while the
//! process used 150 MiB). Those estimates were never an operating-system
//! memory bound and never matched the real footprint.
//!
//! The budget now enforces exactly three caller-facing limits:
//!
//! - the declared wall-time deadline (`wall_time_seconds`), checked at every
//!   checkpoint and carried into the polygon backend;
//! - cooperative cancellation (`cancel`, `cancellation_handle`);
//! - the declared input bound (`max_input_bytes`) for INPUT files read by the
//!   mesh and profile readers (`input`).
//!
//! `charge`, `temporary`, `metadata` and the other accounting entry points are
//! kept so that the ~1,200 producer call sites keep compiling; they still
//! count what the caller reports, but the counters are observations that
//! never refuse. Memory is bounded by the caller's process limits (the build
//! wrapper's `MemoryMax`), not by this struct.
use super::{Result, error};
use crate::manufacturing::ResourceBudget;
use serde::Serialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct WorkBudget {
    started: Instant,
    duration: Duration,
    input_left: u64,
    completed_source_document_bytes: u64,
    /// Reported estimates only; see the module documentation.
    charged_bytes: u64,
    charged_work: u64,
    cancelled: Arc<AtomicBool>,
}

impl WorkBudget {
    pub fn new(resources: &ResourceBudget) -> Result<Self> {
        Self::with_work_limit(resources, resources.memory_bytes.saturating_mul(8))
    }
    /// The work limit is accepted for source compatibility and reported back
    /// through `backend_allowance`'s first field as an unbounded allowance; it
    /// no longer refuses any operation.
    pub fn with_work_limit(resources: &ResourceBudget, max_work: u64) -> Result<Self> {
        if resources.memory_bytes == 0
            || resources.max_input_bytes == 0
            || resources.wall_time_seconds == 0
            || max_work == 0
        {
            return Err(error(
                "resource_budget",
                "Positive memory, input, time and work allowances required.",
            ));
        }
        let started = Instant::now();
        let duration = Duration::from_secs(resources.wall_time_seconds);
        if started.checked_add(duration).is_none() {
            return Err(error(
                "resource_budget",
                "Wall-time deadline exceeds the host clock range.",
            ));
        }
        Ok(Self {
            started,
            duration,
            input_left: resources.max_input_bytes,
            completed_source_document_bytes: 0,
            charged_bytes: 0,
            charged_work: 0,
            cancelled: Arc::new(AtomicBool::new(false)),
        })
    }
    /// Actual parser bytes in completed aggregate source-read scopes. Nested
    /// validators share a scope and are counted once. This is observation,
    /// never an input or allocation credit.
    pub fn completed_source_document_bytes(&self) -> u64 {
        self.completed_source_document_bytes
    }
    pub(crate) fn record_completed_source_documents(&mut self, bytes: u64) -> Result<()> {
        self.completed_source_document_bytes = self
            .completed_source_document_bytes
            .checked_add(bytes)
            .ok_or_else(|| error("resource_budget", "Source-read observation overflow"))?;
        Ok(())
    }
    /// Bytes the producers reported through `charge`/`metadata`. A reported
    /// number for diagnostics; it bounds nothing.
    pub fn reported_bytes(&self) -> u64 {
        self.charged_bytes
    }
    /// Work units the producers and the polygon backend reported. Diagnostic.
    pub fn reported_work(&self) -> u64 {
        self.charged_work
    }
    pub fn cancel(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    /// The same cancellation flag is observed inside the polygon backend.
    pub fn cancellation_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }
    /// Work allowance, deadline and cancellation flag for the polygon backend.
    /// The work allowance is unbounded: only the deadline and the flag stop a
    /// backend call.
    pub(crate) fn backend_allowance(&self) -> (u64, Instant, Arc<AtomicBool>) {
        (u64::MAX, self.started + self.duration, self.cancellation_handle())
    }
    /// Carry an earlier admission deadline into all subsequent work and polygon
    /// backend calls. This can only shorten time; it preserves the original
    /// start, the input counter and the cancellation signal. An expired
    /// deadline leaves this budget expired.
    pub(crate) fn tighten_deadline(&mut self, deadline: Instant) -> Result<()> {
        self.duration = self
            .duration
            .min(deadline.saturating_duration_since(self.started));
        self.checkpoint()
    }
    /// Record work the backend performed, then re-check deadline and
    /// cancellation so that a backend stop surfaces as the typed refusal.
    pub(crate) fn settle_backend_work(&mut self, consumed: u64) -> Result<()> {
        self.charged_work = self.charged_work.saturating_add(consumed);
        self.checkpoint()
    }
    pub fn checkpoint(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(error(
                "cancelled",
                "Section work cancelled; no partial printable region returned.",
            ));
        }
        if self.started.elapsed() >= self.duration {
            return Err(error(
                "resource_budget",
                "Section wall-time allowance exhausted.",
            ));
        }
        Ok(())
    }
    /// Kept for callers that chose a construction by allowance; every
    /// construction is admitted now. Deadline and cancellation still refuse.
    pub(crate) fn admits_temporary_bytes(&self, _bytes: u64) -> Result<bool> {
        self.checkpoint()?;
        Ok(true)
    }
    /// There is no live allocation allowance; callers that computed a retained
    /// size as a difference of two readings get zero.
    pub(crate) fn available_bytes(&self) -> Result<u64> {
        self.checkpoint()?;
        Ok(u64::MAX)
    }
    /// Deadline and cancellation check; the byte and work numbers are recorded
    /// as reported estimates and never refuse.
    pub(crate) fn charge(&mut self, bytes: u64, work: u64) -> Result<()> {
        self.checkpoint()?;
        self.charged_bytes = self.charged_bytes.saturating_add(bytes);
        self.charged_work = self.charged_work.saturating_add(work);
        Ok(())
    }
    /// Drop a retained value. Nothing is refunded because nothing was reserved.
    pub(crate) fn discard_retained<T>(&mut self, value: T, _reserved_bytes: u64) -> Result<()> {
        drop(value);
        Ok(())
    }
    /// Run an operation whose temporaries die before return. The callback's
    /// second tuple field (the escaping capacity) is accepted for source
    /// compatibility and ignored; only deadline and cancellation are checked.
    pub(crate) fn temporary<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<(T, u64)>,
    ) -> Result<T> {
        self.checkpoint()?;
        let (output, _retained) = operation(self)?;
        Ok(output)
    }
    /// The one byte bound that survives: INPUT files (meshes, profiles, the
    /// 3MF model member) must fit the declared `max_input_bytes`.
    pub(crate) fn input(&mut self, bytes: u64) -> Result<()> {
        self.checkpoint()?;
        if bytes > self.input_left {
            return Err(error(
                "resource_budget",
                "Geometry input/expanded XML exceeds remaining byte allowance.",
            ));
        }
        self.input_left -= bytes;
        Ok(())
    }
    /// Formerly serialized `value` to count retained-metadata bytes at 16x.
    /// Now a deadline and cancellation check; nothing is serialized.
    pub(crate) fn metadata<T: Serialize>(&mut self, _value: &T) -> Result<()> {
        self.checkpoint()
    }
    /// Formerly reserved canonical-JSON scratch at 128x. Now a checkpoint.
    pub(crate) fn canonical_json_scratch<T: Serialize>(&mut self, _value: &T) -> Result<()> {
        self.checkpoint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn resources(seconds: u64) -> ResourceBudget {
        ResourceBudget {
            memory_bytes: 1000,
            max_candidates: 1,
            max_input_bytes: 1000,
            wall_time_seconds: seconds,
        }
    }

    #[test]
    fn bytes_and_work_never_refuse_but_are_reported() {
        let mut b = WorkBudget::with_work_limit(&resources(3600), 1).unwrap();
        b.charge(u64::MAX / 2, 5).unwrap();
        b.charge(u64::MAX / 2, 5).unwrap();
        b.metadata(&vec![0u8; 1 << 20]).unwrap();
        b.canonical_json_scratch(&vec![0u8; 1 << 20]).unwrap();
        assert!(b.admits_temporary_bytes(u64::MAX).unwrap());
        let value = b
            .temporary(|b| {
                b.charge(1 << 40, 1 << 40)?;
                Ok((vec![7u8; 16], u64::MAX))
            })
            .unwrap();
        b.discard_retained(value, u64::MAX).unwrap();
        b.settle_backend_work(u64::MAX).unwrap();
        assert!(b.reported_work() > 10);
        assert_eq!(b.reported_bytes(), u64::MAX);
        assert_eq!(b.backend_allowance().0, u64::MAX);
        b.checkpoint().unwrap();
    }

    #[test]
    fn input_bound_still_refuses_and_is_consumed_cumulatively() {
        let mut b = WorkBudget::new(&resources(3600)).unwrap();
        b.input(600).unwrap();
        b.input(400).unwrap();
        let refused = b.input(1).unwrap_err();
        assert_eq!(refused.code, "resource_budget");
        assert!(refused.message.contains("input"));
        b.charge(1 << 40, 0).unwrap();
    }

    #[test]
    fn deadline_and_cancellation_refuse_everywhere_and_reach_the_backend() {
        let mut b = WorkBudget::new(&resources(3600)).unwrap();
        let start = b.started;
        let deadline = start + Duration::from_secs(1800);
        b.tighten_deadline(deadline).unwrap();
        let (_, backend_deadline, signal) = b.backend_allowance();
        assert_eq!(backend_deadline, deadline);
        b.tighten_deadline(start + Duration::from_secs(7200)).unwrap();
        assert_eq!(b.backend_allowance().1, deadline, "can only shorten");
        assert_eq!(
            b.tighten_deadline(Instant::now()).unwrap_err().code,
            "resource_budget"
        );
        assert_eq!(b.checkpoint().unwrap_err().code, "resource_budget");
        assert_eq!(b.charge(0, 0).unwrap_err().code, "resource_budget");
        assert_eq!(b.metadata(&1).unwrap_err().code, "resource_budget");
        assert_eq!(
            b.temporary(|_| Ok(((), 0))).unwrap_err().code,
            "resource_budget"
        );
        assert_eq!(b.input(1).unwrap_err().code, "resource_budget");
        assert_eq!(b.settle_backend_work(1).unwrap_err().code, "resource_budget");
        drop(signal);

        let mut cancelled = WorkBudget::new(&resources(3600)).unwrap();
        let signal = cancelled.cancellation_handle();
        assert!(Arc::ptr_eq(&signal, &cancelled.backend_allowance().2));
        cancelled.cancel();
        assert_eq!(cancelled.checkpoint().unwrap_err().code, "cancelled");
        assert_eq!(cancelled.charge(0, 0).unwrap_err().code, "cancelled");
        assert_eq!(cancelled.input(1).unwrap_err().code, "cancelled");
        assert_eq!(
            cancelled.settle_backend_work(3).unwrap_err().code,
            "cancelled"
        );
        assert_eq!(cancelled.reported_work(), 3, "backend work is still recorded");
        assert_eq!(
            cancelled.temporary(|_| Ok(((), 0))).unwrap_err().code,
            "cancelled"
        );
        let expired_signal = signal.load(Ordering::Relaxed);
        assert!(expired_signal);
    }

    #[test]
    fn zero_allowances_are_still_typed_construction_refusals() {
        for broken in [
            ResourceBudget {
                memory_bytes: 0,
                ..resources(1)
            },
            ResourceBudget {
                max_input_bytes: 0,
                ..resources(1)
            },
            ResourceBudget {
                wall_time_seconds: 0,
                ..resources(1)
            },
        ] {
            assert_eq!(
                WorkBudget::new(&broken).unwrap_err().code,
                "resource_budget"
            );
        }
        assert_eq!(
            WorkBudget::with_work_limit(&resources(1), 0)
                .unwrap_err()
                .code,
            "resource_budget"
        );
    }
}
