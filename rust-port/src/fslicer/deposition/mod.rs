//! FS02: bounded, attributed deposition intent and ordered command observations.
//! Import is a nominal interpretation of explicit commands, not recovered design
//! intent, firmware execution, delivered volume, or physical gap measurement.
mod plate;
mod source;
pub(crate) use fail as source_failure;
pub use plate::{LocalIdentity, PlateBindings};
pub use source::{NativeManufacturingSource, NativeProfiles};
mod geometry;
mod import;
mod manufacturing;
mod plans;
mod purpose;
mod types;

pub use geometry::{attribute_events, validate_feature_mapping};
pub use import::{import_gcode, import_reader};
pub use manufacturing::manufacturing_bindings;
pub(crate) use manufacturing::manufacturing_bindings_with_budget;
pub use plans::{
    AuxiliaryAdmission, DepositionPlan, ObservedCommandPlan, ScheduleSource, ScheduledPlan,
    bead_area,
};
pub use purpose::{
    DeclaredPurpose, NativeGenerationRecipe, NativePathPurpose, NativePurposeAttribution,
    NativePurposeBinding,
};
pub use types::*;

use crate::{evidence, manufacturing as manufacturing_request};
use serde::{Deserialize, Serialize};
use std::{fmt, fs::File, io::Read, path::Path};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepositionFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub hint: String,
}
impl fmt::Display for DepositionFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for DepositionFailure {}
pub(crate) fn fail(code: &str, message: impl Into<String>) -> DepositionFailure {
    DepositionFailure {code:code.into(),message:message.into(),exit_code:match code { "stale_hash" => 5, "resource_budget" => 1, "cancelled" => 130, _ => 2 },
        hint:"Retain exact input identity, explicit known units/state, and revision-bound geometry selectors; correct the located input before retrying.".into()}
}
pub(super) fn finite(v: f64) -> bool {
    v.is_finite()
}
pub(super) fn positive(v: f64) -> bool {
    finite(v) && v > 0.0
}
pub(super) fn hash(value: &impl Serialize) -> Result<String, DepositionFailure> {
    manufacturing_request::canonical_hash(value).map_err(|e| fail("invalid_number", e.message))
}
pub(super) fn is_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn limits(limits: &Limits) -> Result<(), DepositionFailure> {
    if limits.max_input_bytes == 0
        || limits.max_input_bytes > 1024 * 1024 * 1024
        || limits.max_document_bytes == 0
        || limits.max_document_bytes > 2 * 1024 * 1024 * 1024
        || limits.max_lines == 0
        || limits.max_lines > 5_000_000
        || limits.max_line_bytes == 0
        || limits.max_line_bytes > 16_384
        || limits.max_events == 0
        || limits.max_events > 5_000_000
        || limits.max_spans == 0
        || limits.max_spans > 10_000_000
        || limits.max_features > 16384
        || limits.max_memberships > 20_000_000
    {
        return Err(fail(
            "invalid_budget",
            "Limits exceed the bounded FS02 import/document policy.",
        ));
    }
    Ok(())
}
pub(super) fn bounded_read<R: Read>(reader: R, max: u64) -> Result<Vec<u8>, DepositionFailure> {
    let mut data = Vec::new();
    let mut input = reader.take(max.saturating_add(1));
    let mut buffer = [0u8; 8192];
    loop {
        let count = input
            .read(&mut buffer)
            .map_err(|e| fail("read_failed", e.to_string()))?;
        if count == 0 {
            break;
        }
        if data.len() as u64 + count as u64 > max {
            return Err(fail("budget_exceeded", "Input exceeds its byte budget."));
        }
        data.try_reserve(count)
            .map_err(|_| fail("budget_exceeded", "Input allocation failed."))?;
        data.extend_from_slice(&buffer[..count]);
    }
    Ok(data)
}
pub(super) fn read_document<T: serde::de::DeserializeOwned>(
    path: &Path,
    l: &Limits,
) -> Result<T, DepositionFailure> {
    limits(l)?;
    let file = File::open(path).map_err(|e| fail("missing_input", e.to_string()))?;
    if file
        .metadata()
        .map_err(|e| fail("read_failed", e.to_string()))?
        .len()
        > l.max_document_bytes
    {
        return Err(fail(
            "budget_exceeded",
            "Plan document exceeds its byte budget.",
        ));
    }
    serde_json::from_slice(&bounded_read(file, l.max_document_bytes)?)
        .map_err(|e| fail("invalid_document", e.to_string()))
}
pub(super) fn publish(value: &impl Serialize, path: &Path) -> Result<(), DepositionFailure> {
    let value = serde_json::to_value(value).map_err(|e| fail("invalid_document", e.to_string()))?;
    evidence::write_json(path, &value).map_err(|e| DepositionFailure {
        code: "publication_conflict".into(),
        message: e.to_string(),
        exit_code: 5,
        hint:
            "Choose a fresh immutable output path; existing plan documents are never overwritten."
                .into(),
    })
}
/// Crate version identity of the deposition contract; no source text is hashed.
pub(super) fn implementation() -> String {
    evidence::implementation_identity("deposition")
}
