use crate::{deposition as d, native_foundation as f};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoxMm {
    pub min: [f64; 3],
    pub max: [f64; 3],
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    Nozzle,
    Heater,
    Shroud,
    Gantry,
}
/// Fixed rotation; no head tilt/rotary-axis sweep is admitted. Translations are
/// in plate axes. Carriage tracking explicitly distinguishes gantry from head.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentFrame {
    pub rotation: [[f64; 3]; 3],
    pub translation_mm: [f64; 3],
    pub follows_nozzle_axis: [bool; 3],
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeadComponent {
    pub id: String,
    pub kind: ComponentKind,
    pub local_bounds: BoxMm,
    pub frame: ComponentFrame,
    /// Expanded in plate coordinates AFTER the fixed frame rotation.
    pub uncertainty_mm: [f64; 3],
    pub source: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Qualification {
    /// Explicitly artificial machine. Algorithm results cannot qualify Q2.
    Controlled { description: String },
    /// Includes both existing Q2 exterior profiles, unknown covers and macros.
    Unverified { reasons: Vec<String> },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Obstacle {
    pub id: String,
    /// Plate frame; complete occupied outer box, never a centre sample.
    pub bounds: BoxMm,
    pub uncertainty_mm: [f64; 3],
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub qualification: Qualification,
    /// Artifact identity of the FS01 machine profile, not its informal label.
    pub machine_profile_sha256: String,
    pub components: Vec<HeadComponent>,
    pub static_obstacles: Vec<Obstacle>,
    /// Already present material (e.g. startup priming), explicitly supplied.
    pub initial_occupied: Vec<Obstacle>,
    pub nozzle_reach: BoxMm,
    pub raster_cell_mm: f64,
    pub max_raster_cells: usize,
    /// Additional physical separation, not a numerical rounding correction.
    /// Designed contact, when explicitly selected, waives only the flat tip
    /// face against intended current-stratum material; never other head parts.
    pub clearance_margin_mm: f64,
    /// Explicit material geometry allowance; zero means nominal beads only.
    pub deposited_uncertainty_mm: [f64; 3],
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retraction {
    pub minimum_xy_travel_mm: f64,
    pub on_layer_change: bool,
    pub length_mm: f64,
    pub retract_feed_mm_s: f64,
    pub recover_feed_mm_s: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MotionPolicy {
    pub deposition_feed_mm_s: f64,
    /// Explicit path process requests; FS03 independently verifies contact policy.
    #[serde(default)]
    pub path_feed_overrides_mm_s: std::collections::BTreeMap<String, f64>,
    pub travel_feed_mm_s: f64,
    pub minimum_deposition_feed_mm_s: f64,
    pub max_axis_feed_mm_s: [f64; 3],
    pub acceleration_mm_s2: f64,
    pub max_axis_acceleration_mm_s2: [f64; 3],
    pub max_volumetric_mm3_s: f64,
    pub square_corner_velocity_mm_s: f64,
    pub minimum_cruise_ratio: f64,
    pub minimum_layer_time_s: f64,
    /// Relative modeled-duration uncertainty; lower duration drives cooling.
    pub duration_uncertainty_fraction: f64,
    pub retraction: Retraction,
    /// Bounded changes of bead width between paths require a stop barrier.
    pub max_width_change_without_stop_mm: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleProfile {
    /// Resolved by FS03 before timing; final lowering independently rederives it.
    #[serde(default)]
    pub operating_policy: Option<crate::lowering::OperatingPolicy>,
    /// Order-independent rederived circular seed and descendant process.
    #[serde(default)]
    pub bridge_process: Option<crate::lowering::BridgeProcessBinding>,
    pub envelope: Envelope,
    pub motion: MotionPolicy,
    /// Compact source-bound startup evidence, without a reference G-code copy.
    /// FS03 rederives this exact value from ExecutionPlan.machine before use.
    /// Absence is algorithm-only scope; unknown prime shape remains unresolved.
    #[serde(default)]
    pub startup_occupancy: Option<super::StartupOccupancy>,
    /// Optional designed contact on this nozzle component's nominal flat tip.
    /// Only same-object, same-stratum deposition and vertical endpoint access
    /// can waive contact-face Z uncertainty; other faces/components stay full.
    #[serde(default)]
    pub nozzle_tip_contact_component: Option<String>,
    /// Explicit total Z contact allowance (nozzle + material + margins).
    /// At most a bead height; residual uncertainty remains collision geometry.
    /// Zero grants no contact-face waiver, and no physical value is inferred.
    #[serde(default)]
    pub designed_tip_contact_max_z_mm: f64,
    pub initial_position: d::PointMm,
    /// A safe wait location, checked with the same complete head and scene.
    pub cooling_park: d::PointMm,
    pub lift_heights_mm: Vec<f64>,
    /// Additional fixed-XY bends. Every connecting leg is swept, not sampled.
    pub avoidance_xy_mm: Vec<[f64; 2]>,
    /// Travel may not touch these plate-frame regions, even if not deposited.
    pub protected_surfaces: Vec<Obstacle>,
    pub travel_crossing_cost_s: f64,
    pub max_attempts: usize,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    DeclaredAlternativesComplete,
    Budget,
    Infeasible,
    Unqualified,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScheduleOutcome {
    pub candidate_sha256: String,
    pub deposition_sha256: String,
    pub best: Option<NativeSchedule>,
    pub stop: StopReason,
    pub diagnostics: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventOrigin {
    pub path_id: String,
    pub span_index: Option<usize>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClearanceWitness {
    pub qualification: Qualification,
    pub component: String,
    pub obstacle: Option<String>,
    pub clear: bool,
    pub method: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckedMotion {
    pub event_id: String,
    pub start: d::PointMm,
    pub end: d::PointMm,
    pub witnesses: Vec<ClearanceWitness>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayerTiming {
    pub top_z_mm: f64,
    /// False only for the final deposited layer, which has no following layer.
    pub minimum_time_required: bool,
    pub nominal_motion_s: f64,
    pub modeled_lower_bound_s: f64,
    pub wait_s: f64,
}
/// Pure model scope, separate from unresolved facts that remain hard gates.
/// This enum cannot carry machine qualification or missing-source exceptions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScopeDisclosure {
    NominalMotionAndCooling {
        model: String,
        duration_uncertainty_fraction: f64,
    },
    NominalDepositedGeometry {
        model: String,
        declared_uncertainty_mm: [f64; 3],
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NativeSchedule {
    pub schema: String,
    pub sha256: String,
    pub implementation_sha256: String,
    pub candidate_sha256: String,
    pub schedule: d::ScheduledPlan,
    pub foundation: f::FoundationReport,
    pub profile: ScheduleProfile,
    /// Exact existing FS02 event vocabulary. Native geometry is unchanged;
    /// commanded material is still FS03's responsibility.
    pub events: Vec<d::Event>,
    pub origins: Vec<EventOrigin>,
    pub clearance: Vec<CheckedMotion>,
    pub layers: Vec<LayerTiming>,
    pub nominal_duration_s: f64,
    pub travel_mm: f64,
    pub travel_crossings: usize,
    pub search_attempt: usize,
    #[serde(default)]
    pub scope_disclosures: Vec<ScopeDisclosure>,
    pub unresolved: Vec<String>,
}
