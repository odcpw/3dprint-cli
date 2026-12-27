//! Native output lowering. Every physical command exists in the execution view
//! before formatting. Historical firmware evidence is not installed qualification.
mod audit;
mod beep;
mod bridge;
mod comparison;
mod conformance;
mod contact;
mod effects;
mod fill_provenance;
mod lift;
mod lift_audit;
mod machine;
mod material;
mod objects;
mod offset;
mod operating;
mod package;
mod park;
mod prepare;
mod purpose;
mod runtime;
mod startup;
mod types;

pub use audit::{
    AuditReuseDisposition, AuditedOutput, FS03_ADVISORY_ROWS, FS03_BLOCKING_AUDIT, audit,
    audit_output, audit_temperatures, fs03_advisory_family, fs03_row_severity,
};
pub use bridge::{
    BridgeDependentProcess, BridgeProcessBinding, BridgeSeedProcess, resolve_bridge_process,
};
pub(crate) use contact::quantized_feed_mm_s;
pub use contact::{
    ContactBottomProcess, ContactProcessBinding, ContactWallProcess, NativeProcessKind,
    ProcessAttribution, resolve_contact_process, resolve_contact_process_with_walls,
};
pub use effects::{ResolvedMachineAction, SourceCommand, resolve_machine_command};
pub use fill_provenance::{
    ContactFillKind, FillGeneration, FillProvenance, WallGeneration, WallProvenance,
    generate_contact_fill, generate_contact_fill_with_budget, generate_contact_walls,
    generate_contact_walls_with_budget,
};
pub(crate) use fill_provenance::{bind_contact_fill_product, bind_contact_wall_product};
pub use lift::TerminalLift;
pub use machine::{MachineProfile, ReferencePin, ReferencePinOrigin};
pub use material::MaterialProcess;
pub use objects::{ObjectMarkerBinding, ObjectMarkerPolicy};
pub use operating::{
    CoolingPolicy, FanChannelSource, FanPolicy, LayerCounting, OperatingPolicy,
    StationaryRetraction, WipePolicy, resolve_operating_policy, resolve_schedule_process,
    resolve_schedule_process_with_walls,
};
pub use package::{publish, read_package};
pub use park::{ParkPolicy, resolve_park_policy};
pub(crate) use prepare::prepare_for_native_compose;
pub use prepare::{emit, prepare};
pub use purpose::native_purpose;
pub use runtime::{RuntimeAssumption, RuntimePredicate};
pub use startup::{
    CapturedStartArguments, PlateKind, StartupArgumentSource, StartupArguments, temperature_text,
};
pub use types::*;

use crate::{deposition::Limits, evidence, manufacturing};
use serde::{Serialize, de::DeserializeOwned};
use std::{io::Read, path::Path};

pub(crate) fn fail(code: &str, message: impl Into<String>) -> LoweringFailure {
    LoweringFailure { code: code.into(), message: message.into(),
        exit_code: if matches!(code,"stale_hash"|"selection_conflict"|"publication_conflict") {5} else {1},
        hint:"Keep the exact request, execution view, captured machine evidence and output together; resolve the located discrepancy before selection.".into() }
}
pub(crate) fn hash(v: &impl Serialize) -> Result<String, LoweringFailure> {
    manufacturing::canonical_hash(v).map_err(|e| fail("invalid_document", e.message))
}
pub(crate) fn read_bytes(path: &Path, max: u64) -> Result<Vec<u8>, LoweringFailure> {
    if max == 0 || max > 512 * 1024 * 1024 {
        return Err(fail("invalid_budget", "Read budget must be 1..512 MiB."));
    }
    let file = crate::native_slice::resolver::open(path)
        .map_err(|e| fail("missing_input", e.to_string()))?;
    if file
        .metadata()
        .map_err(|e| fail("read_failed", e.to_string()))?
        .len()
        > max
    {
        return Err(fail(
            "budget_exceeded",
            format!("{} exceeds its read budget", path.display()),
        ));
    }
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| fail("read_failed", e.to_string()))?;
    if bytes.len() as u64 > max {
        return Err(fail(
            "budget_exceeded",
            "Input grew beyond the read budget.",
        ));
    }
    Ok(bytes)
}
pub(crate) fn read_json<T: DeserializeOwned>(
    path: &Path,
    l: &Limits,
) -> Result<T, LoweringFailure> {
    serde_json::from_slice(&read_bytes(path, l.max_document_bytes)?)
        .map_err(|e| fail("invalid_document", e.to_string()))
}
/// Crate version identity of the lowering stage; no source text is hashed.
pub fn implementation_sha256() -> String {
    evidence::implementation_identity("lowering")
}
pub(crate) fn near(a: f64, b: f64, t: f64) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= t
}
pub(crate) fn distance(a: crate::deposition::PointMm, b: crate::deposition::PointMm) -> f64 {
    (0..3)
        .map(|i| (a.0[i] - b.0[i]).powi(2))
        .sum::<f64>()
        .sqrt()
}
