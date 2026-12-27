//! FS08 offline native composition. Every path comes from FS04/05/06; scheduling
//! and physical command lowering are delegated to FS07 and FS03 respectively.
//! No external engine or printer transport is reachable from this module.
mod compose;
pub mod diff;
mod package;
mod policy;
mod quality;
pub(crate) mod resolver;
mod run;
pub mod svg;

pub use compose::{
    NativeBridgeRequest, NativeExecution, PlateProducts, PreparedNative, PreparedPlate, compose,
    compose_plate, compose_with_auxiliary, compose_with_bridge,
};
pub(crate) use package::ReadAdmission;

pub use package::{
    PackageInspection, PlatePackageBinding, ReaderResources, ReopenedNative, inspect_package,
    inspect_package_with_resources, read_limits, read_package, read_package_with_resources,
    read_package_with_resources_checked, read_reader_resources, verify_package,
    with_replayed_package,
};
pub use policy::NativePolicy;
pub use quality::{LayerAcceptance, QualityBounds, evaluate_layer as evaluate_layer_quality};
pub use run::{RunOptions, RunOutcome, run, run_plate, run_with_bridge};

use crate::{deposition as d, lowering as l, manufacturing as m, planar as p};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub hint: String,
    pub attempt: Option<PathBuf>,
}
impl std::fmt::Display for NativeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for NativeFailure {}
pub type Result<T> = std::result::Result<T, NativeFailure>;
fn fail(code: &str, message: impl Into<String>, exit_code: i32) -> NativeFailure {
    NativeFailure { code: code.into(), message: message.into(), exit_code,
        hint: "Retain this immutable attempt; inspect the named gate and exact inputs before creating a new native attempt. External routes must be selected explicitly.".into(), attempt: None }
}
impl From<m::ManufacturingFailure> for NativeFailure {
    fn from(e: m::ManufacturingFailure) -> Self {
        let mut error = fail(&e.code, e.message, e.exit_code);
        error.hint = e.hint;
        error
    }
}
impl From<d::DepositionFailure> for NativeFailure {
    fn from(e: d::DepositionFailure) -> Self {
        fail(&e.code, e.message, e.exit_code)
    }
}
impl From<l::LoweringFailure> for NativeFailure {
    fn from(e: l::LoweringFailure) -> Self {
        fail(&e.code, e.message, e.exit_code)
    }
}
impl From<p::PlanarError> for NativeFailure {
    fn from(e: p::PlanarError) -> Self {
        let exit = match e.code.as_str() {
            "interrupted" | "cancelled" => 130,
            "request_changed" | "stale_hash" | "stale_source" | "binding_changed"
            | "spec_changed" => 5,
            _ => 1,
        };
        fail(&e.code, e.message, exit)
    }
}

#[cfg(test)]
mod planar_exit_tests {
    use super::{NativeFailure, p};

    #[test]
    fn changed_bound_source_or_binding_is_a_conflict_but_ordinary_gates_stay_gates() {
        for code in ["stale_source", "binding_changed", "spec_changed"] {
            let error = NativeFailure::from(p::error(code, "changed original input"));
            assert_eq!(error.code, code);
            assert_eq!(error.message, "changed original input");
            assert_eq!(error.exit_code, 5, "{code}");
        }
        for code in ["plate_binding", "plate_intersection", "resource_budget"] {
            let error = NativeFailure::from(p::error(code, "ordinary gate"));
            assert_eq!(error.code, code);
            assert_eq!(error.exit_code, 1, "{code}");
        }
    }
}
impl From<crate::walls::WallError> for NativeFailure {
    fn from(e: crate::walls::WallError) -> Self {
        fail(&e.code, e.message, 1)
    }
}
fn io(e: std::io::Error) -> NativeFailure {
    fail(
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            "publication_conflict"
        } else {
            "io_error"
        },
        e.to_string(),
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            5
        } else {
            3
        },
    )
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gate {
    pub stage: String,
    pub code: String,
    pub message: String,
}
impl Gate {
    fn new(stage: &str, code: &str, message: impl Into<String>) -> Self {
        Self {
            stage: stage.into(),
            code: code.into(),
            message: message.into(),
        }
    }
}
/// Crate version identity of the native route; no source text is hashed.
pub fn implementation_identity() -> String {
    crate::evidence::implementation_identity("native_slice")
}

/// Serialize one stage product once and hand its bytes to the retention sink.
/// The size is the caller's to report; there is no document allowance and no
/// second serialization. Deadline and cancellation are checked around it.
fn retain_stage<T: Serialize>(
    name: &str,
    value: &T,
    budget: &mut p::WorkBudget,
    sink: &mut impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<()> {
    budget.checkpoint()?;
    let bytes = serde_json::to_vec(value)
        .map_err(|error| fail("invalid_document", error.to_string(), 2))?;
    budget.charge(bytes.len() as u64, 0)?;
    sink(name, &bytes)?;
    budget.checkpoint()?;
    Ok(())
}
