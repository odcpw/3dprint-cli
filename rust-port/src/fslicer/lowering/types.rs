use super::*;
use crate::deposition::{Event, Limits, ScheduledPlan};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fmt, path::Path};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoweringFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub hint: String,
}
impl fmt::Display for LoweringFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for LoweringFailure {}
impl From<crate::deposition::DepositionFailure> for LoweringFailure {
    fn from(e: crate::deposition::DepositionFailure) -> Self {
        Self {
            code: e.code,
            message: e.message,
            exit_code: e.exit_code,
            hint: e.hint,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessOptions {
    /// FS07 exact native-body actions; replayed before emission.
    #[serde(default)]
    pub native_schedule: Option<Box<crate::native_schedule::NativeSchedule>>,
    pub deposition_feed_mm_s: f64,
    pub travel_feed_mm_s: f64,
    pub acceleration_mm_s2: f64,
    /// The supported adapter leaves pressure compensation to firmware, once.
    pub firmware_pressure_advance: f64,
    pub planner_pressure_compensation: bool,
    /// Direct connection travel is an explicitly limited schedule, not FS07
    /// swept-head clearance qualification.
    pub travel_clearance_mm: f64,
    /// Opt-in, profile-bound travel retraction, wipe, slowdown and fixed fans.
    /// None preserves the original no-retraction, fans-off native body.
    #[serde(default)]
    pub operating_policy: Option<OperatingPolicy>,
    #[serde(default)]
    pub retraction_mode: RetractionMode,
    #[serde(default)]
    pub cooling_mode: CoolingMode,
    /// Selected FS06 provenance plus re-derived rooted contact geometry.
    /// Shared material conversion is independently bound on ExecutionPlan.
    #[serde(default)]
    pub contact_process: Option<ContactProcessBinding>,
    /// Explicit circular candidate; resolved before native timing.
    #[serde(default)]
    pub bridge_process: Option<BridgeProcessBinding>,
    /// Plate kind that selects the filament profile's `*_plate_temp_initial_layer`
    /// key for the templated PRINT_START BED argument. There is no default:
    /// None carries the captured FS00 reference arguments verbatim and raises
    /// the blocking `plate_kind_undeclared` row (bead 3dp-ayt).
    #[serde(default)]
    pub plate_kind: Option<PlateKind>,
}
impl Default for ProcessOptions {
    fn default() -> Self {
        Self {
            native_schedule: None,
            deposition_feed_mm_s: 30.,
            travel_feed_mm_s: 100.,
            acceleration_mm_s2: 1000.,
            firmware_pressure_advance: 0.034,
            planner_pressure_compensation: false,
            travel_clearance_mm: 1.,
            operating_policy: None,
            retraction_mode: RetractionMode::StationaryPairs,
            cooling_mode: CoolingMode::Unchanged,
            contact_process: None,
            bridge_process: None,
            plate_kind: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetractionMode {
    #[default]
    StationaryPairs,
    /// Forward over an exactly closed ring, backward over contiguous open
    /// history. Short histories retain an explicit unresolved source scope.
    /// Includes a final wipe/remainder without recovery; end-template
    /// extrusion remains a separate, additional machine action.
    PathBackedWipe,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoolingMode {
    #[default]
    Unchanged,
    /// Declared deposition-only duration bound from emitted rounded geometry.
    /// Does not slow wipes or reproduce the donor's whole-layer cooling buffer.
    ProfileSlowdown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Startup,
    Reset,
    Layer,
    Cooling,
    Retract,
    Wipe,
    /// Explicit terminal G17 plus a source-derived G3 command. Nominal spans
    /// are our bounded chord approximation; firmware execution is unqualified.
    Lift,
    Recover,
    Travel,
    Deposition,
    /// Native START/END state, with no motion or material.
    ObjectBoundary,
    Ending,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandOrigin {
    pub phase: Phase,
    pub native_path: Option<String>,
    pub native_span: Option<usize>,
    /// One-based reference source line. Physical commands remain exact except
    /// for explicitly audited native metadata and profile-derived park rules.
    pub reference_line: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionPlan {
    pub schema: String,
    pub sha256: String,
    pub implementation_sha256: String,
    pub schedule: ScheduledPlan,
    pub machine: MachineProfile,
    pub options: ProcessOptions,
    pub material_process: Option<MaterialProcess>,
    pub park_policy: ParkPolicy,
    pub terminal_lift: Option<TerminalLift>,
    pub object_markers: ObjectMarkerPolicy,
    pub runtime_assumptions: Vec<RuntimeAssumption>,
    /// Declared PRINT_START/startup heater arguments and their captured
    /// reference counterpart, recorded so the byte audit and the package can
    /// compare emitted against declared without reopening profile sources.
    pub startup_arguments: StartupArguments,
    pub events: Vec<Event>,
    pub origins: Vec<CommandOrigin>,
    /// Resolved machine effects are attached to the calling command before
    /// prediction/export. Unresolved runtime branches retain explicit barriers.
    pub machine_actions: Vec<(usize, ResolvedMachineAction)>,
    /// Blocking rows: an item here keeps the package from selection.
    pub unresolved: Vec<String>,
    /// Advisory rows: captured macro runtime effects (PRINT_START/PRINT_END
    /// branches, Box binary extensions, G28/Z_TILT_ADJUST/BED_MESH_CALIBRATE
    /// barriers, overridden or template-called macros). Reported with the
    /// package; never a selection blocker.
    pub advisory: Vec<String>,
}
impl ExecutionPlan {
    pub fn content_hash(&self) -> Result<String, LoweringFailure> {
        hash(&(
            &self.schema,
            &self.implementation_sha256,
            &self.schedule,
            &self.machine,
            &self.options,
            &self.material_process,
            &self.park_policy,
            &self.terminal_lift,
            &self.object_markers,
            &self.runtime_assumptions,
            &self.startup_arguments,
            &self.events,
            &self.origins,
            &self.machine_actions,
            &self.unresolved,
            &self.advisory,
        ))
    }
    pub fn validate(&self, l: &Limits) -> Result<(), LoweringFailure> {
        if self.sha256 != self.content_hash()? {
            return Err(fail("stale_hash", "Execution plan changed."));
        }
        // Semantic regeneration is independent of the persisted declaration/hash.
        let expected = prepare(&self.schedule, &self.machine, &self.options, l)?;
        if self != &expected {
            return Err(fail(
                "execution_mismatch",
                "Execution events no longer represent the bound native intent and machine actions.",
            ));
        }
        Ok(())
    }
    pub fn read(path: &Path, l: &Limits) -> Result<Self, LoweringFailure> {
        let p: Self = read_json(path, l)?;
        p.validate(l)?;
        Ok(p)
    }
}

/// One emitted linear command is one explicit subspan. A varying width is split
/// upstream into distinct profiles; no modal profile leaks across boundaries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSpan {
    #[serde(default)]
    pub native_purpose: Option<crate::deposition::NativePurposeAttribution>,
    #[serde(default)]
    pub process: Option<ProcessAttribution>,
    pub line: usize,
    pub event_index: usize,
    pub event_id: String,
    pub origin: CommandOrigin,
    pub event: Event,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sidecar {
    pub schema: String,
    pub sha256: String,
    pub execution_sha256: String,
    pub gcode_sha256: String,
    pub commands: Vec<CommandSpan>,
}
impl Sidecar {
    pub fn content_hash(&self) -> Result<String, LoweringFailure> {
        hash(&(
            &self.schema,
            &self.execution_sha256,
            &self.gcode_sha256,
            &self.commands,
        ))
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoweredOutput {
    pub gcode: String,
    pub sidecar: Sidecar,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditReport {
    pub schema: String,
    pub implementation_sha256: String,
    pub execution_sha256: String,
    pub gcode_sha256: String,
    pub sidecar_sha256: String,
    pub nominal_geometry_verified: bool,
    /// True iff no blocking row remains; advisory rows do not affect it.
    pub complete: bool,
    pub unresolved: Vec<String>,
    /// Advisory rows carried from the execution plan (macro runtime effects).
    pub advisory: Vec<String>,
    pub deposited_command_mm3: f64,
    pub desired_mm3: f64,
    pub simulated_delivered_mm3: Option<f64>,
    pub checked_commands: usize,
    /// Independently reopened fan commands and stationary actuator accounting.
    pub native_process: Value,
    pub coverage: Value,
    pub machine_comparison: Value,
}
