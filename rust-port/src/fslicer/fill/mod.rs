//! FS06 preparation: attributed rectilinear geometry, not executable foundation
//! qualification. Source/walls stay immutable; fill never claims bridge/contact
//! support, commands, delivered material, or physical coverage.
mod auxiliary;
mod bridge;
pub(crate) use auxiliary::generate_auxiliary_verified;
pub use bridge::{
    BridgeAnchor, BridgeAttempt, BridgeFoundation, BridgeLimits, BridgePolicy, BridgeResult,
    BridgeUnsupported, BridgeWitness, SupportedJunction, generate_bridges, verify_bridges,
};
pub(crate) use bridge::{
    replay_bridge_foundations,
};
mod clip;
mod contact_paths;
pub use contact_paths::{
    BridgeWallPartition, BridgeWallPiece, ContactPathPartition, ContactPathPiece, FillPathPolicy,
};
pub(crate) use contact_paths::{
    partition_bridge_wall_paths, partition_contact_paths, partition_contact_wall_paths,
    require_contact_partition_intent,
};
mod domain;
mod exact_face;
#[cfg(all(test, threedp_private_regressions))]
mod gap_width {
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/src/fslicer/fill/gap_width-overlay.rs"));
}
mod partition;
mod reinforcement;
mod solid;
mod sparse;
mod top_anchor;
mod top_cover;
pub(crate) use sparse::{fill_prior_aligned_from_source, fill_region_from_source};
pub use sparse::{PriorAlignedSparse, SparseLattice, fill_prior_aligned_profiled, fill_region_profiled};
pub use top_anchor::{TopAnchorSparse, fill_top_anchor_profiled};
pub use top_cover::{TopCorridor, TopCorridorSkip, TopCoverCandidate, generate_top_cover_candidate};
mod surfaces;
use crate::{deposition as d, manufacturing as m, planar as p, walls};

// Opt-in diagnosis only: observe the existing counter without granting work.
fn trace_fill_work(stage: &str, budget: &p::WorkBudget) {
    if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
        eprintln!("connected_end work_stage={stage} work_left={}", budget.backend_allowance().0);
    }
}

pub use auxiliary::{
    AuxiliaryClearance, AuxiliaryKind, AuxiliaryObject, AuxiliaryPolicy, AuxiliaryResult,
    generate_auxiliary,
};
pub use domain::{CenterRule, RectangleCorner};
pub use reinforcement::{BottomReinforcement, generate_bottom_reinforcement_profiled};
use p::{AccuracyPolicy, BooleanOp, LayerSection, PolygonSet, Quantizer, WorkBudget};
use serde::{Deserialize, Serialize};
pub use solid::{
    FillOrdering, GeneralFunding, GeneralPathAllocation, GeneralPathKind, GeneralRowOwnership,
    GeneralSolidAccounting, OverlapLimit, SolidCellAccounting,
};
pub(crate) use surfaces::classify_surfaces_from_source;
pub use surfaces::{
    ShellPolicy, SurfaceDomains, SurfaceLayers, classify_surfaces,
    classify_surfaces_with_source_snap,
};

/// Crate version identity of the fill and classification stage; no source
/// text is hashed, so fill products and path ids are comparable across builds.
pub fn implementation_identity() -> String {
    crate::evidence::implementation_identity("fill")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    X,
    Y,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FillKind {
    Sparse { fraction: f64 },
    Top,
    Bottom,
    InternalSolid,
}
impl FillKind {
    fn name(self) -> &'static str {
        match self {
            Self::Sparse { .. } => "sparse",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::InternalSolid => "internal_solid",
        }
    }
    fn fraction(self) -> p::Result<f64> {
        match self {
            Self::Sparse { fraction } if fraction.is_finite() && (0. ..1.).contains(&fraction) => {
                Ok(fraction)
            }
            Self::Sparse { .. } => Err(p::error(
                "fill_density",
                "Sparse fraction must be finite in [0,1); full density is explicitly solid.",
            )),
            _ => Ok(1.),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillPolicy {
    pub width_mm: f64,
    /// Explicit hardware declaration; process qualification remains external.
    pub nozzle_diameter_mm: f64,
    pub arc_tolerance_mm: f64,
    /// Maximum nominal reach outside the actual residual, clipped to source.
    /// Refused above the pinned classic-spacing reference cap computed from
    /// actual wall/fill bead dimensions. This is not physical qualification.
    pub wall_overlap_mm: f64,
    /// Build-frame perpendicular phase for sparse rows. Solid ownership cells
    /// report their adjusted band spacing and actual representative row positions.
    pub phase_mm: f64,
    /// Initial maximum checking step. An inconclusive upper bound may use
    /// one finer step derived from actual remaining overlap/error headroom;
    /// the same whole-region checker, declared limit and WorkBudget apply.
    pub overlap_check_step_mm: f64,
    pub axis: Axis,
    pub tool: u32,
    pub accuracy: AccuracyPolicy,
}
/// Borrow actual FS04/FS05 products. Public entrypoints verify section binding,
/// strict topology, and reproduce the residual difference before consuming it.
#[derive(Clone, Copy)]
pub struct LayerInput<'a> {
    pub section: &'a LayerSection,
    pub walls: &'a walls::LayerWalls,
}
/// Borrowed only from a complete generated bridge or its same-operation
/// source replay. The polygon is the actual J0-only sweep, never row/target
/// coverage or a caller-authored allowance.
#[derive(Clone, Copy)]
pub(crate) struct JunctionBacking<'a> {
    pub(crate) generation: &'a BridgeResult,
    pub(crate) coverage: &'a PolygonSet,
}
impl BridgeResult {
    pub(crate) fn junction_backing(&self) -> Option<JunctionBacking<'_>> {
        (!self.junction_paths.is_empty()
            && self.junction_paths.len() == self.junction_certificates.len())
        .then_some(JunctionBacking {
            generation: self,
            coverage: &self.junction_coverage,
        })
    }
}
#[derive(Debug, Serialize)]
pub struct JunctionBackingEvidence {
    pub generation_sha256: String,
    pub junction_coverage_sha256: String,
    pub junction_path_ids: Vec<String>,
    /// Actual fill/J0 same-layer overlap, separate from wall overlap and from
    /// commanded line volume. This nominal footprint adds no material credit.
    pub overlap: PolygonSet,
    pub overlap_nominal_area_mm2: f64,
    pub overlap_area_height_proxy_mm3: f64,
    /// Actual fill against the entire same-layer bridge sweep, including
    /// anchored rows and J0. J0 alone authorizes construction but does not
    /// account for all double-deposited footprint at the row ends.
    pub bridge_overlap: PolygonSet,
    pub bridge_overlap_nominal_area_mm2: f64,
    pub bridge_overlap_area_height_proxy_mm3: f64,
    pub overlap_distance: Option<walls::RegionMeasure>,
}
#[derive(Debug, Serialize)]
pub struct StageTopology {
    pub stage: String,
    pub topology: p::GeneratedTopology,
}
/// Actual sweep construction choices, not a relaxed feature-error policy.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SweepConstruction {
    pub arc_tolerance_mm: f64,
    pub inherited_centerline_error_mm: f64,
    pub radius_quantization_error_mm: f64,
    pub kernel_rounding_error_mm: f64,
    /// Upper bound for the complete-path union tree, including its leaf union.
    pub union_error_allowance_mm: f64,
    /// Remaining headroom, enforced by the sweep's own numeric ceiling. This
    /// need not cover every possible topology correction: if actual correction
    /// exceeds it, construction fails rather than changing or resetting error.
    pub normalization_headroom_mm: f64,
    pub sweep_error_limit_mm: f64,
    /// Each homogeneous-width sweep stays below this ceiling before composition.
    pub per_cohort_error_limit_mm: f64,
    pub cohort_composition_allowance_mm: f64,
    /// Reservation for each downstream Boolean (2q construction and 8q
    /// normalization headroom). Actual normalization remains checked and may
    /// refuse; this is not a universal upper bound on every topology correction.
    /// Sibling checks combine by max, not by summing their independent bounds.
    pub post_sweep_allowance_mm: f64,
}

#[cfg(test)]
fn sweep_construction(
    center_error_mm: f64,
    union_depth: u32,
    radius_error: f64,
    cohort_count: usize,
    policy: &FillPolicy,
) -> p::Result<SweepConstruction> {
    sweep_construction_with_arc(
        center_error_mm,
        union_depth,
        radius_error,
        cohort_count,
        policy,
        None,
    )
}

fn sweep_construction_with_arc(
    center_error_mm: f64,
    union_depth: u32,
    radius_error: f64,
    cohort_count: usize,
    policy: &FillPolicy,
    original_arc_mm: Option<f64>,
) -> p::Result<SweepConstruction> {
    let q = Quantizer::new(&policy.accuracy)?;
    if union_depth == 0
        || cohort_count == 0
        || !radius_error.is_finite()
        || radius_error < 0.
        || !center_error_mm.is_finite()
        || center_error_mm < 0.
        || !policy.arc_tolerance_mm.is_finite()
        || policy.arc_tolerance_mm < policy.accuracy.quantum_mm
    {
        return Err(p::error(
            "numeric_uncertainty",
            "Invalid fill sweep construction inputs.",
        ));
    }
    // The caller counts actual segments and complete paths in each homogeneous
    // width cohort. A closed direct path can spend ceil(log2(segments)) chain
    // merges plus cleanup; capsules require no more. The complete-path tree
    // adds ceil(log2(paths)). No one-segment assumption is made here.
    let union_error = (2. * policy.accuracy.quantum_mm * f64::from(union_depth)).next_up();
    let post_sweep = (10. * policy.accuracy.quantum_mm * (1. + 16. * f64::EPSILON)).next_up();
    let sweep_limit = (policy.accuracy.max_boundary_error_mm - post_sweep).next_down();
    let composition_depth = usize::BITS - (cohort_count - 1).leading_zeros();
    let composition = (10. * policy.accuracy.quantum_mm * f64::from(composition_depth)).next_up();
    let cohort_limit = (sweep_limit - composition).next_down();
    let fixed = center_error_mm + radius_error + q.rounding_bound_mm() + union_error;
    let headroom = (cohort_limit - fixed).next_down();
    // A new section spends at most half its headroom on approximation. A
    // branch instead keeps the original section's arc discretisation and
    // rechecks the remaining headroom against its actual paths. Changing that
    // arc would move vertices of otherwise unchanged round caps; the shared
    // sweep still enforces the ceiling after every merge/correction.
    let arc =
        original_arc_mm.unwrap_or_else(|| policy.arc_tolerance_mm.min((headroom / 2.).next_down()));
    if !sweep_limit.is_finite()
        || !arc.is_finite()
        || arc < policy.accuracy.quantum_mm
        || arc > policy.arc_tolerance_mm
        || fixed + arc > cohort_limit
        || sweep_limit + post_sweep > policy.accuracy.max_boundary_error_mm
    {
        return Err(p::error(
            "numeric_uncertainty",
            format!(
                "Fill sweep cannot fit unchanged inherited error {center_error_mm} mm, radius error {radius_error} mm, kernel rounding {} mm, union allowance {union_error} mm and downstream allowance {post_sweep} mm inside {} mm.",
                q.rounding_bound_mm(),
                policy.accuracy.max_boundary_error_mm
            ),
        ));
    }
    Ok(SweepConstruction {
        arc_tolerance_mm: arc,
        inherited_centerline_error_mm: center_error_mm,
        radius_quantization_error_mm: radius_error,
        kernel_rounding_error_mm: q.rounding_bound_mm(),
        union_error_allowance_mm: union_error,
        normalization_headroom_mm: (cohort_limit - fixed - arc).max(0.),
        sweep_error_limit_mm: sweep_limit,
        per_cohort_error_limit_mm: cohort_limit,
        cohort_composition_allowance_mm: composition,
        post_sweep_allowance_mm: post_sweep,
    })
}

#[derive(Debug, Serialize)]
pub struct FillResult {
    pub source_sha256: String,
    pub section_sha256: String,
    pub wall_input_sha256: String,
    /// Canonical target, complete kind (including sparse fraction), policy,
    /// bound section/walls, feature selectors and compiled implementation.
    /// Identical calls retain IDs; distinct same-layer fill requests do not
    /// alias through a row-zero ID.
    pub path_geometry_sha256: String,
    pub object_id: String,
    pub slab: p::LayerSlab,
    pub kind: FillKind,
    pub policy: FillPolicy,
    /// Present only when actual verified source profiles supplied the reference lattice.
    pub sparse_lattice: Option<SparseLattice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prior_aligned_sparse: Option<PriorAlignedSparse>,
    pub overlap_limit: OverlapLimit,
    pub ordering: FillOrdering,
    pub boundary_path_count: usize,
    pub solid_cells: Option<SolidCellAccounting>,
    /// Nonrectangular contours/rows keep explicit per-path material allocation;
    /// this does not claim the rectangular disjoint-cell volume identity.
    pub general_solid: Option<GeneralSolidAccounting>,
    pub target: PolygonSet,
    /// After the declared boundary prefix, rows are monotonic in the declared
    /// axis. Disconnected spans remain separate NativePaths.
    /// This ordering describes geometry only, not travel/retraction scheduling.
    pub paths: Vec<d::NativePath>,
    /// Nominal round-ended footprint. Desired extrusion remains line length
    /// times bead cross section: no extra endcap volume is commanded or inferred
    /// from this footprint, particularly on short disconnected spans.
    pub coverage: PolygonSet,
    pub unfilled: PolygonSet,
    pub excess: PolygonSet,
    pub wall_overlap: PolygonSet,
    pub wall_overlap_nominal_area_mm2: f64,
    /// Nominal overlap area times slab height, not duplicated/deposited bead
    /// volume. Rounded footprint end caps do not add commanded material.
    pub wall_overlap_area_height_proxy_mm3: f64,
    pub wall_overlap_distance: Option<walls::RegionMeasure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub junction_backing: Option<JunctionBackingEvidence>,
    pub volumes: d::Volumes,
    pub actual_spacing_mm: Option<f64>,
    pub actual_phase_mm: f64,
    /// Inherited clipping error plus the explicitly measured input-coordinate
    /// rounding below. The sweep separately adds kernel/radius rounding.
    pub centerline_error_bound_mm: f64,
    pub clipping_error_bound_mm: f64,
    pub input_coordinate_rounding_error_mm: f64,
    pub sweep_construction: Option<SweepConstruction>,
    pub topology: Vec<StageTopology>,
    /// Positive intervals erased by inward integer endpoint quantization.
    /// Full source material also remains in `unfilled`; these are not dropped.
    pub unresolved_intervals: Vec<[p::Point; 2]>,
    pub issues: Vec<walls::LocatedIssue>,
    /// True only for solid kinds with empty unfilled/excess and no opening
    /// obstruction. Sparse paths never receive a complete-solid assertion.
    /// This is a footprint assertion, not volume-consistent solid occupancy or
    /// physical fill qualification; endcaps do not add to the line-based volume.
    /// Native boundary-contour appearance and seam effects remain unqualified.
    pub complete_nominal_solid: bool,
    /// Every nonempty product needs the separate FS06 bed/overhang/pin/bridge
    /// producer and independent foundation audit. No DepositionPlan is minted.
    pub foundation_classification_required: bool,
}
fn failure(e: walls::WallError) -> p::PlanarError {
    p::error(&e.code, e.message)
}
fn reserve<T>(n: usize, b: &mut WorkBudget) -> p::Result<()> {
    let bytes = (n as u64)
        .checked_mul(std::mem::size_of::<T>() as u64)
        .ok_or_else(|| p::error("resource_budget", "Fill allocation overflow"))?;
    b.charge(bytes, n as u64)
}
fn grow<T>(items: &mut Vec<T>, b: &mut WorkBudget) -> p::Result<()> {
    if items.len() == items.capacity() {
        let capacity = items.capacity().checked_mul(2).unwrap_or(usize::MAX).max(4);
        reserve::<T>(capacity, b)?;
        items
            .try_reserve_exact(capacity - items.len())
            .map_err(|e| p::error("resource_budget", e.to_string()))?;
    }
    Ok(())
}
fn empty(a: &AccuracyPolicy) -> PolygonSet {
    PolygonSet {
        regions: vec![],
        quantum_mm: a.quantum_mm,
        boundary_error_bound_mm: 0.,
        generated_hole_contacts: vec![],
    }
}
fn copy_polygon(v: &PolygonSet, b: &mut WorkBudget) -> p::Result<PolygonSet> {
    b.charge(v.retained_bytes()?, 0)?;
    Ok(v.clone())
}
fn hash(v: &impl Serialize, b: &mut WorkBudget) -> p::Result<String> {
    b.temporary(|b| {
        b.canonical_json_scratch(v)?;
        b.charge(128, 1)?;
        let h = m::canonical_hash(v).map_err(|e| p::error("fill_identity", e.message))?;
        let bytes = h.capacity() as u64;
        Ok((h, bytes))
    })
}
// A complete overlap measurement from an accepted connected-end trial may be
// reused only for the exact same final operands. It is local to this call;
// serialized FillResult evidence still comes from the final Boolean below.
struct AcceptedOverlap {
    operands_sha256: String,
    measured: walls::RegionMeasure,
}
fn overlap_operands_hash(
    coverage: &PolygonSet, target: &PolygonSet, policy: &FillPolicy,
    beyond_target: &PolygonSet, b: &mut WorkBudget,
) -> p::Result<String> {
    hash(&(coverage, target, policy, beyond_target), b)
}
fn final_overlap_measure(
    accepted: Option<&AcceptedOverlap>, coverage: &PolygonSet,
    target: &PolygonSet, policy: &FillPolicy, beyond_target: &PolygonSet,
    b: &mut WorkBudget,
) -> p::Result<walls::RegionMeasure> {
    if let Some(accepted) = accepted {
        if accepted.operands_sha256
            == overlap_operands_hash(coverage, target, policy, beyond_target, b)?
        {
            return Ok(accepted.measured.clone());
        }
    }
    domain::measure_overlap(beyond_target, target, policy, b)
}
fn record(
    op: p::PolygonOperation,
    name: &str,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    grow(records, b)?;
    b.charge(name.len() as u64, 1)?;
    records.push(StageTopology {
        stage: name.into(),
        topology: op.generated_topology,
    });
    Ok(op.polygons)
}
fn boolean(
    a: &PolygonSet,
    z: &PolygonSet,
    op: BooleanOp,
    name: &str,
    accuracy: &AccuracyPolicy,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    record(
        a.boolean(z, op, accuracy, b).map_err(|mut e| {
            e.message = format!("Fill stage {name}: {}", e.message);
            e
        })?,
        name,
        records,
        b,
    )
}
fn stages_bytes(stages: &Vec<StageTopology>) -> p::Result<u64> {
    let mut bytes = (stages.capacity() * std::mem::size_of::<StageTopology>()) as u64;
    for s in stages {
        bytes = bytes
            .checked_add(s.stage.capacity() as u64)
            .and_then(|n| n.checked_add(s.topology.retained_bytes().ok()?))
            .ok_or_else(|| p::error("resource_budget", "Fill topology capacity overflow"))?;
    }
    Ok(bytes)
}
/// The source geometry and exact residual are rechecked. This is not a replay of
/// wall generation or a substitute for FrozenPlan/profile qualification at root.
fn check_input(input: LayerInput<'_>, a: &AccuracyPolicy, b: &mut WorkBudget) -> p::Result<()> {
    let s = input.section;
    let w = input.walls;
    Quantizer::new(a)?;
    if s.implementation != p::implementation_identity()
        || s.polygons.quantum_mm != a.quantum_mm
        || s.slab.bottom >= s.slab.section
        || s.slab.section >= s.slab.top
        || s.object.geometry.units != "mm"
        || w.object_id != s.object.id
        || w.source_sha256 != s.object.geometry.artifact.sha256
        || w.slab != s.slab
        || w.section_sha256 != hash(s, b)?
    {
        return Err(p::error(
            "fill_source_identity",
            "Current attributed model or sacrificial-pin sections and their exact wall residual/slab binding are required.",
        ));
    }
    s.validate_source_geometry(a, b)?;
    w.coverage.validate(a, b)?;
    w.residual_interior.validate(a, b)?;
    b.temporary(|b| {
        let mut domain = copy_polygon(&s.polygons, b)?;
        domain.boundary_error_bound_mm = domain
            .boundary_error_bound_mm
            .max(s.numerical_error_bound_mm);
        let expected = domain.boolean(&w.coverage, BooleanOp::Difference, a, b)?;
        if expected.polygons != w.residual_interior {
            return Err(p::error(
                "fill_residual_changed",
                "Wall residual differs from source minus actual swept wall coverage.",
            ));
        }
        Ok(((), 0))
    })
}
fn issue(
    result: &mut FillResult,
    code: &str,
    message: &str,
    point: Option<[f64; 2]>,
    b: &mut WorkBudget,
) -> p::Result<()> {
    grow(&mut result.issues, b)?;
    b.charge(
        (code.len() + message.len() + result.object_id.len()) as u64,
        1,
    )?;
    result.issues.push(walls::LocatedIssue {
        code: code.into(),
        object_id: result.object_id.clone(),
        layer: result.slab.index,
        feature_ids: vec![],
        point_mm: point,
        message: message.into(),
    });
    Ok(())
}
fn validate_features(s: &LayerSection, f: &d::FeatureSet, b: &mut WorkBudget) -> p::Result<()> {
    for (i, v) in f.features.iter().enumerate() {
        b.charge(0, (i + 1) as u64)?;
        if f.features[..i].iter().any(|o| o.id == v.id)
            || v.id.is_empty()
            || v.bounds
                .min
                .0
                .iter()
                .chain(&v.bounds.max.0)
                .any(|x| !x.is_finite())
            || (0..3).any(|k| v.bounds.min.0[k] >= v.bounds.max.0[k])
            || (v.object_id == s.object.id
                && v.geometry_sha256 != s.object.geometry.artifact.sha256)
        {
            return Err(p::error(
                "fill_feature_identity",
                "Duplicate, stale or invalid plate-box feature selector.",
            ));
        }
    }
    Ok(())
}
fn memberships(
    points: &[d::PointMm],
    object: &str,
    f: &d::FeatureSet,
    b: &mut WorkBudget,
) -> p::Result<Vec<Vec<d::FeatureMembership>>> {
    reserve::<Vec<d::FeatureMembership>>(points.len().saturating_sub(1), b)?;
    let mut output = Vec::with_capacity(points.len().saturating_sub(1));
    for points in points.windows(2) {
        reserve::<d::FeatureMembership>(f.features.len(), b)?;
        let mut members = Vec::with_capacity(f.features.len());
        for v in f.features.iter().filter(|v| v.object_id == object) {
            b.charge(0, 1)?;
            let (mut lo, mut hi) = (0f64, 1f64);
            for k in 0..3 {
                let delta = points[1].0[k] - points[0].0[k];
                if delta == 0. {
                    if points[0].0[k] < v.bounds.min.0[k] || points[0].0[k] > v.bounds.max.0[k] {
                        hi = -1.;
                        break;
                    }
                } else {
                    let a = (v.bounds.min.0[k] - points[0].0[k]) / delta;
                    let z = (v.bounds.max.0[k] - points[0].0[k]) / delta;
                    lo = lo.max(a.min(z));
                    hi = hi.min(a.max(z));
                }
            }
            if hi > lo {
                b.charge(v.id.len() as u64, 0)?;
                members.push(d::FeatureMembership {
                    feature_id: v.id.clone(),
                    start_fraction: lo,
                    end_fraction: hi,
                });
            }
        }
        output.push(members);
    }
    Ok(output)
}
fn append_path(
    result: &mut FillResult,
    xy: &[[f64; 2]],
    width: f64,
    height: f64,
    input: LayerInput<'_>,
    features: &d::FeatureSet,
    b: &mut WorkBudget,
) -> p::Result<()> {
    let q = Quantizer::new(&result.policy.accuracy)?;
    reserve::<d::PointMm>(xy.len(), b)?;
    let mut points = Vec::with_capacity(xy.len());
    for point in xy {
        b.charge(0, 1)?;
        let quantized = q.point(*point)?;
        let rounded = [q.mm(quantized.x), q.mm(quantized.y)];
        let shift = (rounded[0] - point[0]).hypot(rounded[1] - point[1]);
        if shift > 0. {
            // Linear interpolation between two endpoints moves by at most the
            // larger endpoint displacement. Outward float evaluation allowance
            // covers the measured norm/conversions; it changes no native point
            // or line-based volume. Kernel rounding is charged separately.
            let evaluation = 8.
                * f64::EPSILON
                * (rounded[0].abs()
                    + rounded[1].abs()
                    + point[0].abs()
                    + point[1].abs()
                    + result.policy.accuracy.quantum_mm);
            let bound = (shift + evaluation).next_up();
            result.input_coordinate_rounding_error_mm =
                result.input_coordinate_rounding_error_mm.max(bound);
        }
        points.push(d::PointMm([
            point[0],
            point[1],
            q.mm(input.section.slab.top),
        ]));
    }
    let length: f64 = points
        .windows(2)
        .map(|p| (p[1].0[0] - p[0].0[0]).hypot(p[1].0[1] - p[0].0[1]))
        .sum();
    let area = height * (width - height) + std::f64::consts::PI * height * height / 4.;
    if !length.is_finite() || length <= 0. || !area.is_finite() || area <= 0. {
        return Err(p::error(
            "fill_geometry",
            "Nonpositive or nonfinite fill path/flow.",
        ));
    }
    b.charge(result.object_id.len() as u64 + 256, 1)?;
    let id = format!(
        "fill:{}:{}:{}:{}:{}",
        result.object_id,
        result.slab.index,
        result.kind.name(),
        result.path_geometry_sha256,
        result.paths.len()
    );
    b.metadata(&(&id, &result.object_id, &input.section.object.material_id))?;
    let members = memberships(&points, &result.object_id, features, b)?;
    b.charge(32, 0)?;
    grow(&mut result.paths, b)?;
    result.paths.push(d::NativePath {
        id,
        object_id: result.object_id.clone(),
        material_id: input.section.object.material_id.clone(),
        tool: result.policy.tool,
        role: match input.section.object.role {
            m::ObjectRole::FinishedModel => d::ExtrusionRole::Model,
            m::ObjectRole::SacrificialPin => d::ExtrusionRole::Support,
        },
        stratum: d::Stratum {
            id: format!("layer:{}", result.slab.index),
            top_z_mm: q.mm(input.section.slab.top),
            height_mm: height,
        },
        points,
        bead: d::DesiredBead {
            width_mm: width,
            height_mm: height,
            cross_section: d::CrossSection::RoundedRectangle,
        },
        desired_volume_mm3: length * area,
        memberships: members,
    });
    Ok(())
}

fn path_sweep_construction(
    center_error: f64,
    paths: &[d::NativePath],
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<SweepConstruction> {
    path_sweep_construction_with_arc(center_error, paths, policy, None, b)
}

fn path_sweep_construction_with_arc(
    center_error: f64,
    paths: &[d::NativePath],
    policy: &FillPolicy,
    original_arc_mm: Option<f64>,
    b: &mut WorkBudget,
) -> p::Result<SweepConstruction> {
    let q = Quantizer::new(&policy.accuracy)?;
    let mut i = 0;
    let (mut cohorts, mut maximum_depth, mut radius_error) = (0, 0, 0f64);
    let levels = |n: usize| usize::BITS - (n.max(1) - 1).leading_zeros();
    while i < paths.len() {
        let first = i;
        let width = paths[i].bead.width_mm;
        let mut segments = 0;
        while i < paths.len() && paths[i].bead.width_mm == width {
            b.charge(0, 1)?;
            segments = segments.max(paths[i].points.len().saturating_sub(1));
            i += 1;
        }
        if segments == 0 {
            return Err(p::error("fill_geometry", "Empty sweep path."));
        }
        maximum_depth = maximum_depth.max(levels(i - first) + levels(segments) + 1);
        radius_error = radius_error.max((q.mm(q.tick(width / 2.)?) - width / 2.).abs());
        cohorts += 1;
    }
    sweep_construction_with_arc(
        center_error,
        maximum_depth,
        radius_error,
        cohorts,
        policy,
        original_arc_mm,
    )
}

// Both the original and a trial branch use the identical ordered cohort sweep.
// A trial is published only after its complete final union passes solid's
// independent source, construction, overlap and ownership audit.
fn sweep_fill_paths(
    paths: &[d::NativePath],
    center_error: f64,
    policy: &FillPolicy,
    topology: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<(PolygonSet, SweepConstruction)> {
    sweep_fill_paths_with_arc(paths, center_error, policy, None, topology, b)
}

fn sweep_fill_paths_with_arc(
    paths: &[d::NativePath],
    center_error: f64,
    policy: &FillPolicy,
    original_arc_mm: Option<f64>,
    topology: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<(PolygonSet, SweepConstruction)> {
    let construction =
        path_sweep_construction_with_arc(center_error, paths, policy, original_arc_mm, b)?;
    let mut sweep_accuracy = policy.accuracy.clone();
    sweep_accuracy.max_boundary_error_mm = construction.per_cohort_error_limit_mm;
    let mut first = 0;
    let mut coverage_parts = Vec::new();
    while first < paths.len() {
        let width = paths[first].bead.width_mm;
        let mut end = first + 1;
        while end < paths.len() && paths[end].bead.width_mm == width {
            b.charge(0, 1)?;
            end += 1;
        }
        let wall_policy = walls::WallPolicy {
            width_mm: width,
            nozzle_diameter_mm: policy.nozzle_diameter_mm,
            count: 1,
            spacing_mm: width,
            order: walls::WallOrder::OuterFirst,
            join: p::OffsetJoin::Miter { limit: 2. },
            arc_tolerance_mm: construction.arc_tolerance_mm,
            max_boundary_deviation_mm: policy.accuracy.max_boundary_error_mm,
            boundary_sample_step_mm: policy.accuracy.quantum_mm,
            tool: policy.tool,
            accuracy: sweep_accuracy.clone(),
        };
        let (coverage, report) =
            walls::sweep_fixed_width(&paths[first..end], &wall_policy, center_error, b)
                .map_err(failure)?;
        grow(topology, b)?;
        b.charge(10, 1)?;
        topology.push(StageTopology {
            stage: "fill_sweep".into(),
            topology: report,
        });
        grow(&mut coverage_parts, b)?;
        coverage_parts.push(coverage);
        first = end;
    }
    // Preserve the original logarithmic composition depth and error budget.
    while coverage_parts.len() > 1 {
        let mut next = Vec::new();
        let mut iter = coverage_parts.into_iter();
        while let Some(a) = iter.next() {
            let combined = if let Some(z) = iter.next() {
                boolean(
                    &a,
                    &z,
                    BooleanOp::Union,
                    "fill_width_cohort_union",
                    &policy.accuracy,
                    topology,
                    b,
                )?
            } else {
                a
            };
            grow(&mut next, b)?;
            next.push(combined);
        }
        coverage_parts = next;
    }
    let coverage = coverage_parts
        .pop()
        .ok_or_else(|| p::error("fill_geometry", "No sweep cohorts"))?;
    if coverage.boundary_error_bound_mm > construction.sweep_error_limit_mm
        || coverage.boundary_error_bound_mm + construction.post_sweep_allowance_mm
            > policy.accuracy.max_boundary_error_mm
    {
        return Err(p::error(
            "numeric_uncertainty",
            "Fill sweep did not retain its explicit downstream Boolean allowance.",
        ));
    }
    Ok((coverage, construction))
}

// Test the source-regeneration replay rule using the persisted construction:
// a final-path-only derivation can choose a different arc. Production reaches
// this sweep through fill_region's bound source recipe, not an artifact loader.
#[cfg(test)]
fn replay_fill_paths(
    paths: &[d::NativePath],
    persisted: &SweepConstruction,
    policy: &FillPolicy,
    topology: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    let expected = path_sweep_construction_with_arc(
        persisted.inherited_centerline_error_mm,
        paths,
        policy,
        Some(persisted.arc_tolerance_mm),
        b,
    )?;
    if expected != *persisted {
        return Err(p::error(
            "stale_source",
            "Persisted fill sweep construction differs from final paths",
        ));
    }
    let (coverage, construction) = sweep_fill_paths_with_arc(
        paths,
        persisted.inherited_centerline_error_mm,
        policy,
        Some(persisted.arc_tolerance_mm),
        topology,
        b,
    )?;
    if construction != *persisted {
        return Err(p::error(
            "stale_source",
            "Persisted fill sweep construction differs from final paths",
        ));
    }
    Ok(coverage)
}

/// Generate a classified subset of the actual residual. Root obtains selectors
/// through manufacturing_bindings and calls this once per disjoint surface role.
/// Geometry success does not qualify slabs/profile, material flow or foundation.
pub fn fill_region(
    input: LayerInput<'_>,
    target: &PolygonSet,
    kind: FillKind,
    features: &d::FeatureSet,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<FillResult> {
    fill_region_impl(input, target, kind, features, policy, None, None, b)
}
/// Internal source-bound same-slab J0 backing. Public ordinary fill never
/// receives caller-supplied proof or a trusted geometry flag.
pub(crate) fn fill_region_with_junction_backing(
    input: LayerInput<'_>,
    target: &PolygonSet,
    kind: FillKind,
    features: &d::FeatureSet,
    policy: &FillPolicy,
    backing: JunctionBacking<'_>,
    b: &mut WorkBudget,
) -> p::Result<FillResult> {
    fill_region_impl(
        input,
        target,
        kind,
        features,
        policy,
        None,
        Some(backing),
        b,
    )
}
#[rustfmt::skip]
fn fill_region_impl(
    input: LayerInput<'_>,
    target: &PolygonSet,
    kind: FillKind,
    features: &d::FeatureSet,
    policy: &FillPolicy,
    reference_source: Option<&p::SourceSections>,
    backing: Option<JunctionBacking<'_>>,
    b: &mut WorkBudget,
) -> p::Result<FillResult> {
    b.temporary(|b| {
        check_input(input, &policy.accuracy, b)?;
        validate_features(input.section, features, b)?;
        target.validate(&policy.accuracy, b)?;
        let fraction = kind.fraction()?;
        let q = Quantizer::new(&policy.accuracy)?;
        let height = q.mm(input.section.slab.top - input.section.slab.bottom);
        if !policy.width_mm.is_finite() || policy.width_mm < height
            || !policy.nozzle_diameter_mm.is_finite() || policy.nozzle_diameter_mm <= 0.
            || !policy.wall_overlap_mm.is_finite() || policy.wall_overlap_mm < 0.
            || !policy.arc_tolerance_mm.is_finite() || policy.arc_tolerance_mm < policy.accuracy.quantum_mm
            || policy.arc_tolerance_mm >= policy.width_mm / 2. || !policy.phase_mm.is_finite()
            || !policy.overlap_check_step_mm.is_finite() || policy.overlap_check_step_mm < policy.accuracy.quantum_mm {
            return Err(p::error("fill_policy", "Resolved positive rounded bead dimensions, nonnegative overlap and bounded arc error required."));
        }
        let sparse_lattice = match (reference_source, kind) {
            (Some(source), FillKind::Sparse { fraction }) => Some(sparse::resolve(source, input.section, fraction, policy, b)?),
            (None, _) => None,
            _ => return Err(p::error("sparse_reference", "A sparse reference cannot change solid construction.")),
        };
        if let Some(backing) = backing {
            let g = backing.generation;
            if !matches!(kind, FillKind::Top)
                || input.section.object.role != m::ObjectRole::FinishedModel
                || g.junction_paths.is_empty()
                || g.junction_paths.len() != g.junction_certificates.len()
                || g.object_id != input.section.object.id
                || g.layer_index != input.section.slab.index
                || g.source_sha256 != input.section.object.geometry.artifact.sha256
                || g.policy.accuracy != policy.accuracy || g.policy.tool != policy.tool
                || !std::ptr::eq(backing.coverage, &g.junction_coverage)
                || backing.coverage.regions.is_empty()
            {
                return Err(p::error("fill_backing", "Junction backing differs from exact same-layer source geometry"));
            }
            for (path, certificate) in g.junction_paths.iter().zip(&g.junction_certificates) {
                b.charge(0, 1)?;
                if path.id != certificate.path_id || path.object_id != g.object_id
                    || path.material_id != input.section.object.material_id
                    || path.role != d::ExtrusionRole::Bridge
                    || path.tool != policy.tool
                    || path.stratum.top_z_mm != q.mm(input.section.slab.top)
                    || path.stratum.height_mm != height
                    || certificate.supporting_paths.is_empty()
                {
                    return Err(p::error("fill_backing", "Junction path/certificate differs from source-bound slab"));
                }
            }
        }
        // A bridge can have several disjoint remaining fill components. Bind
        // J0 only where its actual footprint reaches this target under the
        // unchanged overlap distance; distant corners retain ordinary output.
        let backing = if let Some(proof) = backing {
            let near = b.temporary(|b| {
                let grown = target.offset(policy.wall_overlap_mm,
                    p::OffsetJoin::Miter { limit: 2. }, &policy.accuracy, b)?;
                let hit = grown.polygons.boolean(proof.coverage,
                    BooleanOp::Intersection, &policy.accuracy, b)?;
                Ok((!hit.polygons.regions.is_empty(), 0))
            })?;
            near.then_some(proof)
        } else { None };
        let overlap_limit = solid::overlap_limit_with_junctions(input, height, policy, backing.as_ref(), b)?;
        if policy.wall_overlap_mm > overlap_limit.maximum_nominal_reach_mm {
            return Err(p::error("fill_overlap_policy", format!(
                "Requested nominal wall reach {} mm exceeds the classic-spacing reference cap {} mm.",
                policy.wall_overlap_mm, overlap_limit.maximum_nominal_reach_mm)));
        }
        let mut topology = Vec::new();
        let outside = boolean(target, &input.walls.residual_interior, BooleanOp::Difference,
            "target_outside_residual", &policy.accuracy, &mut topology, b)?;
        if !outside.regions.is_empty() { return Err(p::error("fill_target", "Fill target extends outside the actual wall residual.")); }
        b.charge(64, 0)?; // compiled-source identity, reserved before allocation
        b.metadata(&(&input.section.object.id, &input.section.object.geometry.artifact.sha256))?;
        let section_sha256 = hash(input.section, b)?;
        let wall_input_sha256 = hash(input.walls, b)?;
        if backing.is_some_and(|v| v.generation.section_sha256 != section_sha256) {
            return Err(p::error("fill_backing", "Junction section differs from exact source section"));
        }
        // Path ids bind the exact inputs (section, wall residual, target,
        // kind, policy, lattice, selectors), never the compiled source text.
        let path_geometry_sha256 = hash(&("fill-paths/3", &section_sha256,
            &wall_input_sha256, target, kind, policy, &sparse_lattice, features), b)?;
        let mut result = FillResult {
            source_sha256: input.section.object.geometry.artifact.sha256.clone(), section_sha256,
            wall_input_sha256, path_geometry_sha256, object_id: input.section.object.id.clone(), slab: input.section.slab.clone(),
            kind, policy: policy.clone(), sparse_lattice, prior_aligned_sparse: None, overlap_limit, ordering: FillOrdering::MonotonicRows, boundary_path_count: 0, solid_cells: None, general_solid: None, target: copy_polygon(target, b)?, paths: vec![], coverage: empty(&policy.accuracy),
            unfilled: empty(&policy.accuracy), excess: empty(&policy.accuracy), wall_overlap: empty(&policy.accuracy), wall_overlap_nominal_area_mm2: 0., wall_overlap_area_height_proxy_mm3: 0., wall_overlap_distance: None, junction_backing: None,
            volumes: d::Volumes::default(), actual_spacing_mm: None, actual_phase_mm: q.mm(q.tick(policy.phase_mm)?),
            centerline_error_bound_mm: 0., clipping_error_bound_mm: 0., input_coordinate_rounding_error_mm: 0., sweep_construction: None, topology, unresolved_intervals: vec![], issues: vec![],
            complete_nominal_solid: false, foundation_classification_required: false,
        };
        b.metadata(&(&result.source_sha256, &result.object_id, &result.slab, &result.policy))?;
        // Leave room for the independently measured whole-region bound. This
        // uses less than the allowed overlap, never increases that allowance.
        let used_overlap = (policy.wall_overlap_mm - policy.accuracy.max_boundary_error_mm
            - policy.overlap_check_step_mm).max(0.);
        let mut allowance = domain::overlap_allowance(target, input, used_overlap, policy,
            &mut result.topology, b)?;
        trace_fill_work("after_overlap_allowance", b);
        let guard = allowance.boundary_error_bound_mm + policy.accuracy.quantum_mm;
        let inset = policy.width_mm / 2. + guard - used_overlap;
        // Keep existing allowance-derived sparse/rectangle geometry. General
        // contours may avoid a second uncertainty-amplifying offset only after
        // exact nominal admission against the actual wall-only allowance.
        let simple = matches!(kind, FillKind::Sparse { .. })
            || (solid::rectangular_bounds(target,b)?.is_some()
                && solid::rectangular_bounds(&allowance,b)?.is_some());
        let mut effective_inset = inset;
        // J0 is distinct actual same-layer backing. Force a direct inset and
        // the existing certified corner tips even if its merged allowance is
        // rectangular; a plain rectangular contour leaves a round corner cusp.
        // An unadmitted backed proposal falls back to the original wall-only
        // construction, without granting any fill or process qualification.
        let backed_choice = if let Some(proof) = backing {
            // Sol3's operator rebuilds DirectTargetInset from the original
            // target and actual J0 allowance before checking every tip. The
            // incoming centre is deliberately ignored on this typed path.
            domain::backed_rectangle_corners_with_junctions(
                target, &CenterRule::DirectTargetInset, target, input, inset,
                policy, Some(&proof), &mut result.topology, b)?
                .map(|(candidate, rule, actual_allowance)|
                    (candidate, rule, actual_allowance, inset))
        } else { None };
        let backed_used = backed_choice.is_some();
        let (mut center, mut center_rule) = if let Some((candidate, rule, final_allowance, actual_inset)) = backed_choice {
            allowance = final_allowance;
            effective_inset = actual_inset;
            let proof = backing.expect("backed candidate has actual J0 proof");
            let coverage_sha256 = hash(proof.coverage, b)?;
            result.path_geometry_sha256 = hash(&("fill-paths/j2",
                &result.section_sha256, &result.wall_input_sha256, target, kind, policy,
                &result.sparse_lattice, features, &proof.generation.sha256, &coverage_sha256), b)?;
            b.metadata(&(&proof.generation.sha256, &coverage_sha256, &proof.generation.junction_paths))?;
            reserve::<String>(proof.generation.junction_paths.len(), b)?;
            let id_bytes = proof.generation.junction_paths.iter().try_fold(0_u64, |total, path| {
                total.checked_add(path.id.len() as u64)
                    .ok_or_else(|| p::error("resource_budget", "Junction identity retention overflow"))
            })?;
            b.charge(id_bytes, 0)?;
            result.junction_backing = Some(JunctionBackingEvidence {
                generation_sha256: proof.generation.sha256.clone(),
                junction_coverage_sha256: coverage_sha256,
                junction_path_ids: proof.generation.junction_paths.iter().map(|p| p.id.clone()).collect(),
                overlap: empty(&policy.accuracy), overlap_nominal_area_mm2: 0.,
                overlap_area_height_proxy_mm3: 0., bridge_overlap: empty(&policy.accuracy),
                bridge_overlap_nominal_area_mm2: 0.,
                bridge_overlap_area_height_proxy_mm3: 0., overlap_distance: None,
            });
            (candidate, rule)
        } else if simple {
            let rule = CenterRule::AllowanceInset { inset_mm: policy.width_mm/2.+guard };
            let center = domain::domain(target,&allowance,inset,&rule,0.,&policy.accuracy,&mut result.topology,b)?;
            (center,rule)
        } else {
            domain::general_center_for_solid(target,&allowance,inset,guard,policy,&mut result.topology,b)?
        };
        // Baseline fallback applies only to candidate admission. Once a
        // corner is admitted, a final overlap failure retains its actual
        // paths with fill_overlap_bound; it does not retry the baseline.
        if !simple && !backed_used {
            if let Some((candidate, rule, actual_allowance)) = domain::backed_rectangle_corners(
                &center, &center_rule, target, input, inset, policy, &mut result.topology, b)? {
                center = candidate;
                center_rule = rule;
                allowance = actual_allowance;
            }
        }
        trace_fill_work("after_center_admission", b);
        result.clipping_error_bound_mm = center.boundary_error_bound_mm + policy.accuracy.quantum_mm;
        result.centerline_error_bound_mm = result.clipping_error_bound_mm;
        if result.centerline_error_bound_mm > policy.accuracy.max_boundary_error_mm {
            return Err(p::error("numeric_uncertainty", "Fill clipping exhausts feature accuracy."));
        }
        let area = height * (policy.width_mm - height) + std::f64::consts::PI * height * height / 4.;
        let layout = if !matches!(kind, FillKind::Sparse { .. }) {
            match solid::rectangle_layout(&center, &allowance, target, height, policy, b)? {
                solid::RectangleAttempt::Ready(layout) => Some(layout),
                solid::RectangleAttempt::WidthLimited { factor, point_mm } => {
                    b.charge(256, 1)?; // bounded factor message before formatting
                    issue(&mut result, "solid_spacing_unresolved",
                        &format!("Equal solid cells require spacing factor {factor}, above the pinned QIDI 1.2 limit; fixed-width rows and their actual residual are retained."),
                        Some(point_mm), b)?;
                    None
                }
                solid::RectangleAttempt::Other => {
                    trace_fill_work("before_general_fill", b);
                    solid::general_fill(&mut result, &center, effective_inset, &center_rule, &allowance, input, features, height, b)?;
                    trace_fill_work("after_general_fill", b);
                    None
                },
            }
        } else { None };
        if let Some(layout) = layout {
            result.ordering = FillOrdering::BoundaryContourThenMonotonicRows;
            result.boundary_path_count = 1;
            result.actual_spacing_mm = Some(layout.accounting.row_pitch_mm);
            result.actual_phase_mm = layout.accounting.first_row_coordinate_mm;
            append_path(&mut result, &layout.boundary, policy.width_mm, height, input, features, b)?;
            for index in 0..layout.accounting.row_count {
                let row = layout.accounting.first_row_coordinate_mm + index as f64 * layout.accounting.row_pitch_mm;
                let xy = match policy.axis {
                    Axis::X => [[layout.row_start, row], [layout.row_end, row]],
                    Axis::Y => [[row, layout.row_start], [row, layout.row_end]],
                };
                append_path(&mut result, &xy, layout.accounting.row_width_mm, height, input, features, b)?;
            }
            result.solid_cells = Some(layout.accounting);
        } else if result.general_solid.is_none() && fraction > 0. && !center.regions.is_empty() {
            let pitch = if let Some(reference) = &result.sparse_lattice {
                reference.pitch_ticks.ok_or_else(|| p::error("fill_spacing", "Positive sparse fraction needs a reference pitch."))?
            } else {
                let requested = area / height / fraction;
                let pitch_f = (requested / policy.accuracy.quantum_mm).floor();
                if !pitch_f.is_finite() || pitch_f < 1. || pitch_f > policy.accuracy.max_coordinate_ticks as f64 {
                    return Err(p::error("fill_spacing", "Physical row pitch is unresolved or out of range."));
                }
                pitch_f as i64
            };
            result.actual_spacing_mm = Some(q.mm(pitch));
            let clipped = clip::rows(&center, policy.axis, pitch, q.tick(policy.phase_mm)?, b)?;
            result.unresolved_intervals = clipped.collapsed;
            for [a,z] in clipped.spans {
                append_path(&mut result, &[[q.mm(a.x), q.mm(a.y)], [q.mm(z.x), q.mm(z.y)]],
                    policy.width_mm, height, input, features, b)?;
            }
        }
        if result.input_coordinate_rounding_error_mm > 0. {
            result.centerline_error_bound_mm = (result.centerline_error_bound_mm
                + result.input_coordinate_rounding_error_mm).next_up();
            if result.centerline_error_bound_mm > policy.accuracy.max_boundary_error_mm {
                return Err(p::error("numeric_uncertainty", "Input coordinate rounding exhausts fill feature accuracy."));
            }
        }
        let (mut desired, mut compensation) = (0., 0.);
        for path in &result.paths {
            b.charge(0, 1)?;
            let term = path.desired_volume_mm3 - compensation;
            let next = desired + term;
            compensation = (next - desired) - term;
            desired = next;
        }
        if !desired.is_finite() { return Err(p::error("numeric_overflow", "Fill desired volume overflow.")); }
        result.volumes.desired_mm3 = Some(desired);
        if let Some(reference) = &mut result.sparse_lattice {
            for region in &target.regions {
                b.charge(0, region.outer.points.len() as u64)?;
                for hole in &region.holes { b.charge(0, hole.points.len() as u64)?; }
            }
            let area = target.area_mm2(&policy.accuracy)?;
            reference.finite_target_intended_volume_ratio = if area == 0. { None } else {
                let ratio = desired / (area * height);
                if !ratio.is_finite() { return Err(p::error("numeric_overflow", "Sparse finite-target volume ratio overflow.")); }
                Some(ratio)
            };
        }
        if let Some(cells) = &result.solid_cells {
            let scale = desired.abs().max(cells.ownership_cell_intended_volume_mm3.abs()).max(1.);
            if (desired - cells.ownership_cell_intended_volume_mm3).abs() > 128. * f64::EPSILON * scale {
                return Err(p::error("fill_volume_accounting", "Actual boundary and row paths do not conserve solid ownership-cell volume."));
            }
        }
        if let Some(general) = &result.general_solid {
            let scale = desired.abs().max(general.intended_volume_mm3.abs()).max(1.);
            if (desired-general.intended_volume_mm3).abs() > 256. * f64::EPSILON * scale
                || general.allocations.len() != result.paths.len() {
                return Err(p::error("fill_volume_accounting", "General solid path allocations do not reconcile"));
            }
        }
        let sweep_topology_start = result.topology.len();
        trace_fill_work("before_initial_sweep", b);
        if !result.paths.is_empty() {
            let (coverage, construction) = sweep_fill_paths(&result.paths,
                result.centerline_error_bound_mm, policy, &mut result.topology, b)?;
            result.coverage = coverage;
            result.sweep_construction = Some(construction);
        }
        trace_fill_work("after_initial_sweep", b);
        let mut accepted_overlap = None;
        if !matches!(kind, FillKind::Sparse { .. }) && result.general_solid.is_some() {
            let prior_bytes = result.retained_bytes()?;
            b.temporary(|b| {
                trace_fill_work("before_uncovered_plan", b);
                let Some(plan) = solid::plan_uncovered_branch(&result, &center, &allowance, height, b)?
                    else {
                        trace_fill_work("uncovered_plan_none", b);
                        return Ok(((), 0));
                    };
                trace_fill_work("uncovered_plan_some", b);
                let first = plan.children[0].original_path_index;
                let mut proposed = solid::materialize_branch(&result, &plan, input, features, height, b)?;
                // A separate ordered vector leaves the accepted base intact
                // across every trial error. Charge each copied path's actual
                // nested heap before cloning it, including memberships.
                reserve::<d::NativePath>(result.paths.len() + 4, b)?;
                let mut trial_paths = Vec::with_capacity(result.paths.len() + 4);
                for (i, path) in result.paths.iter().enumerate() {
                    if i == first { trial_paths.append(&mut proposed); }
                    if (first..first + 3).contains(&i) { continue; }
                    let mut bytes = path.id.capacity() + path.object_id.capacity()
                        + path.material_id.capacity() + path.stratum.id.capacity()
                        + path.points.capacity() * std::mem::size_of::<d::PointMm>()
                        + path.memberships.capacity() * std::mem::size_of::<Vec<d::FeatureMembership>>();
                    for members in &path.memberships {
                        bytes += members.capacity() * std::mem::size_of::<d::FeatureMembership>();
                        for member in members { bytes += member.feature_id.capacity(); }
                    }
                    b.charge(bytes as u64, 1)?;
                    trial_paths.push(path.clone());
                }
                let mut trial_topology = Vec::new();
                let original_arc_mm = result.sweep_construction.as_ref()
                    .ok_or_else(|| p::error("fill_geometry", "Missing original sweep construction"))?
                    .arc_tolerance_mm;
                let swept = sweep_fill_paths_with_arc(&trial_paths,
                    result.centerline_error_bound_mm.max(plan.required_centerline_error_mm),
                    policy, Some(original_arc_mm), &mut trial_topology, b);
                let (coverage, construction) = match swept {
                    Ok(v) => v,
                    Err(e) if e.code == "numeric_uncertainty" || e.code == "fill_geometry" => {
                        if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
                            eprintln!("connected_end uncovered_trial_soft_error code={} work_left={}",
                                e.code, b.backend_allowance().0);
                        }
                        return Ok(((), 0));
                    },
                    Err(e) => return Err(e),
                };
                trace_fill_work("after_uncovered_trial_sweep", b);
                reserve::<d::NativePath>(7, b)?;
                let replacement: Vec<_> = trial_paths.drain(first..first + 7).collect();
                if !solid::accept_audited_branch(&mut result, plan, replacement, coverage,
                    construction, &allowance, input, features, height, b)? {
                    trace_fill_work("uncovered_branch_rejected", b);
                    return Ok(((), 0));
                }
                trace_fill_work("uncovered_branch_adopted", b);
                result.topology.truncate(sweep_topology_start);
                for stage in trial_topology {
                    grow(&mut result.topology, b)?;
                    result.topology.push(stage);
                }
                let retained = result.retained_bytes()?.saturating_sub(prior_bytes);
                Ok(((), retained))
            })?;
            trace_fill_work("after_uncovered_branch", b);
        }
        if !matches!(kind, FillKind::Sparse { .. }) && result.general_solid.is_some() {
            let prior_bytes = result.retained_bytes()?;
            b.temporary(|b| {
                trace_fill_work("before_connected_plan", b);
                let plan = match solid::plan_connected_ends(
                    &result, input.section, &center, &allowance, height, b) {
                    Ok(Some(value)) => {
                        if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
                            eprintln!("connected_end glue=plan_ready work_left={}", b.backend_allowance().0);
                        }
                        value
                    },
                    Ok(None) => return Ok(((), 0)),
                    Err(e) if e.code == "numeric_uncertainty"
                        || e.code == "fill_geometry" => {
                        if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
                            eprintln!("connected_end glue=plan_soft_error code={}", e.code);
                        }
                        return Ok(((), 0));
                    },
                    Err(e) => return Err(e),
                };
                let trial_paths = match solid::materialize_connected_ends(
                    &result, &plan, input, features, height, b) {
                    Ok(value) => value,
                    Err(e) if e.code == "numeric_uncertainty"
                        || e.code == "fill_geometry" => {
                        if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
                            eprintln!("connected_end glue=materialize_soft_error code={}", e.code);
                        }
                        return Ok(((), 0));
                    },
                    Err(e) => return Err(e),
                };
                let mut trial_topology = Vec::new();
                trace_fill_work("before_connected_sweep", b);
                let swept = sweep_fill_paths_with_arc(
                    &trial_paths, result.centerline_error_bound_mm,
                    policy, Some(plan.original_arc_tolerance_mm),
                    &mut trial_topology, b);
                let (coverage, construction) = match swept {
                    Ok(value) => value,
                    Err(e) if e.code == "numeric_uncertainty"
                        || e.code == "fill_geometry" => {
                        if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
                            eprintln!("connected_end glue=sweep_soft_error code={}", e.code);
                        }
                        return Ok(((), 0));
                    },
                    Err(e) => return Err(e),
                };
                trace_fill_work("before_connected_accept", b);
                match solid::accept_connected_ends(&mut result, plan, trial_paths,
                    coverage, construction, &allowance, input, features, height,
                    &mut accepted_overlap, b) {
                    Ok(true) => {
                        if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
                            eprintln!("connected_end glue=accepted work_left={}", b.backend_allowance().0);
                        }
                    },
                    Ok(false) => {
                        if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
                            eprintln!("connected_end glue=accept_refused");
                        }
                        return Ok(((), 0));
                    },
                    Err(e) if e.code == "numeric_uncertainty"
                        || e.code == "fill_geometry" => {
                        if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
                            eprintln!("connected_end glue=accept_soft_error code={}", e.code);
                        }
                        return Ok(((), 0));
                    },
                    Err(e) => return Err(e),
                }
                result.topology.truncate(sweep_topology_start);
                for stage in trial_topology {
                    grow(&mut result.topology, b)?;
                    result.topology.push(stage);
                }
                let retained = result.retained_bytes()?.saturating_sub(prior_bytes)
                    .checked_add(accepted_overlap.as_ref().map_or(0, |proof: &AcceptedOverlap| {
                        proof.operands_sha256.capacity() as u64
                    }))
                    .ok_or_else(|| p::error("resource_budget", "Accepted overlap storage overflow"))?;
                Ok(((), retained))
            })?;
        }
        trace_fill_work("before_multiplicity", b);
        solid::measure_multiplicity(&mut result,height,b)?;
        trace_fill_work("after_multiplicity", b);
        result.unfilled = boolean(target, &result.coverage, BooleanOp::Difference, "unfilled_target", &policy.accuracy, &mut result.topology, b)?;
        trace_fill_work("after_unfilled", b);
        result.excess = boolean(&result.coverage, &allowance, BooleanOp::Difference, "outside_overlap_allowance", &policy.accuracy, &mut result.topology, b)?;
        trace_fill_work("after_excess", b);
        result.wall_overlap = boolean(&result.coverage, &input.walls.coverage, BooleanOp::Intersection, "actual_wall_overlap", &policy.accuracy, &mut result.topology, b)?;
        trace_fill_work("after_wall_overlap", b);
        result.wall_overlap_nominal_area_mm2 = result.wall_overlap.area_mm2(&policy.accuracy)?;
        result.wall_overlap_area_height_proxy_mm3 = result.wall_overlap_nominal_area_mm2 * height;
        if let (Some(proof), Some(evidence)) = (backing, result.junction_backing.as_mut()) {
            evidence.overlap = boolean(&result.coverage, proof.coverage,
                BooleanOp::Intersection, "actual_fill_junction_overlap",
                &policy.accuracy, &mut result.topology, b)?;
            evidence.overlap_nominal_area_mm2 = evidence.overlap.area_mm2(&policy.accuracy)?;
            evidence.overlap_area_height_proxy_mm3 = evidence.overlap_nominal_area_mm2 * height;
            evidence.bridge_overlap = boolean(&result.coverage, &proof.generation.coverage,
                BooleanOp::Intersection, "actual_fill_full_bridge_overlap",
                &policy.accuracy, &mut result.topology, b)?;
            evidence.bridge_overlap_nominal_area_mm2 =
                evidence.bridge_overlap.area_mm2(&policy.accuracy)?;
            evidence.bridge_overlap_area_height_proxy_mm3 =
                evidence.bridge_overlap_nominal_area_mm2 * height;
        }
        trace_fill_work("before_overlap_distance", b);
        let beyond_target = boolean(&result.coverage, target, BooleanOp::Difference, "overlap_distance_domain", &policy.accuracy, &mut result.topology, b)?;
        if !beyond_target.regions.is_empty() {
            let measured = final_overlap_measure(accepted_overlap.as_ref(),
                &result.coverage, target, policy, &beyond_target, b)?;
            if measured.maximum_distance_upper_bound_mm > policy.wall_overlap_mm {
                issue(&mut result, "fill_overlap_bound", "Whole-region distance cannot certify the declared maximum wall overlap.", measured.worst_point_mm, b)?;
            }
            if let Some(evidence) = result.junction_backing.as_mut() {
                evidence.overlap_distance = Some(measured.clone());
            }
            result.wall_overlap_distance = Some(measured);
        }
        trace_fill_work("after_overlap_distance", b);
        if !result.excess.regions.is_empty() { issue(&mut result, "fill_excess", "Actual swept fill exceeds the bounded overlap/source allowance.", None, b)?; }
        if !matches!(kind, FillKind::Sparse { .. }) && !result.unfilled.regions.is_empty() {
            issue(&mut result, "incomplete_solid", "Required solid residual remains uncovered; narrow gaps and edge scallops are retained.", None, b)?;
        }
        for feature in features.features.iter().filter(|f| f.object_id == input.section.object.id) {
            let object_role = match input.section.object.role {
                m::ObjectRole::FinishedModel => d::ObjectRole::FinishedModel,
                m::ObjectRole::SacrificialPin => d::ObjectRole::SacrificialPin,
            };
            if !matches!(&feature.rule, d::CoverageRule::Empty { forbidden_roles } if forbidden_roles.contains(&object_role))
                || q.mm(result.slab.top) <= feature.bounds.min.0[2] || q.mm(result.slab.bottom) >= feature.bounds.max.0[2] { continue; }
            let lo = feature.bounds.min.0; let hi = feature.bounds.max.0;
            reserve::<p::Ring>(1,b)?;
            reserve::<p::Point>(4,b)?;
            let opening = PolygonSet::from_rings(vec![p::Ring { points: vec![q.point([lo[0],lo[1]])?, q.point([hi[0],lo[1]])?,
                q.point([hi[0],hi[1]])?, q.point([lo[0],hi[1]])?] }], &policy.accuracy, b)?;
            let collision = boolean(&result.coverage, &opening, BooleanOp::Intersection, "protected_opening", &policy.accuracy, &mut result.topology, b)?;
            if !collision.regions.is_empty() {
                issue(&mut result, "protected_opening_obstructed", "Fill sweep intersects an independently bound protected opening.", Some([lo[0],lo[1]]), b)?;
                reserve::<String>(1,b)?; b.charge(feature.id.len() as u64,0)?;
                result.issues.last_mut().unwrap().feature_ids.push(feature.id.clone());
            }
        }
        b.charge(0, result.paths.len() as u64)?;
        if result.paths.iter().any(|path| path.bead.width_mm < policy.nozzle_diameter_mm) {
            issue(&mut result, "fill_width_process_unqualified", "Sub-nozzle fill width has no independently bound process qualification here; geometry does not qualify arbitrary skinny extrusion.", None, b)?;
        }
        result.complete_nominal_solid = !matches!(kind, FillKind::Sparse { .. }) && result.unfilled.regions.is_empty()
            && result.excess.regions.is_empty() && result.issues.is_empty();
        result.foundation_classification_required = !result.paths.is_empty();
        if result.foundation_classification_required {
            issue(&mut result, "foundation_unclassified", "Actual fill coverage needs earlier-deposition/bed, overhang, contact or anchored-bridge classification. No support is inferred from section material or sparse tips.", None, b)?;
        }
        let bytes = result.retained_bytes()?;
        Ok((result, bytes))
    })
}
impl FillResult {
    fn retained_bytes(&self) -> p::Result<u64> {
        let mut n = self.source_sha256.capacity()
            + self.section_sha256.capacity()
            + self.wall_input_sha256.capacity()
            + self.path_geometry_sha256.capacity()
            + self.object_id.capacity()
            + self.overlap_limit.reference_settings_sha256.capacity();
        if let Some(reference) = &self.sparse_lattice {
            n += reference.heap_bytes();
        }
        if let Some(choice) = &self.prior_aligned_sparse {
            n += choice.previous_fill_sha256.capacity();
        }
        if let Some(backing) = &self.junction_backing {
            n += backing.generation_sha256.capacity()
                + backing.junction_coverage_sha256.capacity()
                + backing.junction_path_ids.capacity() * std::mem::size_of::<String>();
            n += backing
                .junction_path_ids
                .iter()
                .map(|id| id.capacity())
                .sum::<usize>();
        }
        n += self.paths.capacity() * std::mem::size_of::<d::NativePath>();
        n += self.unresolved_intervals.capacity() * std::mem::size_of::<[p::Point; 2]>();
        n += self.issues.capacity() * std::mem::size_of::<walls::LocatedIssue>();
        for issue in &self.issues {
            n += issue.code.capacity()
                + issue.message.capacity()
                + issue.object_id.capacity()
                + issue.feature_ids.capacity() * std::mem::size_of::<String>();
            for s in &issue.feature_ids {
                n += s.capacity();
            }
        }
        for path in &self.paths {
            n += path.id.capacity()
                + path.object_id.capacity()
                + path.material_id.capacity()
                + path.stratum.id.capacity()
                + path.points.capacity() * std::mem::size_of::<d::PointMm>()
                + path.memberships.capacity() * std::mem::size_of::<Vec<d::FeatureMembership>>();
            for members in &path.memberships {
                n += members.capacity() * std::mem::size_of::<d::FeatureMembership>();
                for m in members {
                    n += m.feature_id.capacity();
                }
            }
        }
        let mut bytes = n as u64;
        if let Some(general) = &self.general_solid {
            bytes = bytes
                .checked_add(general.retained_bytes()?)
                .ok_or_else(|| p::error("resource_budget", "General fill output overflow"))?;
        }
        for region in [
            &self.target,
            &self.coverage,
            &self.unfilled,
            &self.excess,
            &self.wall_overlap,
        ] {
            bytes = bytes
                .checked_add(region.retained_bytes()?)
                .ok_or_else(|| p::error("resource_budget", "Fill output overflow"))?;
        }
        if let Some(backing) = &self.junction_backing {
            bytes = bytes
                .checked_add(backing.overlap.retained_bytes()?)
                .ok_or_else(|| p::error("resource_budget", "Junction overlap output overflow"))?;
            bytes = bytes
                .checked_add(backing.bridge_overlap.retained_bytes()?)
                .ok_or_else(|| p::error("resource_budget", "Bridge overlap output overflow"))?;
        }
        bytes
            .checked_add(stages_bytes(&self.topology)?)
            .ok_or_else(|| p::error("resource_budget", "Fill output overflow"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_overlap_reuses_only_exact_final_operands() {
        let resources = m::ResourceBudget {
            memory_bytes: 16 * 1024 * 1024,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1024,
        };
        let mut b = WorkBudget::new(&resources).unwrap();
        let policy = policy();
        let rect = |lo_x: i64, hi_x: i64, b: &mut WorkBudget| {
            PolygonSet::from_rings(vec![p::Ring { points: vec![
                p::Point { x: lo_x, y: 0 },
                p::Point { x: hi_x, y: 0 },
                p::Point { x: hi_x, y: 100_000 },
                p::Point { x: lo_x, y: 100_000 },
            ] }], &policy.accuracy, b).unwrap()
        };
        let target = rect(0, 100_000, &mut b);
        let coverage = rect(-1_000, 100_000, &mut b);
        let beyond = coverage.boolean(&target, BooleanOp::Difference,
            &policy.accuracy, &mut b).unwrap().polygons;
        let measured = domain::measure_overlap(&beyond, &target, &policy, &mut b).unwrap();
        assert!(measured.maximum_distance_upper_bound_mm < policy.wall_overlap_mm);
        let accepted = AcceptedOverlap {
            operands_sha256: overlap_operands_hash(
                &coverage, &target, &policy, &beyond, &mut b,
            ).unwrap(),
            measured: measured.clone(),
        };
        let exact = final_overlap_measure(Some(&accepted), &coverage,
            &target, &policy, &beyond, &mut b).unwrap();
        assert_eq!(serde_json::to_value(exact).unwrap(),
            serde_json::to_value(&measured).unwrap());

        // A wider emitted footprint changes the actual whole-region maximum.
        // Its final Boolean operand must get a fresh measurement, not the old
        // passing certificate, even while target and policy remain unchanged.
        let changed_coverage = rect(-4_000, 100_000, &mut b);
        let changed_beyond = changed_coverage.boolean(&target,
            BooleanOp::Difference, &policy.accuracy, &mut b).unwrap().polygons;
        let changed = final_overlap_measure(Some(&accepted), &changed_coverage,
            &target, &policy, &changed_beyond, &mut b).unwrap();
        assert!(changed.maximum_observed_distance_mm
            > measured.maximum_observed_distance_mm + 0.02);
        let direct = domain::measure_overlap(&changed_beyond, &target, &policy, &mut b).unwrap();
        assert_eq!(serde_json::to_value(changed).unwrap(),
            serde_json::to_value(direct).unwrap());

        let mut changed_policy = policy.clone();
        changed_policy.overlap_check_step_mm = 0.005;
        let policy_measure = final_overlap_measure(Some(&accepted), &coverage,
            &target, &changed_policy, &beyond, &mut b).unwrap();
        assert!(policy_measure.boundary.samples > measured.boundary.samples);
    }

    fn policy() -> FillPolicy {
        FillPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.09,
            phase_mm: 0.07,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: AccuracyPolicy::default(),
        }
    }

    fn straight_rows(
        center: f64,
        count: usize,
        policy: &FillPolicy,
    ) -> p::Result<SweepConstruction> {
        let q = Quantizer::new(&policy.accuracy)?;
        let radius_error = (q.mm(q.tick(policy.width_mm / 2.)?) - policy.width_mm / 2.).abs();
        let depth = if count == 0 {
            0
        } else {
            usize::BITS - (count - 1).leading_zeros() + 1
        };
        sweep_construction(center, depth, radius_error, 1, policy)
    }

    #[test]
    fn sweep_tightens_construction_without_discarding_inherited_error() {
        let mut policy = policy();
        let inherited = 0.0046;
        // The originally requested approximation cannot fit even before a
        // union. Tightening construction must not reset this inherited error.
        assert!(inherited + policy.arc_tolerance_mm > policy.accuracy.max_boundary_error_mm);
        let chosen = straight_rows(inherited, 32, &policy).unwrap();
        assert_eq!(chosen.inherited_centerline_error_mm, inherited);
        assert!(chosen.arc_tolerance_mm >= policy.accuracy.quantum_mm);
        assert!(chosen.arc_tolerance_mm < policy.arc_tolerance_mm);
        assert!(chosen.normalization_headroom_mm > 0.);
        assert!(chosen.post_sweep_allowance_mm >= 10. * policy.accuracy.quantum_mm);
        assert!(
            chosen.sweep_error_limit_mm + chosen.post_sweep_allowance_mm
                <= policy.accuracy.max_boundary_error_mm
        );
        assert!(
            inherited
                + chosen.radius_quantization_error_mm
                + chosen.kernel_rounding_error_mm
                + chosen.union_error_allowance_mm
                + chosen.arc_tolerance_mm
                <= chosen.sweep_error_limit_mm
        );

        // A tighter user maximum stays tight; nominal radius quantization is
        // independently present in the construction identity.
        policy.arc_tolerance_mm = 0.00002;
        policy.width_mm = 0.400007;
        let chosen = straight_rows(inherited, 32, &policy).unwrap();
        assert_eq!(chosen.arc_tolerance_mm, policy.arc_tolerance_mm);
        assert!(chosen.radius_quantization_error_mm > 0.000003);
        assert!(chosen.radius_quantization_error_mm < 0.000004);
        assert_eq!(chosen.inherited_centerline_error_mm, inherited);
    }

    #[test]
    fn unresolved_sweep_cannot_borrow_downstream_budget_or_reset_error() {
        let policy = policy();
        // This fits an individual arc/rounding/union under the original ceiling
        // but leaves no full downstream Boolean allowance. It must refuse.
        let inherited = 0.00489;
        assert!(
            inherited + policy.accuracy.quantum_mm * 4. < policy.accuracy.max_boundary_error_mm
        );
        assert_eq!(
            straight_rows(inherited, 1, &policy).unwrap_err().code,
            "numeric_uncertainty"
        );
        for inherited in [-0.001, f64::NAN, f64::INFINITY, 0.005, 0.006] {
            assert_eq!(
                straight_rows(inherited, 1, &policy).unwrap_err().code,
                "numeric_uncertainty"
            );
        }
        assert_eq!(
            straight_rows(0., 0, &policy).unwrap_err().code,
            "numeric_uncertainty"
        );
    }

    #[test]
    fn original_arc_survives_fitting_widths_but_refuses_an_unfunded_cohort() {
        let policy = policy();
        let original = sweep_construction(0.0047, 1, 0., 1, &policy).unwrap();
        let changed = sweep_construction_with_arc(
            0.0047,
            1,
            0.000003,
            1,
            &policy,
            Some(original.arc_tolerance_mm),
        )
        .unwrap();
        assert_eq!(changed.arc_tolerance_mm, original.arc_tolerance_mm);
        assert_eq!(changed.radius_quantization_error_mm, 0.000003);
        assert!(changed.normalization_headroom_mm < original.normalization_headroom_mm);
        // A second actual-width cohort spends another composition allowance.
        // Re-deriving a smaller arc would fit, but a branch cannot perturb
        // original path sweeps to make room for it.
        assert!(sweep_construction(0.0047, 1, 0.000003, 2, &policy).is_ok());
        assert_eq!(
            sweep_construction_with_arc(
                0.0047,
                1,
                0.000003,
                2,
                &policy,
                Some(original.arc_tolerance_mm),
            )
            .unwrap_err()
            .code,
            "numeric_uncertainty"
        );
    }
}
