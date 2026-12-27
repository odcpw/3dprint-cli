//! Bounded offline process search. Results are software comparisons, never print authority.
//! Donor edits are deliberately a restricted hybrid route; native intent stays immutable.
pub mod bound_donor;
pub mod cli;
pub mod donor;
pub mod flow;
pub mod native;
pub mod native_search;
pub mod search;
pub mod simulator;
pub mod timing;
pub mod worker;
pub use search::*;

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OptimizationFailure {
    pub code: String,
    pub message: String,
}
impl fmt::Display for OptimizationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for OptimizationFailure {}
pub(crate) fn fail(code: &str, message: impl Into<String>) -> OptimizationFailure {
    OptimizationFailure {
        code: code.into(),
        message: message.into(),
    }
}
pub(crate) fn hash<T: Serialize>(value: &T) -> Result<String, OptimizationFailure> {
    crate::manufacturing::canonical_hash(value).map_err(|e| fail(&e.code, e.message))
}

/// Count serialization without allocating a second full copy. The writer stops
/// at the retention allowance rather than accepting an arbitrarily large report.
pub(crate) fn serialized_size<T: Serialize>(
    value: &T,
    limit: usize,
) -> Result<usize, OptimizationFailure> {
    struct Counter {
        used: usize,
        limit: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.used = self
                .used
                .checked_add(buf.len())
                .filter(|n| *n <= self.limit)
                .ok_or_else(|| std::io::Error::other("retention allowance exceeded"))?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Counter { used: 0, limit };
    serde_json::to_writer(&mut writer, value)
        .map_err(|e| fail("retention_budget", e.to_string()))?;
    Ok(writer.used)
}
impl From<crate::deposition::DepositionFailure> for OptimizationFailure {
    fn from(e: crate::deposition::DepositionFailure) -> Self {
        fail(&e.code, e.message)
    }
}
