//! Shared, cumulative resource accounting for native model measurements.
//!
//! Geometry consumed by measurement kernels is in world millimetres. The borrowed
//! `ModelAsset` is owned and accounted for by its caller; a kernel admits every
//! new owned buffer before allocating it and releases transient charges when the
//! corresponding allocation is dropped. Reports retain their charges in `Work`.

use super::mesh::{ModelError, ModelResult};
use serde::{Deserialize, Serialize};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn error(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut error = ModelError::new(code, message, exit);
    error.field = Some(field.to_owned());
    error.hint = "Correct the located input or supply an explicit sufficient measurement budget, then retry against the same bound model.".into();
    error
}

pub fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    error("measure_invalid_input", field, message, 2)
}

pub fn budget(field: &str, message: impl Into<String>) -> ModelError {
    error("measure_budget_exceeded", field, message, 2)
}

fn cancelled() -> ModelError {
    error(
        "measure_cancelled",
        "cancellation",
        "Measurement was cancelled",
        130,
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MeasureLimits {
    /// New retained and transient measurement buffers. Borrowed model input is excluded.
    pub max_bytes: u64,
    /// One aggregate allowance shared by all child kernels and samples.
    pub max_work_steps: u64,
    pub max_elapsed_ms: u64,
    pub max_samples: usize,
    pub max_examples: usize,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}

impl Default for MeasureLimits {
    fn default() -> Self {
        Self {
            max_bytes: 1024 * 1024 * 1024,
            max_work_steps: 200_000_000,
            max_elapsed_ms: 30_000,
            max_samples: 256,
            max_examples: 32,
            cancellation: None,
        }
    }
}

/// A single accounting context passed through a composite measurement. Counts
/// remain charged until the owner drops the corresponding output or scratch and
/// calls `release`. A caller must never release more than it admitted.
pub struct Work<'a> {
    limits: &'a MeasureLimits,
    started: Instant,
    steps: u64,
    resident: u64,
    peak: u64,
}

impl<'a> Work<'a> {
    pub fn new(limits: &'a MeasureLimits) -> ModelResult<Self> {
        for (field, value) in [
            ("limits.max_bytes", limits.max_bytes),
            ("limits.max_work_steps", limits.max_work_steps),
            ("limits.max_elapsed_ms", limits.max_elapsed_ms),
        ] {
            if value == 0 {
                return Err(invalid(field, "Limit must be positive"));
            }
        }
        if limits.max_bytes > isize::MAX as u64 {
            return Err(invalid(
                "limits.max_bytes",
                "Limit exceeds the maximum addressable allocation",
            ));
        }
        if limits.max_samples == 0 {
            return Err(invalid("limits.max_samples", "Limit must be positive"));
        }
        if limits.max_samples > isize::MAX as usize {
            return Err(invalid(
                "limits.max_samples",
                "Limit exceeds the maximum addressable sample count",
            ));
        }
        if limits.max_examples == 0 {
            return Err(invalid("limits.max_examples", "Limit must be positive"));
        }
        if limits.max_examples > isize::MAX as usize {
            return Err(invalid(
                "limits.max_examples",
                "Limit exceeds the maximum addressable example count",
            ));
        }
        let work = Self {
            limits,
            started: Instant::now(),
            steps: 0,
            resident: 0,
            peak: 0,
        };
        work.check()?;
        Ok(work)
    }

    pub fn limits(&self) -> &MeasureLimits {
        self.limits
    }

    /// Cancellation and elapsed time are checked even when a caller requests
    /// zero work. Child queries should call this before reporting success.
    pub fn check(&self) -> ModelResult<()> {
        self.remaining_ms().map(|_| ())
    }

    pub fn remaining_ms(&self) -> ModelResult<u64> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(cancelled());
        }
        let deadline = Duration::from_millis(self.limits.max_elapsed_ms);
        let elapsed = self.started.elapsed();
        let remaining = deadline
            .checked_sub(elapsed)
            .ok_or_else(|| budget("limits.max_elapsed_ms", "Measurement deadline was exceeded"))?;
        if remaining.is_zero() {
            return Err(budget(
                "limits.max_elapsed_ms",
                "Measurement deadline was exceeded",
            ));
        }
        // Round a positive fractional millisecond up. A nested child must get
        // a positive allowance while the parent deadline remains live.
        let whole = u64::try_from(remaining.as_millis()).map_err(|_| {
            budget(
                "limits.max_elapsed_ms",
                "Remaining time is not representable",
            )
        })?;
        Ok(whole + u64::from(remaining.subsec_nanos() % 1_000_000 != 0))
    }

    pub fn step(&mut self, n: u64) -> ModelResult<()> {
        self.check()?;
        let next = self
            .steps
            .checked_add(n)
            .filter(|steps| *steps <= self.limits.max_work_steps)
            .ok_or_else(|| budget("limits.max_work_steps", "Measurement work limit exceeded"))?;
        self.steps = next;
        Ok(())
    }

    pub fn admit(&mut self, bytes: u64) -> ModelResult<()> {
        self.check()?;
        let next = self
            .resident
            .checked_add(bytes)
            .filter(|resident| *resident <= self.limits.max_bytes)
            .ok_or_else(|| budget("limits.max_bytes", "Measurement byte limit exceeded"))?;
        self.resident = next;
        self.peak = self.peak.max(next);
        Ok(())
    }

    pub fn release(&mut self, bytes: u64) {
        assert!(
            bytes <= self.resident,
            "measurement resource accounting released unadmitted bytes"
        );
        self.resident -= bytes;
    }

    /// Admit vector storage before allocation. On an allocator refusal, undo
    /// the admission. Charge actual capacity if the allocator returns more than
    /// requested. The caller keeps the charge until the vector is dropped.
    pub fn vec<T>(&mut self, capacity: usize) -> ModelResult<Vec<T>> {
        let width = u64::try_from(size_of::<T>())
            .map_err(|_| budget("limits.max_bytes", "Element size is not representable"))?;
        let requested = u64::try_from(capacity)
            .ok()
            .and_then(|count| count.checked_mul(width))
            .ok_or_else(|| budget("limits.max_bytes", "Vector byte count overflowed"))?;
        self.admit(requested)?;
        let mut value = Vec::new();
        if value.try_reserve_exact(capacity).is_err() {
            self.release(requested);
            return Err(budget("limits.max_bytes", "Vector allocation failed"));
        }
        let actual = u64::try_from(value.capacity())
            .ok()
            .and_then(|count| count.checked_mul(width))
            .ok_or_else(|| {
                self.release(requested);
                budget("limits.max_bytes", "Allocated vector capacity overflowed")
            })?;
        if actual > requested {
            if let Err(error) = self.admit(actual - requested) {
                self.release(requested);
                return Err(error);
            }
        }
        if let Err(error) = self.check() {
            self.release(actual);
            return Err(error);
        }
        Ok(value)
    }

    pub fn resident_bytes(&self) -> u64 {
        self.resident
    }

    pub fn peak_bytes(&self) -> u64 {
        self.peak
    }

    pub fn steps(&self) -> u64 {
        self.steps
    }

    pub fn bytes_left(&self) -> u64 {
        self.limits.max_bytes - self.resident
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_limits() -> MeasureLimits {
        MeasureLimits {
            max_bytes: 64,
            max_work_steps: 5,
            max_elapsed_ms: 10_000,
            max_samples: 2,
            max_examples: 1,
            cancellation: None,
        }
    }

    #[test]
    fn defaults_are_strict_and_cancellation_is_not_deserialized() {
        let limits: MeasureLimits = serde_json::from_str("{\"max_samples\":3}").unwrap();
        assert_eq!(limits.max_samples, 3);
        assert_eq!(limits.max_bytes, MeasureLimits::default().max_bytes);
        assert!(limits.cancellation.is_none());
        assert!(serde_json::from_str::<MeasureLimits>("{\"max_samplez\":3}").is_err());
        assert!(serde_json::from_str::<MeasureLimits>("{\"cancellation\":true}").is_err());
    }

    #[test]
    fn every_zero_limit_and_impossible_byte_limit_refuses() {
        let original = small_limits();
        for field in [
            "max_bytes",
            "max_work_steps",
            "max_elapsed_ms",
            "max_samples",
            "max_examples",
        ] {
            let mut limits = original.clone();
            match field {
                "max_bytes" => limits.max_bytes = 0,
                "max_work_steps" => limits.max_work_steps = 0,
                "max_elapsed_ms" => limits.max_elapsed_ms = 0,
                "max_samples" => limits.max_samples = 0,
                "max_examples" => limits.max_examples = 0,
                _ => unreachable!(),
            }
            let error = Work::new(&limits).err().unwrap();
            assert_eq!(error.code, "measure_invalid_input");
            let expected_field = format!("limits.{field}");
            assert_eq!(error.field.as_deref(), Some(expected_field.as_str()));
        }
        let mut limits = original;
        limits.max_bytes = u64::MAX;
        assert_eq!(
            Work::new(&limits).err().unwrap().field.as_deref(),
            Some("limits.max_bytes")
        );
        limits = small_limits();
        limits.max_samples = usize::MAX;
        assert_eq!(
            Work::new(&limits).err().unwrap().field.as_deref(),
            Some("limits.max_samples")
        );
        limits = small_limits();
        limits.max_examples = usize::MAX;
        assert_eq!(
            Work::new(&limits).err().unwrap().field.as_deref(),
            Some("limits.max_examples")
        );
    }

    #[test]
    fn composite_steps_refuse_without_reset_or_overflow() {
        let limits = small_limits();
        let mut work = Work::new(&limits).unwrap();
        work.step(2).unwrap();
        work.step(3).unwrap();
        let error = work.step(1).unwrap_err();
        assert_eq!(error.code, "measure_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("limits.max_work_steps"));
        assert_eq!(work.steps(), 5);
        assert_eq!(
            work.step(u64::MAX).unwrap_err().code,
            "measure_budget_exceeded"
        );
        assert_eq!(work.steps(), 5);
    }

    #[test]
    fn retained_and_transient_bytes_share_one_peak() {
        let limits = MeasureLimits {
            max_bytes: 1024,
            ..small_limits()
        };
        let mut work = Work::new(&limits).unwrap();
        work.admit(32).unwrap(); // retained report data
        let scratch = work.vec::<u64>(3).unwrap();
        assert!(scratch.capacity() >= 3);
        let scratch_bytes = (scratch.capacity() * size_of::<u64>()) as u64;
        assert_eq!(work.resident_bytes(), 32 + scratch_bytes);
        assert_eq!(work.peak_bytes(), 32 + scratch_bytes);
        assert_eq!(work.bytes_left(), 1024 - 32 - scratch_bytes);
        assert_eq!(
            work.admit(1025).unwrap_err().code,
            "measure_budget_exceeded"
        );
        assert_eq!(
            work.admit(u64::MAX).unwrap_err().code,
            "measure_budget_exceeded"
        );
        assert_eq!(work.resident_bytes(), 32 + scratch_bytes);
        drop(scratch);
        work.release(scratch_bytes);
        assert_eq!(work.resident_bytes(), 32);
        assert_eq!(work.peak_bytes(), 32 + scratch_bytes);
    }

    #[test]
    fn vector_budget_refusal_preserves_retained_bytes() {
        let limits = small_limits();
        let mut work = Work::new(&limits).unwrap();
        work.admit(8).unwrap();
        let error = work.vec::<u64>(8).unwrap_err();
        assert_eq!(error.code, "measure_budget_exceeded");
        assert_eq!(work.resident_bytes(), 8);
        assert_eq!(work.peak_bytes(), 8);
        assert_eq!(
            work.vec::<u64>(usize::MAX).unwrap_err().code,
            "measure_budget_exceeded"
        );
        assert_eq!(work.resident_bytes(), 8);
    }

    #[test]
    fn cancellation_and_deadline_refuse_before_accounting_changes() {
        let flag = Arc::new(AtomicBool::new(false));
        let limits = MeasureLimits {
            cancellation: Some(flag.clone()),
            ..small_limits()
        };
        let mut work = Work::new(&limits).unwrap();
        flag.store(true, Ordering::Relaxed);
        let error = work.step(1).unwrap_err();
        assert_eq!(error.code, "measure_cancelled");
        assert_eq!(error.exit_code, 130);
        assert_eq!(work.admit(1).unwrap_err().code, "measure_cancelled");
        assert_eq!(work.remaining_ms().unwrap_err().code, "measure_cancelled");
        assert_eq!((work.steps(), work.resident_bytes()), (0, 0));

        let limits = MeasureLimits {
            max_elapsed_ms: 100,
            ..small_limits()
        };
        let mut work = Work::new(&limits).unwrap();
        work.started = work
            .started
            .checked_sub(Duration::from_millis(200))
            .unwrap();
        assert_eq!(
            work.check().unwrap_err().field.as_deref(),
            Some("limits.max_elapsed_ms")
        );
        assert_eq!(work.step(1).unwrap_err().code, "measure_budget_exceeded");
        assert_eq!((work.steps(), work.resident_bytes()), (0, 0));
    }
}

pub mod artefact;
pub mod basic;
pub mod stability;
pub mod thickness;
pub mod wallmap;
pub mod fragile;
