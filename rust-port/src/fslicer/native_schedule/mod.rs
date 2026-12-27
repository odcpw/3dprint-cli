//! FS07 fixed-axis native scheduling. Controlled and unverified envelopes
//! retain their distinct scope; results establish algorithm behavior only. No Q2 dimensions or physical eligibility are inferred.
mod clearance;
mod layers;
pub use layers::{PreparedLayer, PreparedLayerTiming, time_execution_layers, time_native_layers};
mod lowering;
pub use lowering::{apply_to_execution, audit_execution, audit_operating};
mod planner;
mod startup;
mod timing;
mod types;
use crate::{deposition as d, evidence, manufacturing as m, planar as p};
pub use clearance::{check_motion, swept_box_intersects};
pub(crate) use planner::{command_feed, emitted_feed};
pub use planner::{schedule, verify};
use serde::Serialize;
pub use startup::{StartupOccupancy, startup_occupancy};
pub use timing::time_events;
pub use types::*;

/// Crate version identity of the scheduler; no source text is hashed.
pub fn implementation_sha256() -> String {
    evidence::implementation_identity("native_schedule")
}
fn hash(v: &impl Serialize, b: &mut p::WorkBudget) -> p::Result<String> {
    m::canonical_hash_bounded(v, b)
}

fn distance(a: d::PointMm, z: d::PointMm) -> f64 {
    (0..3)
        .map(|i| (z.0[i] - a.0[i]).powi(2))
        .sum::<f64>()
        .sqrt()
}
fn positive(x: f64) -> bool {
    x.is_finite() && x > 0.
}
fn nonnegative(x: f64) -> bool {
    x.is_finite() && x >= 0.
}

// Allocation-free retained-output bound, using the same conservative typed
// metadata factor as WorkBudget. Count work is metered; no JSON tree is built.
fn retained_bytes(v: &impl Serialize, b: &mut p::WorkBudget) -> p::Result<u64> {
    struct Counter<'a> {
        bytes: u64,
        budget: &'a mut p::WorkBudget,
    }
    impl std::io::Write for Counter<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.budget
                .charge(0, bytes.len() as u64 / 64 + 1)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            self.bytes = self
                .bytes
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| std::io::Error::other("count overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Counter {
        bytes: 0,
        budget: b,
    };
    serde_json::to_writer(&mut count, v).map_err(|e| p::error("resource_budget", e.to_string()))?;
    count
        .bytes
        .checked_mul(16)
        .ok_or_else(|| p::error("resource_budget", "Retained count overflow"))
}
