//! Observational wall costs of actual native work; never simulation/print time.
//! Fixed fields and fixed-width decimal u64 strings keep both storage and JSON
//! size independent of clock readings. No phase list, event labels or timestamps.
//! Overlapping totals are explicit: task_execute includes its named child phases;
//! total includes parent transport and the entire child lifecycle. Do not sum them.
use serde::{Deserialize, Serialize};
use std::time::Instant;

mod decimal {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("{value:020}"))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.len() != 20 || !value.bytes().all(|c| c.is_ascii_digit()) {
            return Err(D::Error::custom("Expected 20 decimal digits"));
        }
        value.parse().map_err(D::Error::custom)
    }
}

/// Saturation is disclosed and never changes a decision or returns an error.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counter(#[serde(with = "decimal")] pub u64);
impl Counter {
    fn add(&mut self, value: u64, saturated: &mut Counter) {
        let (sum, overflow) = self.0.overflowing_add(value);
        self.0 = if overflow { u64::MAX } else { sum };
        if overflow {
            saturated.0 = 1;
        }
    }
}

/// calls counts returned operations (including errors), not killed unfinished
/// phases. failed normally means Result::Err; child_lifecycle counts any
/// unsuccessful exit/spawn/wait/kill, and total counts any non-Complete reply.
/// Neither denotes hard/unknown geometry or model gates.
/// A child killed before replying has no trustworthy phase observations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phase {
    pub calls: Counter,
    pub failed: Counter,
    pub elapsed_ns: Counter,
    pub saturated: Counter,
}
impl Phase {
    pub(crate) fn record(&mut self, start: Instant, failed: bool) {
        let nanos = start.elapsed().as_nanos();
        if nanos > u128::from(u64::MAX) {
            self.saturated.0 = 1;
        }
        self.calls.add(1, &mut self.saturated);
        self.failed.add(u64::from(failed), &mut self.saturated);
        self.elapsed_ns
            .add(nanos.min(u128::from(u64::MAX)) as u64, &mut self.saturated);
    }
    pub(crate) fn measure<T, E>(&mut self, f: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let start = Instant::now();
        let result = f();
        self.record(start, result.is_err());
        result
    }
    fn merge(&mut self, other: Self) {
        self.saturated.0 |= other.saturated.0;
        self.calls.add(other.calls.0, &mut self.saturated);
        self.failed.add(other.failed.0, &mut self.saturated);
        self.elapsed_ns.add(other.elapsed_ns.0, &mut self.saturated);
    }
}

/// Successful emitted simulator returns by audit route. A preparation/Engine
/// error stays in emitted_simulation.failed and is not classified here. Missing
/// observations on killed children remain missing, as for all phase counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditReturns {
    pub reused: Counter,
    pub cold: Counter,
    pub saturated: Counter,
}
impl AuditReturns {
    pub(crate) fn record(&mut self, disposition: crate::lowering::AuditReuseDisposition) {
        match disposition {
            crate::lowering::AuditReuseDisposition::ReusedImmutableAudit => &mut self.reused,
            crate::lowering::AuditReuseDisposition::ColdAudit => &mut self.cold,
        }
        .add(1, &mut self.saturated);
    }
    fn merge(&mut self, other: Self) {
        self.saturated.0 |= other.saturated.0;
        self.reused.add(other.reused.0, &mut self.saturated);
        self.cold.add(other.cold.0, &mut self.saturated);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildPhases {
    pub task_decode: Phase,
    pub task_execute: Phase,
    /// Full checked FS08 archive reading/replay; no FS08 subphase attribution.
    pub package_replay: Phase,
    pub package_bind: Phase,
    /// Full FS08 composition including its stage serialization/identity callback.
    pub native_compose: Phase,
    /// Separate final-byte re-audit after compose, or before evaluation. Audits
    /// performed internally by FS08/FS09 remain inside their inclusive phases.
    pub final_audit: Phase,
    /// Separate native command accounting; evaluation also includes assessment.
    pub commanded_flow: Phase,
    /// Each includes actual FS09 preparation, timing, physics and report building.
    pub direct_simulation: Phase,
    pub emitted_simulation: Phase,
    pub emitted_audit_returns: AuditReturns,
    /// Layer gate entry, including both preparations and actual FS07 projection
    /// when its immutable scope prerequisites allow them; early Unknown returns
    /// are still calls, not evidence that any layer was checked.
    pub layer_projection: Phase,
}
impl ChildPhases {
    fn merge(&mut self, other: Self) {
        self.task_decode.merge(other.task_decode);
        self.task_execute.merge(other.task_execute);
        self.package_replay.merge(other.package_replay);
        self.package_bind.merge(other.package_bind);
        self.native_compose.merge(other.native_compose);
        self.final_audit.merge(other.final_audit);
        self.commanded_flow.merge(other.commanded_flow);
        self.direct_simulation.merge(other.direct_simulation);
        self.emitted_simulation.merge(other.emitted_simulation);
        self.emitted_audit_returns
            .merge(other.emitted_audit_returns);
        self.layer_projection.merge(other.layer_projection);
    }
}

/// Aggregates exactly the worker invocations admitted by this campaign. Errors,
/// timeouts and cancellations remain counted even without child observations.
/// `child_profiles_received < children_started` explicitly leaves child costs
/// unknown; zero calls is not zero cost for those missing observations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerObservation {
    pub total: Phase,
    pub request_encode: Phase,
    /// Spawn through reap, including startup, task decode/execute/output and
    /// parent polling latency. It is NOT a worker-startup measurement. failed
    /// counts non-successful exits, spawn/wait errors, cancellation and kills.
    pub child_lifecycle: Phase,
    pub reply_decode: Phase,
    pub children_started: Counter,
    pub child_profiles_received: Counter,
    pub completed: Counter,
    pub failed: Counter,
    pub timeout: Counter,
    pub cancelled: Counter,
    pub runner_errors: Counter,
    pub saturated: Counter,
    pub child: ChildPhases,
}
impl WorkerObservation {
    pub(crate) fn merge(&mut self, other: Self) {
        self.total.merge(other.total);
        self.request_encode.merge(other.request_encode);
        self.child_lifecycle.merge(other.child_lifecycle);
        self.reply_decode.merge(other.reply_decode);
        self.saturated.0 |= other.saturated.0;
        for (a, b) in [
            (&mut self.children_started, other.children_started),
            (
                &mut self.child_profiles_received,
                other.child_profiles_received,
            ),
            (&mut self.completed, other.completed),
            (&mut self.failed, other.failed),
            (&mut self.timeout, other.timeout),
            (&mut self.cancelled, other.cancelled),
            (&mut self.runner_errors, other.runner_errors),
        ] {
            a.add(b.0, &mut self.saturated);
        }
        self.child.merge(other.child);
    }
}

/// Stable description accompanies retained observations, including run summaries.
pub const SCOPE: &str = "Observational monotonic wall time in nanoseconds, encoded as fixed-width decimal u64 strings. Not simulated print time or a decision input. Completed/failed count operation returns, never feasibility. total includes parent transport/child lifecycle; child.task_execute includes named child phases. Do not sum inclusive timings. Missing child profiles leave their phase costs unknown. The report.json artifact SHA is per-run because it binds these observations; deterministic search, decision and product identities exclude them.";
#[derive(Serialize)]
pub struct CampaignMeta {
    pub phase_timing_scope: &'static str,
    pub worker_observation: WorkerObservation,
}
impl Default for CampaignMeta {
    fn default() -> Self {
        Self {
            phase_timing_scope: SCOPE,
            worker_observation: WorkerObservation::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_values_do_not_change_wire_size_and_overflow_is_disclosed() {
        let empty = WorkerObservation::default();
        let mut full = empty;
        full.total = Phase {
            calls: Counter(u64::MAX),
            failed: Counter(u64::MAX),
            elapsed_ns: Counter(u64::MAX),
            saturated: Counter(1),
        };
        full.child.task_execute = full.total;
        full.child.emitted_audit_returns = AuditReturns {
            reused: Counter(u64::MAX),
            cold: Counter(u64::MAX),
            saturated: Counter(1),
        };
        full.children_started = Counter(u64::MAX);
        full.completed = Counter(u64::MAX);
        let size = serde_json::to_vec(&empty).unwrap().len();
        assert!(size < 8192);
        assert_eq!(size, serde_json::to_vec(&full).unwrap().len());
        let bytes = serde_json::to_vec(&full).unwrap();
        assert_eq!(
            full,
            serde_json::from_slice::<WorkerObservation>(&bytes).unwrap()
        );
        // Worker meta is decoded from a Value, not a borrowed JSON slice.
        assert_eq!(
            full,
            serde_json::from_value::<WorkerObservation>(serde_json::to_value(full).unwrap())
                .unwrap()
        );
        let copy = full;
        full.merge(copy);
        assert_eq!(full.total.elapsed_ns.0, u64::MAX);
        assert_eq!(full.total.saturated.0, 1);
        assert_eq!(full.saturated.0, 1);
        assert_eq!(full.child.emitted_audit_returns.reused.0, u64::MAX);
        assert_eq!(full.child.emitted_audit_returns.cold.0, u64::MAX);
        assert_eq!(full.child.emitted_audit_returns.saturated.0, 1);
        assert_eq!(size, serde_json::to_vec(&full).unwrap().len());
        assert!(std::mem::size_of::<WorkerObservation>() < 1024);
        assert_eq!(super::super::serialized_size(&full, size).unwrap(), size);
        assert_eq!(
            super::super::serialized_size(&full, size - 1)
                .unwrap_err()
                .code,
            "retention_budget"
        );
        assert_eq!(
            super::super::serialized_size(&empty, size - 1)
                .unwrap_err()
                .code,
            "retention_budget"
        );
    }
}
