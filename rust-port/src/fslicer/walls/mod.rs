//! Fixed-width geometry intent. No travel, foundations, extrusion commands or
//! physical bead prediction are produced here. Residual matter is never erased.
mod coverage;
mod generate;

pub use coverage::{measure_boundary, measure_observed_boundary};
pub(crate) use coverage::{measure_excess as measure_fill_excess, sweep as sweep_fixed_width};
pub use generate::{generate_layer_alternatives, generate_layer_walls, generate_walls};

use crate::{deposition as d, planar as p};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallOrder {
    OuterFirst,
    InnerFirst,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WallPolicy {
    pub width_mm: f64,
    /// Declared hardware choice, not permission to enlarge source features.
    pub nozzle_diameter_mm: f64,
    pub count: u32,
    pub spacing_mm: f64,
    pub order: WallOrder,
    #[serde(
        serialize_with = "serialize_join",
        deserialize_with = "deserialize_join"
    )]
    pub join: p::OffsetJoin,
    pub arc_tolerance_mm: f64,
    pub max_boundary_deviation_mm: f64,
    pub boundary_sample_step_mm: f64,
    pub tool: u32,
    pub accuracy: p::AccuracyPolicy,
}
impl PartialEq for WallPolicy {
    fn eq(&self, other: &Self) -> bool {
        let join_equal = match (self.join, other.join) {
            (p::OffsetJoin::Square, p::OffsetJoin::Square) => true,
            (p::OffsetJoin::Miter { limit: a }, p::OffsetJoin::Miter { limit: b }) => a == b,
            _ => false,
        };
        join_equal
            && self.width_mm == other.width_mm
            && self.nozzle_diameter_mm == other.nozzle_diameter_mm
            && self.count == other.count
            && self.spacing_mm == other.spacing_mm
            && self.order == other.order
            && self.arc_tolerance_mm == other.arc_tolerance_mm
            && self.max_boundary_deviation_mm == other.max_boundary_deviation_mm
            && self.boundary_sample_step_mm == other.boundary_sample_step_mm
            && self.tool == other.tool
            && self.accuracy == other.accuracy
    }
}

fn serialize_join<S: serde::Serializer>(join: &p::OffsetJoin, s: S) -> Result<S::Ok, S::Error> {
    match join {
        p::OffsetJoin::Miter { limit } => ("miter", Some(*limit)).serialize(s),
        p::OffsetJoin::Square => ("square", None::<f64>).serialize(s),
    }
}

fn deserialize_join<'de, D: serde::Deserializer<'de>>(d: D) -> Result<p::OffsetJoin, D::Error> {
    let (kind, limit): (String, Option<f64>) = Deserialize::deserialize(d)?;
    match (kind.as_str(), limit) {
        ("square", None) => Ok(p::OffsetJoin::Square),
        ("miter", Some(limit)) if limit.is_finite() => Ok(p::OffsetJoin::Miter { limit }),
        _ => Err(serde::de::Error::custom(
            "Expected square/null or miter/finite limit",
        )),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WallError {
    pub code: String,
    pub message: String,
}
impl std::fmt::Display for WallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for WallError {}
impl From<p::PlanarError> for WallError {
    fn from(e: p::PlanarError) -> Self {
        Self {
            code: e.code,
            message: e.message,
        }
    }
}
impl From<d::DepositionFailure> for WallError {
    fn from(e: d::DepositionFailure) -> Self {
        Self {
            code: e.code,
            message: e.message,
        }
    }
}
pub type WallResult<T> = Result<T, WallError>;
fn error(code: &str, message: impl Into<String>) -> WallError {
    WallError {
        code: code.into(),
        message: message.into(),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BoundaryWitness {
    pub ring: usize,
    pub point_mm: [f64; 2],
    pub deficit_mm: f64,
}
#[derive(Debug, Clone, Serialize)]
pub struct BoundaryMeasure {
    /// Analytic point-to-segment distance minus bead radius, independent of
    /// Clipper's swept polygon. Sampling is bounded by the 1-Lipschitz distance.
    pub maximum_observed_deficit_mm: f64,
    pub maximum_deficit_upper_bound_mm: f64,
    pub samples: u64,
    pub worst: Option<BoundaryWitness>,
}
#[derive(Debug, Clone, Serialize)]
pub struct RegionMeasure {
    pub boundary: BoundaryMeasure,
    pub maximum_observed_distance_mm: f64,
    /// Covers every point in the excess, including interiors of filled holes.
    /// Cells that cannot be excluded are bounded by the 1-Lipschitz distance
    /// to the source boundary, plus the declared numerical uncertainty.
    pub maximum_distance_upper_bound_mm: f64,
    pub cells: u64,
    pub worst_point_mm: Option<[f64; 2]>,
}
#[derive(Debug, Clone, Serialize)]
pub struct LocatedIssue {
    pub code: String,
    pub object_id: String,
    pub layer: u32,
    pub feature_ids: Vec<String>,
    pub point_mm: Option<[f64; 2]>,
    pub message: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct LayerWalls {
    pub policy_sha256: String,
    pub object_id: String,
    pub source_sha256: String,
    pub section_sha256: String,
    pub slab: p::LayerSlab,
    pub paths: BTreeMap<String, d::NativePath>,
    /// Written by the offset loop before ordering. This is generator evidence,
    /// not an interpretation of the path ID or its position in a schedule.
    pub wall_levels: BTreeMap<String, u32>,
    pub dependencies: Vec<d::Dependency>,
    /// Stable order satisfying local wall ordering, not a movement schedule.
    pub path_order: Vec<String>,
    pub coverage: p::PolygonSet,
    pub sweep_topology: SweepTopology,
    /// Per-stage generated-output normalization, including original generated
    /// walks and added bounds. Source sections retain their separate identity.
    pub generated_topology: BTreeMap<String, p::GeneratedTopology>,
    /// Exact polygon difference from the approximate swept coverage, including
    /// narrow gaps. FS06 must consume this instead of wall-count arithmetic.
    pub residual_interior: p::PolygonSet,
    pub excess: p::PolygonSet,
    /// Residual certainly in the requested wall band, outside the core's
    /// reported numerical transition. Full residual material remains above.
    pub unresolved_geometry: p::PolygonSet,
    /// Expand the diagnostic infill core by this already-accounted sweep error
    /// to separate coincident approximate boundaries. This changes neither
    /// source/coverage geometry nor the complete residual consumed by fill.
    pub residual_core_margin_mm: f64,
    pub boundary: Option<BoundaryMeasure>,
    pub excess_region: Option<RegionMeasure>,
    pub numerical_error_bound_mm: f64,
    /// Additional inward centerline offset when an explicit protected opening
    /// needs separation from the conservative FS02 closed swept envelope.
    pub opening_clearance_guard_mm: f64,
    pub source_tessellation_error_mm: Option<f64>,
    pub desired_volume_mm3: f64,
    /// Rounded bead cross-sectional area divided by the actual slab height.
    /// Smaller multi-wall spacing is unresolved excess extrusion, not a new
    /// interpretation of the summed intended bead volume.
    pub nominal_tiling_pitch_mm: f64,
    pub unresolved: Vec<LocatedIssue>,
    pub scope: &'static str,
}

pub use p::{GeneratedSnap, GeneratedTopology as SweepTopology};

#[derive(Debug, Clone, Serialize)]
pub struct WallPlan {
    pub schema: &'static str,
    pub section_sha256: String,
    pub policy: WallPolicy,
    /// Absent when any blocking wall issue remains or FS02 rejects the paths.
    /// Located layers survive that failure; absence is never an executable pass.
    pub deposition: Option<d::DepositionPlan>,
    pub layers: Vec<LayerWalls>,
    pub unresolved: Vec<LocatedIssue>,
    pub scope: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct WallAlternative {
    pub policy: WallPolicy,
    /// Every requested choice remains in this denominator, including failures.
    pub outcome: Result<LayerWalls, WallError>,
}
/// Crate version identity of the wall generator; no source text is hashed.
pub fn implementation_identity() -> String {
    crate::evidence::implementation_identity("walls")
}
fn digest(value: &impl Serialize) -> WallResult<String> {
    crate::manufacturing::canonical_hash(value).map_err(|e| error("identity", e.message))
}

/// Canonical hashing materializes a normalized JSON value. That value and its
/// encoding die before this function returns; only the digest string survives.
/// Keep the existing hash format, while releasing its temporary reservation.
fn scoped_digest(value: &impl Serialize, budget: &mut p::WorkBudget) -> WallResult<String> {
    Ok(budget.temporary(|budget| {
        budget.canonical_json_scratch(value)?;
        budget.charge(128, 1)?;
        let hash = digest(value).map_err(|e| p::error(&e.code, e.message))?;
        let retained = hash.capacity() as u64;
        Ok((hash, retained))
    })?)
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn canonical_section_hash_releases_json_storage_but_keeps_identity() {
        let values = serde_json::json!({
            "late": [0.0, -0.0, 1.0, 1.25, 9007199254740993_u64],
            "early": (0..6000).map(|i| serde_json::json!({"y":i, "x":i+1})).collect::<Vec<_>>()
        });
        let encoded = serde_json::to_vec(&values).unwrap().len() as u64;
        let resources = crate::manufacturing::ResourceBudget {
            memory_bytes: encoded * 128 + 16 * 1024 + 4096,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1,
        };
        let mut budget = p::WorkBudget::new(&resources).unwrap();
        let expected = digest(&values).unwrap();
        let first = scoped_digest(&values, &mut budget).unwrap();
        let second = scoped_digest(&values, &mut budget).unwrap();
        assert_eq!(first, expected);
        assert_eq!(second, expected);
        let mut cancelled = p::WorkBudget::new(&resources).unwrap();
        cancelled.cancel();
        assert_eq!(
            scoped_digest(&values, &mut cancelled).unwrap_err().code,
            "cancelled"
        );
    }
}
