//! Nominal whole-source-layer geometry, independently of strict FS06 residuals.
//!
//! This consumes the actual source section and its hash-bound FS05/FS06 products.
//! It does not reopen a manufacturing source or qualify features, foundations,
//! commanded volume, thermal behaviour or physical print quality. Those gates
//! remain authoritative. In particular no protected-feature loss count is inferred.

use crate::{
    deposition as d,
    fill::{BridgeResult, FillKind, FillResult},
    manufacturing::canonical_hash_bounded,
    planar as p, walls,
};
use serde::{Deserialize, Serialize};
use std::mem::size_of;

// Public policy excerpt: its source_sha256 names the private source; the constant
// below verifies this derivative, never claiming it is the source document.
const CORPUS: &[u8] = include_bytes!("../../../../profiles/fslicer/corpus-v3.json");
const CORPUS_SHA256: &str = "71d181bcce04faa7331c311f679d48c90953e9101d336bb662e55897deb266d4";
const BOUNDS_POINTER: &str = "/native_quality_bounds";

// Partial typed deserialization deliberately skips unrelated corpus fields. No
// Value tree, file read, caller-supplied replacement or adjustable tolerance.
#[derive(Deserialize)]
struct CorpusDocument {
    native_quality_bounds: CorpusBounds,
}
#[derive(Deserialize)]
struct Maximum<T> {
    max: T,
}
#[derive(Deserialize)]
struct CorpusBounds {
    boundary_error_mm: Maximum<f64>,
    coverage_deficit_fraction: Maximum<f64>,
    coverage_excess_fraction: Maximum<f64>,
    protected_features_lost: Maximum<u64>,
    required_openings_lost: Maximum<u64>,
}

/// Constructible only from the compiled, hash-pinned FS00 document. The two
/// frozen loss limits are recorded, not assertions that feature gates passed.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct QualityBounds {
    corpus_sha256: &'static str,
    json_pointer: &'static str,
    boundary_error_mm: f64,
    coverage_deficit_fraction: f64,
    coverage_excess_fraction: f64,
    protected_features_lost_max: u64,
    required_openings_lost_max: u64,
}
impl QualityBounds {
    pub fn frozen(b: &mut p::WorkBudget) -> p::Result<Self> {
        b.temporary(|b| {
            // The compiled input is borrowed. Reserve the parser's possible
            // string scratch before parsing skipped fields, plus the hash.
            b.charge(add(CORPUS.len() as u64, 64)?, CORPUS.len() as u64)?;
            if crate::evidence::digest_bytes(CORPUS) != CORPUS_SHA256 {
                return Err(p::error(
                    "quality_bounds_identity",
                    "Compiled FS00 corpus changed",
                ));
            }
            let doc: CorpusDocument = serde_json::from_slice(CORPUS)
                .map_err(|e| p::error("quality_bounds_document", e.to_string()))?;
            let v = doc.native_quality_bounds;
            if !v.boundary_error_mm.max.is_finite()
                || v.boundary_error_mm.max <= 0.
                || !v.coverage_deficit_fraction.max.is_finite()
                || !(0. ..1.).contains(&v.coverage_deficit_fraction.max)
                || !v.coverage_excess_fraction.max.is_finite()
                || !(0. ..1.).contains(&v.coverage_excess_fraction.max)
                || v.protected_features_lost.max != 0
                || v.required_openings_lost.max != 0
            {
                return Err(p::error(
                    "quality_bounds_document",
                    "Invalid frozen geometric bounds",
                ));
            }
            Ok((
                Self {
                    corpus_sha256: CORPUS_SHA256,
                    json_pointer: BOUNDS_POINTER,
                    boundary_error_mm: v.boundary_error_mm.max,
                    coverage_deficit_fraction: v.coverage_deficit_fraction.max,
                    coverage_excess_fraction: v.coverage_excess_fraction.max,
                    protected_features_lost_max: v.protected_features_lost.max,
                    required_openings_lost_max: v.required_openings_lost.max,
                },
                0,
            ))
        })
    }
}

#[derive(Debug, Serialize)]
pub struct LayerAcceptance {
    pub schema: &'static str,
    pub accepted: bool,
    pub object_id: String,
    pub source_sha256: String,
    pub section_sha256: String,
    pub wall_sha256: String,
    pub wall_policy_sha256: String,
    pub slab: p::LayerSlab,
    pub bounds: QualityBounds,
    pub effective_boundary_limit_mm: f64,
    pub boundary_sample_step_mm: f64,
    pub boundary_numerical_error_mm: f64,
    pub confinement_numerical_error_mm: f64,
    /// Original source uncertainty is disclosed, not interpreted as calibration.
    pub source_tessellation_error_mm: Option<f64>,
    pub areas: LayerAreas,
    pub checks: GeometryChecks,
    pub boundary: BoundaryEvidence,
    pub missing_distance_to_source_boundary: walls::RegionMeasure,
    pub source_holes: Vec<HoleCheck>,
    pub strict_fills: Vec<StrictFill>,
    /// Full generated circular bridge product included in this layer's geometry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge_sha256: Option<String>,
    /// The exact retained wall fragments measured above; original wall SHA
    /// remains recorded separately as the source-product identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_wall_partition_sha256: Option<String>,
    pub feature_requirements: &'static str,
    pub scope: &'static str,
}

#[derive(Debug, Serialize)]
pub struct LayerAreas {
    pub source_mm2: f64,
    pub sparse_target_union_mm2: f64,
    pub solid_target_union_mm2: f64,
    pub sparse_solid_target_overlap_mm2: f64,
    pub targets_outside_source_mm2: f64,
    pub required_mm2: f64,
    pub coverage_mm2: f64,
    pub missing_mm2: f64,
    /// Coverage outside the entire source, not coverage in the sparse exclusion.
    pub excess_mm2: f64,
    /// None only for an explicitly empty required domain; never divide by zero.
    pub deficit_fraction: Option<f64>,
    pub excess_fraction: Option<f64>,
    pub empty_required_domain: bool,
}
#[derive(Debug, Serialize)]
pub struct GeometryChecks {
    pub declared_targets_inside_source: bool,
    pub sparse_exclusion_preserves_solid_targets: bool,
    pub required_area_or_exact_empty_domain: bool,
    pub source_boundary_deficit: bool,
    pub coverage_deficit_fraction: bool,
    pub coverage_excess_fraction: bool,
    pub whole_missing_confined_to_source_boundary: bool,
    pub all_source_holes_empty: bool,
}
impl GeometryChecks {
    fn all(&self) -> bool {
        self.declared_targets_inside_source
            && self.sparse_exclusion_preserves_solid_targets
            && self.required_area_or_exact_empty_domain
            && self.source_boundary_deficit
            && self.coverage_deficit_fraction
            && self.coverage_excess_fraction
            && self.whole_missing_confined_to_source_boundary
            && self.all_source_holes_empty
    }
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryMethod {
    /// A subset's deficit upper-bounds the union's deficit. Not an exact union metric.
    ConstantWidthWallsConservativeSubset,
    AllVariableWidthFillSegments,
    SelectedWallBridgeAndFillSegments,
    EmptySource,
    MissingPaths,
}
#[derive(Debug, Serialize)]
pub struct BoundaryEvidence {
    pub method: BoundaryMethod,
    /// MissingPaths is an explicit failed predicate, not an infinite JSON float.
    pub measure: Option<walls::BoundaryMeasure>,
}
#[derive(Debug, Serialize)]
pub struct HoleCheck {
    pub source_region_index: usize,
    pub source_hole_index: usize,
    /// Actual void inside this ring, excluding any nested source islands.
    pub area_mm2: f64,
    pub coverage_intersection_mm2: f64,
    pub empty: bool,
}
#[derive(Debug, Serialize)]
pub struct StrictFill {
    pub original_fill_index: usize,
    /// Binds the unchanged complete fill artifact, including every issue and path.
    pub fill_sha256: String,
    pub path_geometry_sha256: String,
    pub kind: FillKind,
    pub complete_nominal_solid: bool,
    pub target_area_mm2: f64,
    pub coverage_area_mm2: f64,
    pub unfilled_area_mm2: f64,
    pub excess_area_mm2: f64,
    pub unfilled_regions: usize,
    pub excess_regions: usize,
    pub issues_count: usize,
    pub issues_sha256: String,
    /// Explicit evidence when a strict solid residual survives nominal acceptance.
    /// This never changes complete_nominal_solid or clears any original issue.
    pub nominal_residual_within_frozen_bounds: bool,
}

/// Evaluate exactly one source layer. `fills` is the contiguous slice produced
/// for this layer; `first_fill_index` is its original index in the native package.
/// An invalid identity/resource/cancellation is an error, never an accepted row.
pub fn evaluate_layer(
    section: &p::LayerSection,
    wall: &walls::LayerWalls,
    fills: &[FillResult],
    first_fill_index: usize,
    policy: &walls::WallPolicy,
    bounds: &QualityBounds,
    b: &mut p::WorkBudget,
) -> p::Result<LayerAcceptance> {
    evaluate_layer_with_bridge(
        section,
        wall,
        fills,
        None,
        None,
        first_fill_index,
        policy,
        bounds,
        b,
    )
}

/// The optional bridge is a complete source-bound FS06 product. Its actual
/// swept footprint and original target join the ordinary fills; the independent
/// bridge foundation and process replay remain mandatory downstream.
pub(crate) fn evaluate_layer_with_bridge(
    section: &p::LayerSection,
    wall: &walls::LayerWalls,
    fills: &[FillResult],
    bridge: Option<&BridgeResult>,
    bridge_wall: Option<&crate::fill::BridgeWallPartition>,
    first_fill_index: usize,
    policy: &walls::WallPolicy,
    bounds: &QualityBounds,
    b: &mut p::WorkBudget,
) -> p::Result<LayerAcceptance> {
    b.temporary(|b| {
        b.charge(size_of::<LayerAcceptance>() as u64, 1)?;
        let q = p::Quantizer::new(&policy.accuracy)?;
        if !policy.boundary_sample_step_mm.is_finite()
            || policy.boundary_sample_step_mm <= 0.
            || !policy.max_boundary_deviation_mm.is_finite()
            || policy.max_boundary_deviation_mm < 0.
        {
            return Err(p::error("invalid_policy", "Invalid original wall boundary policy"));
        }
        first_fill_index.checked_add(fills.len()).ok_or_else(overflow)?;
        section.validate_source_geometry(&policy.accuracy, b)?;
        nonnegative(section.numerical_error_bound_mm)?;
        nonnegative(wall.numerical_error_bound_mm)?;
        if let Some(v) = section.source_tessellation_error_mm { nonnegative(v)?; }
        let section_sha256 = canonical_hash_bounded(section, b)?;
        let wall_policy_sha256 = canonical_hash_bounded(policy, b)?;
        if wall.object_id != section.object.id
            || wall.source_sha256 != section.object.geometry.artifact.sha256
            || wall.slab != section.slab
            || wall.section_sha256 != section_sha256
            || wall.policy_sha256 != wall_policy_sha256
        {
            return Err(p::error("quality_input_identity", "Wall product does not bind this exact section/policy"));
        }
        let wall_sha256 = canonical_hash_bounded(wall, b)?;
        wall.coverage.validate(&policy.accuracy, b)?;
        for path in wall.paths.values() { validate_path(path, &q, b)?; }
        if bridge.is_some() != bridge_wall.is_some() {
            return Err(p::error("quality_input_identity", "A selected bridge requires its selected wall fragments"));
        }
        if let Some(partition) = bridge_wall {
            if partition.original_wall_sha256 != wall_sha256
                || bridge.is_none_or(|v| v.sha256 != partition.bridge_generation_sha256) {
                return Err(p::error("quality_input_identity", "Selected wall partition differs from source wall or bridge"));
            }
            for path in &partition.paths { validate_path(path, &q, b)?; }
        }
        let mut strict_fills = vector::<StrictFill>(fills.len(), b)?;
        let mut sparse = empty(&policy.accuracy);
        let mut solid = empty(&policy.accuracy);
        let mut coverage = if let Some(partition) = bridge_wall {
            if partition.paths.is_empty() { empty(&policy.accuracy) }
            else { walls::sweep_fixed_width(&partition.paths, policy,
                wall.numerical_error_bound_mm, b).map_err(wall_error)?.0 }
        } else { clone_polygon(&wall.coverage, b)? };
        let mut fill_error = 0f64;
        for (offset, fill) in fills.iter().enumerate() {
            b.checkpoint()?;
            if fill.object_id != section.object.id
                || fill.source_sha256 != wall.source_sha256
                || fill.section_sha256 != section_sha256
                || fill.wall_input_sha256 != wall_sha256
                || fill.slab != section.slab
                || fill.policy.accuracy != policy.accuracy
            {
                return Err(p::error("quality_input_identity", "Fill product does not bind this exact section/wall/accuracy"));
            }
            if let FillKind::Sparse { fraction } = fill.kind {
                if !fraction.is_finite() || !(0. ..1.).contains(&fraction) {
                    return Err(p::error("fill_density", "Invalid declared sparse fraction"));
                }
            }
            for domain in [&fill.target, &fill.coverage, &fill.unfilled, &fill.excess] {
                domain.validate(&policy.accuracy, b)?;
            }
            for path in &fill.paths { validate_path(path, &q, b)?; }
            nonnegative(fill.centerline_error_bound_mm)?;
            fill_error = fill_error.max(fill.centerline_error_bound_mm);
            let target_union = if matches!(fill.kind, FillKind::Sparse { .. }) {
                &mut sparse
            } else { &mut solid };
            *target_union = boolean(target_union, &fill.target, p::BooleanOp::Union, &policy.accuracy, b)?;
            coverage = boolean(&coverage, &fill.coverage, p::BooleanOp::Union, &policy.accuracy, b)?;
            strict_fills.push(StrictFill {
                original_fill_index: first_fill_index + offset,
                fill_sha256: canonical_hash_bounded(fill, b)?,
                path_geometry_sha256: owned(&fill.path_geometry_sha256, b)?,
                kind: fill.kind,
                complete_nominal_solid: fill.complete_nominal_solid,
                target_area_mm2: area(&fill.target, &policy.accuracy, b)?,
                coverage_area_mm2: area(&fill.coverage, &policy.accuracy, b)?,
                unfilled_area_mm2: area(&fill.unfilled, &policy.accuracy, b)?,
                excess_area_mm2: area(&fill.excess, &policy.accuracy, b)?,
                unfilled_regions: fill.unfilled.regions.len(),
                excess_regions: fill.excess.regions.len(),
                issues_count: fill.issues.len(),
                issues_sha256: canonical_hash_bounded(&fill.issues, b)?,
                nominal_residual_within_frozen_bounds: false,
            });
        }
        let bridge_sha256 = if let Some(bridge) = bridge {
            if bridge.object_id != section.object.id
                || bridge.source_sha256 != section.object.geometry.artifact.sha256
                || bridge.section_sha256 != section_sha256
                || bridge.layer_index != section.slab.index
                || bridge.policy.accuracy != policy.accuracy
                || !bridge.process_pending
            {
                return Err(p::error("quality_input_identity", "Bridge product does not bind this exact source layer"));
            }
            for domain in [&bridge.target, &bridge.coverage, &bridge.junction_overlap, &bridge.unfilled, &bridge.excess] {
                domain.validate(&policy.accuracy, b)?;
            }
            for path in &bridge.paths { validate_path(path, &q, b)?; }
            for path in &bridge.junction_paths { validate_path(path, &q, b)?; }
            nonnegative(bridge.centerline_error_bound_mm)?;
            fill_error = fill_error.max(bridge.centerline_error_bound_mm);
            solid = boolean(&solid, &bridge.target, p::BooleanOp::Union, &policy.accuracy, b)?;
            coverage = boolean(&coverage, &bridge.coverage, p::BooleanOp::Union, &policy.accuracy, b)?;
            Some(owned(&bridge.sha256, b)?)
        } else { None };
        let source_error = section.numerical_error_bound_mm.max(section.polygons.boundary_error_bound_mm);
        // Include arithmetic roundoff in the declared numerical bound, not in
        // the frozen geometric tolerance. The existing cell checker also adds
        // its own four-grid-tick cell-distance arithmetic bound internally.
        let boundary_error = source_error + 4. * policy.accuracy.quantum_mm
            + if bridge_wall.is_some() { fill_error.max(wall.numerical_error_bound_mm) }
              else if wall.paths.is_empty() { fill_error } else { wall.numerical_error_bound_mm };
        nonnegative(boundary_error)?;
        let boundary = if section.polygons.regions.is_empty() {
            BoundaryEvidence { method: BoundaryMethod::EmptySource, measure: Some(zero_boundary()) }
        } else if let Some(partition) = bridge_wall {
            // Unlike the ordinary constant-width wall shortcut, this measures
            // every *selected* wall, bridge and fill segment. The old full
            // contour cannot supply a boundary witness after partition.
            let paths = partition.paths.iter().chain(bridge.into_iter().flat_map(|v| v.paths.iter()))
                .chain(bridge.into_iter().flat_map(|v| v.junction_paths.iter()))
                .chain(fills.iter().flat_map(|v| v.paths.iter()));
            BoundaryEvidence { method: BoundaryMethod::SelectedWallBridgeAndFillSegments,
                measure: Some(variable_boundary(&section.polygons, paths,
                    policy.boundary_sample_step_mm, boundary_error, b)?) }
        } else if !wall.paths.is_empty() {
            let measure = b.temporary(|b| {
                b.metadata(&wall.paths)?;
                let mut paths = vector::<d::NativePath>(wall.paths.len(), b)?;
                for path in wall.paths.values() { paths.push(path.clone()); }
                coordinate_reservation(paths.iter().map(|p| p.points.len()), false, b)?;
                let measure = walls::measure_boundary(&section.polygons, &paths,
                    policy.boundary_sample_step_mm, boundary_error, b).map_err(wall_error)?;
                Ok((measure, 0))
            })?;
            BoundaryEvidence { method: BoundaryMethod::ConstantWidthWallsConservativeSubset, measure: Some(measure) }
        } else {
            let paths = fills.iter().flat_map(|f| f.paths.iter());
            if paths.clone().next().is_none() {
                BoundaryEvidence { method: BoundaryMethod::MissingPaths, measure: None }
            } else {
                BoundaryEvidence { method: BoundaryMethod::AllVariableWidthFillSegments,
                    measure: Some(variable_boundary(&section.polygons, paths,
                        policy.boundary_sample_step_mm, boundary_error, b)?) }
            }
        };
        let geometry = geometry_checks(&section.polygons, &coverage, &sparse, &solid,
            source_error, policy, bounds, b)?;
        let boundary_pass = boundary.measure.as_ref().is_some_and(|m|
            m.maximum_deficit_upper_bound_mm <= bounds.boundary_error_mm.min(policy.max_boundary_deviation_mm));
        let mut checks = geometry.checks;
        checks.source_boundary_deficit = boundary_pass;
        let accepted = checks.all();
        for row in &mut strict_fills {
            row.nominal_residual_within_frozen_bounds = accepted
                && !matches!(row.kind, FillKind::Sparse { .. })
                && !row.complete_nominal_solid
                && (row.unfilled_regions != 0 || row.excess_regions != 0);
        }
        let report = LayerAcceptance {
            schema: "fslicer.nominal-layer-acceptance/1", accepted,
            object_id: owned(&section.object.id, b)?,
            source_sha256: owned(&section.object.geometry.artifact.sha256, b)?,
            section_sha256, wall_sha256, wall_policy_sha256,
            slab: section.slab.clone(), bounds: *bounds,
            effective_boundary_limit_mm: bounds.boundary_error_mm.min(policy.max_boundary_deviation_mm),
            boundary_sample_step_mm: policy.boundary_sample_step_mm,
            boundary_numerical_error_mm: boundary_error,
            confinement_numerical_error_mm: geometry.confinement_error,
            source_tessellation_error_mm: section.source_tessellation_error_mm,
            areas: geometry.areas, checks, boundary,
            missing_distance_to_source_boundary: geometry.confinement,
            source_holes: geometry.holes, strict_fills, bridge_sha256,
            selected_wall_partition_sha256: bridge_wall.map(|v| owned(&v.sha256, b)).transpose()?,
            feature_requirements: "unevaluated: protected selectors, authored required openings and narrower feature criteria remain separate authoritative gates",
            scope: "nominal XY geometry of the exact supplied source section and bound wall/fill products only; no source-file replay, physical, foundation, volume, thermal or full-feature qualification",
        };
        let retained = report_heap(&report)?;
        // Only the typed report escapes. The root stage writer owns its
        // separately charged/streamed encoding; no wire buffer is allocated here.
        Ok((report, retained))
    })
}

struct GeometricResult {
    areas: LayerAreas,
    checks: GeometryChecks,
    confinement: walls::RegionMeasure,
    confinement_error: f64,
    holes: Vec<HoleCheck>,
}

/// Complete region operations and all-cell confinement, shared by the public
/// evaluator and module geometry tests. No erosion or cropped interior domain.
fn geometry_checks(
    source: &p::PolygonSet,
    coverage: &p::PolygonSet,
    sparse: &p::PolygonSet,
    solid: &p::PolygonSet,
    source_error: f64,
    policy: &walls::WallPolicy,
    bounds: &QualityBounds,
    b: &mut p::WorkBudget,
) -> p::Result<GeometricResult> {
    let a = &policy.accuracy;
    let effective_boundary_limit_mm = bounds
        .boundary_error_mm
        .min(policy.max_boundary_deviation_mm);
    let required = boolean(source, sparse, p::BooleanOp::Difference, a, b)?;
    let missing = boolean(&required, coverage, p::BooleanOp::Difference, a, b)?;
    let excess = boolean(coverage, source, p::BooleanOp::Difference, a, b)?;
    let target_overlap = boolean(sparse, solid, p::BooleanOp::Intersection, a, b)?;
    let all_targets = boolean(sparse, solid, p::BooleanOp::Union, a, b)?;
    let outside_targets = boolean(&all_targets, source, p::BooleanOp::Difference, a, b)?;
    let required_area = area(&required, a, b)?;
    let missing_area = area(&missing, a, b)?;
    let excess_area = area(&excess, a, b)?;
    let empty_required = required.regions.is_empty();
    let exact_empty = empty_required && missing.regions.is_empty() && excess.regions.is_empty();
    let deficit_fraction = (required_area > 0.).then(|| missing_area / required_area);
    let excess_fraction = (required_area > 0.).then(|| excess_area / required_area);
    let confinement_error = source_error + missing.boundary_error_bound_mm;
    nonnegative(confinement_error)?;
    let confinement = b.temporary(|b| {
        if missing.regions.is_empty() {
            return Ok((
                walls::RegionMeasure {
                    boundary: zero_boundary(),
                    maximum_observed_distance_mm: 0.,
                    maximum_distance_upper_bound_mm: 0.,
                    cells: 0,
                    worst_point_mm: None,
                },
                0,
            ));
        }
        // The checker closes each coordinate vector with push(). Reserve its
        // growth as well as both full source/missing coordinate sets beforehand.
        coordinate_reservation(source.rings().map(|r| r.points.len()), true, b)?;
        coordinate_reservation(missing.rings().map(|r| r.points.len()), true, b)?;
        let measure = walls::measure_fill_excess(
            &missing,
            source,
            policy.boundary_sample_step_mm,
            confinement_error,
            effective_boundary_limit_mm,
            b,
        )
        .map_err(wall_error)?;
        Ok((measure, 0))
    })?;
    let hole_count = source.regions.iter().try_fold(0usize, |n, r| {
        n.checked_add(r.holes.len()).ok_or_else(overflow)
    })?;
    let mut holes = vector::<HoleCheck>(hole_count, b)?;
    for (ri, region) in source.regions.iter().enumerate() {
        for (hi, hole) in region.holes.iter().enumerate() {
            let row = b.temporary(|b| {
                let mut points = vector::<p::Point>(hole.points.len(), b)?;
                points.extend(hole.points.iter().rev().copied());
                let mut rings = vector::<p::Ring>(1, b)?;
                rings.push(p::Ring { points });
                let enclosed = p::PolygonSet::from_rings(rings, a, b)?;
                // A valid source island may lie inside another region's hole.
                // Its solid material is required above, never an obstruction.
                // Test the actual void against coverage without dropping the
                // island, any nested hole, or any portion of the source domain.
                let void = boolean(&enclosed, source, p::BooleanOp::Difference, a, b)?;
                let blocked = boolean(&void, coverage, p::BooleanOp::Intersection, a, b)?;
                let intersection = area(&blocked, a, b)?;
                Ok((
                    HoleCheck {
                        source_region_index: ri,
                        source_hole_index: hi,
                        area_mm2: area(&void, a, b)?,
                        coverage_intersection_mm2: intersection,
                        empty: blocked.regions.is_empty() && intersection == 0.,
                    },
                    0,
                ))
            })?;
            holes.push(row);
        }
    }
    let checks = GeometryChecks {
        declared_targets_inside_source: outside_targets.regions.is_empty(),
        sparse_exclusion_preserves_solid_targets: target_overlap.regions.is_empty(),
        required_area_or_exact_empty_domain: required_area > 0. || exact_empty,
        source_boundary_deficit: false, // actual path check assigned by caller
        coverage_deficit_fraction: deficit_fraction
            .map_or(exact_empty, |v| v <= bounds.coverage_deficit_fraction),
        coverage_excess_fraction: excess_fraction
            .map_or(exact_empty, |v| v <= bounds.coverage_excess_fraction),
        whole_missing_confined_to_source_boundary: confinement.maximum_distance_upper_bound_mm
            <= effective_boundary_limit_mm,
        all_source_holes_empty: holes.iter().all(|h| h.empty),
    };
    Ok(GeometricResult {
        areas: LayerAreas {
            source_mm2: area(source, a, b)?,
            sparse_target_union_mm2: area(sparse, a, b)?,
            solid_target_union_mm2: area(solid, a, b)?,
            sparse_solid_target_overlap_mm2: area(&target_overlap, a, b)?,
            targets_outside_source_mm2: area(&outside_targets, a, b)?,
            required_mm2: required_area,
            coverage_mm2: area(coverage, a, b)?,
            missing_mm2: missing_area,
            excess_mm2: excess_area,
            deficit_fraction,
            excess_fraction,
            empty_required_domain: empty_required,
        },
        checks,
        confinement,
        confinement_error,
        holes,
    })
}

fn variable_boundary<'a>(
    source: &p::PolygonSet,
    paths: impl Iterator<Item = &'a d::NativePath> + Clone,
    step: f64,
    error: f64,
    b: &mut p::WorkBudget,
) -> p::Result<walls::BoundaryMeasure> {
    let mut result = zero_boundary();
    for (ri, ring) in source.rings().enumerate() {
        for (a, z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            let a = [
                a.x as f64 * source.quantum_mm,
                a.y as f64 * source.quantum_mm,
            ];
            let z = [
                z.x as f64 * source.quantum_mm,
                z.y as f64 * source.quantum_mm,
            ];
            let length = (a[0] - z[0]).hypot(a[1] - z[1]);
            let count = (length / step).ceil().max(1.);
            // Same sampling guard as the existing constant-width checker.
            if !count.is_finite() || count > 10_000_000. {
                return Err(p::error(
                    "resource_budget",
                    "Boundary edge sampling exceeds ten million points",
                ));
            }
            let count = count as u64;
            b.charge(0, count + 1)?;
            let mut local = 0f64;
            for i in 0..=count {
                let t = i as f64 / count as f64;
                let point = [a[0] + t * (z[0] - a[0]), a[1] + t * (z[1] - a[1])];
                let mut deficit = f64::INFINITY;
                // Minimum across ALL actual radii/segments at THIS point.
                // Distance to their closed capsule union is 1-Lipschitz.
                for path in paths.clone() {
                    for pair in path.points.windows(2) {
                        b.charge(0, 1)?;
                        let distance = segment_distance(point, pair[0], pair[1]);
                        deficit = deficit.min((distance - path.bead.width_mm / 2.).max(0.));
                    }
                }
                if !deficit.is_finite() {
                    return Err(p::error(
                        "no_fill_paths",
                        "No actual segment witnesses the source boundary",
                    ));
                }
                local = local.max(deficit);
                result.samples = result.samples.checked_add(1).ok_or_else(overflow)?;
                if result.worst.is_none() || deficit > result.maximum_observed_deficit_mm {
                    result.maximum_observed_deficit_mm = deficit;
                    result.worst = Some(walls::BoundaryWitness {
                        ring: ri,
                        point_mm: point,
                        deficit_mm: deficit,
                    });
                }
            }
            result.maximum_deficit_upper_bound_mm = result
                .maximum_deficit_upper_bound_mm
                .max(local + length / count as f64 / 2. + error);
        }
    }
    Ok(result)
}
fn segment_distance(p: [f64; 2], a: d::PointMm, z: d::PointMm) -> f64 {
    let dx = z.0[0] - a.0[0];
    let dy = z.0[1] - a.0[1];
    let length2 = dx * dx + dy * dy;
    let t = if length2 == 0. {
        0.
    } else {
        (((p[0] - a.0[0]) * dx + (p[1] - a.0[1]) * dy) / length2).clamp(0., 1.)
    };
    (p[0] - a.0[0] - t * dx).hypot(p[1] - a.0[1] - t * dy)
}
fn validate_path(path: &d::NativePath, q: &p::Quantizer, b: &mut p::WorkBudget) -> p::Result<()> {
    if !path.bead.width_mm.is_finite() || path.bead.width_mm <= 0. || path.points.len() < 2 {
        return Err(p::error(
            "invalid_path",
            "Actual boundary witness requires a positive width and segments",
        ));
    }
    for point in &path.points {
        b.charge(0, 1)?;
        for coordinate in point.0 {
            q.tick(coordinate)?;
        }
    }
    Ok(())
}
fn zero_boundary() -> walls::BoundaryMeasure {
    walls::BoundaryMeasure {
        maximum_observed_deficit_mm: 0.,
        maximum_deficit_upper_bound_mm: 0.,
        samples: 0,
        worst: None,
    }
}
fn empty(a: &p::AccuracyPolicy) -> p::PolygonSet {
    let mut value = p::PolygonSet::empty();
    value.quantum_mm = a.quantum_mm;
    value
}
fn boolean(
    a: &p::PolygonSet,
    z: &p::PolygonSet,
    op: p::BooleanOp,
    accuracy: &p::AccuracyPolicy,
    b: &mut p::WorkBudget,
) -> p::Result<p::PolygonSet> {
    b.temporary(|b| {
        let output = a.boolean(z, op, accuracy, b)?.polygons;
        let retained = output.retained_bytes()?;
        Ok((output, retained))
    })
}
fn clone_polygon(value: &p::PolygonSet, b: &mut p::WorkBudget) -> p::Result<p::PolygonSet> {
    let work = value
        .rings()
        .try_fold(0, |n, r| add(n, r.points.len() as u64))?;
    b.charge(value.retained_bytes()?, work)?;
    Ok(value.clone())
}
fn area(value: &p::PolygonSet, a: &p::AccuracyPolicy, b: &mut p::WorkBudget) -> p::Result<f64> {
    for ring in value.rings() {
        b.charge(0, ring.points.len() as u64)?;
    }
    let v = value.area_mm2(a)?;
    nonnegative(v)?;
    if !value.regions.is_empty() && v == 0. {
        return Err(p::error(
            "quality_empty_area",
            "Nonempty domain has zero area",
        ));
    }
    Ok(v)
}
fn coordinate_reservation(
    counts: impl Iterator<Item = usize>,
    closed: bool,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    let mut rings = 0usize;
    for count in counts {
        rings = rings.checked_add(1).ok_or_else(overflow)?;
        // measure_fill_excess collects exactly n, then pushes the first point:
        // account both old n and replacement max(2n,4), before that allocation.
        let capacity = if closed {
            count
                .checked_mul(2)
                .ok_or_else(overflow)?
                .max(4)
                .checked_add(count)
                .ok_or_else(overflow)?
        } else {
            count
        };
        b.charge(bytes::<[f64; 2]>(capacity)?, count as u64)?;
    }
    // The flattened ring iterator's upper bound is unknown. Vec growth can
    // retain the next power-of-two capacity; also reserve its previous buffer.
    let capacity = if rings == 0 {
        0
    } else {
        rings
            .checked_next_power_of_two()
            .ok_or_else(overflow)?
            .max(4)
    };
    b.charge(
        add(
            bytes::<Vec<[f64; 2]>>(capacity)?,
            bytes::<Vec<[f64; 2]>>(capacity / 2)?,
        )?,
        rings as u64,
    )
}
fn vector<T>(len: usize, b: &mut p::WorkBudget) -> p::Result<Vec<T>> {
    b.charge(bytes::<T>(len)?, len as u64)?;
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| p::error("resource_budget", "Quality vector allocation failed"))?;
    if v.capacity() > len {
        b.charge(bytes::<T>(v.capacity() - len)?, 0)?;
    }
    Ok(v)
}
fn owned(s: &str, b: &mut p::WorkBudget) -> p::Result<String> {
    b.charge(s.len() as u64, s.len() as u64)?;
    Ok(s.to_owned())
}
fn bytes<T>(n: usize) -> p::Result<u64> {
    (n as u64)
        .checked_mul(size_of::<T>() as u64)
        .ok_or_else(overflow)
}
fn add(a: u64, z: u64) -> p::Result<u64> {
    a.checked_add(z).ok_or_else(overflow)
}
fn overflow() -> p::PlanarError {
    p::error("resource_budget", "Quality allocation/work count overflow")
}
fn nonnegative(v: f64) -> p::Result<()> {
    if v.is_finite() && v >= 0. {
        Ok(())
    } else {
        Err(p::error(
            "quality_numeric",
            "Nonfinite or negative nominal geometry measurement",
        ))
    }
}
fn wall_error(e: walls::WallError) -> p::PlanarError {
    p::error(&e.code, e.message)
}
fn report_heap(r: &LayerAcceptance) -> p::Result<u64> {
    let mut total = add(
        size_of::<LayerAcceptance>() as u64,
        add(
            bytes::<StrictFill>(r.strict_fills.capacity())?,
            bytes::<HoleCheck>(r.source_holes.capacity())?,
        )?,
    )?;
    for s in [
        &r.object_id,
        &r.source_sha256,
        &r.section_sha256,
        &r.wall_sha256,
        &r.wall_policy_sha256,
    ] {
        total = add(total, s.capacity() as u64)?;
    }
    if let Some(bridge) = &r.bridge_sha256 {
        total = add(total, bridge.capacity() as u64)?;
    }
    if let Some(partition) = &r.selected_wall_partition_sha256 {
        total = add(total, partition.capacity() as u64)?;
    }
    for f in &r.strict_fills {
        for s in [&f.fill_sha256, &f.path_geometry_sha256, &f.issues_sha256] {
            total = add(total, s.capacity() as u64)?;
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{evidence, fill, manufacturing as m};

    fn resources(memory_bytes: u64) -> m::ResourceBudget {
        m::ResourceBudget {
            memory_bytes,
            wall_time_seconds: 60,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        }
    }
    fn budget() -> p::WorkBudget {
        p::WorkBudget::new(&resources(512 * 1024 * 1024)).unwrap()
    }
    fn policy() -> walls::WallPolicy {
        walls::WallPolicy {
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            count: 1,
            spacing_mm: 0.42,
            order: walls::WallOrder::OuterFirst,
            join: p::OffsetJoin::Miter { limit: 2. },
            arc_tolerance_mm: 0.001,
            max_boundary_deviation_mm: 0.1,
            boundary_sample_step_mm: 0.01,
            tool: 0,
            accuracy: p::AccuracyPolicy::default(),
        }
    }
    fn ring(x: f64, y: f64, width: f64, height: f64) -> p::Ring {
        let q = p::Quantizer::new(&policy().accuracy).unwrap();
        p::Ring {
            points: [
                [x, y],
                [x + width, y],
                [x + width, y + height],
                [x, y + height],
            ]
            .map(|p| q.point(p).unwrap())
            .to_vec(),
        }
    }
    fn polygons(rings: Vec<p::Ring>, b: &mut p::WorkBudget) -> p::PolygonSet {
        p::PolygonSet::from_rings(rings, &policy().accuracy, b).unwrap()
    }
    fn rectangle(x: f64, y: f64, width: f64, height: f64, b: &mut p::WorkBudget) -> p::PolygonSet {
        polygons(vec![ring(x, y, width, height)], b)
    }
    fn geometric(
        source: &p::PolygonSet,
        coverage: &p::PolygonSet,
        sparse: &p::PolygonSet,
        solid: &p::PolygonSet,
        b: &mut p::WorkBudget,
    ) -> GeometricResult {
        let bounds = QualityBounds::frozen(b).unwrap();
        geometry_checks(
            source,
            coverage,
            sparse,
            solid,
            source.boundary_error_bound_mm,
            &policy(),
            &bounds,
            b,
        )
        .unwrap()
    }
    fn section(b: &mut p::WorkBudget) -> p::LayerSection {
        p::LayerSection {
            implementation: p::implementation_identity(),
            object: m::ManufacturingObject {
                id: "model".into(),
                instance_id: "instance".into(),
                role: m::ObjectRole::FinishedModel,
                geometry: m::Geometry {
                    artifact: evidence::Artifact {
                        path: "explicit-analytic-quality-fixture".into(),
                        sha256: evidence::digest_bytes(b"whole 8 by 4 mm analytic section"),
                    },
                    units: "mm".into(),
                    source_to_part: m::IDENTITY,
                    part_to_plate: m::IDENTITY,
                },
                material_id: "pla".into(),
                pin_contacts: vec![],
            },
            slab: p::LayerSlab {
                index: 3,
                bottom: 0,
                section: 10000,
                top: 20000,
                requested_bottom_mm: 0.,
                requested_top_mm: 0.2,
                final_sliver: false,
                source_top_mm: None,
                top_quantization_delta_mm: 0.,
            },
            polygons: rectangle(0., 0., 8., 4., b),
            segments: vec![],
            inherited_features: vec![],
            numerical_error_bound_mm: 1e-5,
            source_tessellation_error_mm: Some(0.),
            half_open_rule: "explicit analytic module test; not source-file or physical qualification",
        }
    }

    #[test]
    fn actual_solid_corner_residuals_pass_nominal_bounds_without_changing_products() {
        let mut b = budget();
        let bounds = QualityBounds::frozen(&mut b).unwrap();
        assert_eq!(bounds.corpus_sha256, CORPUS_SHA256);
        assert_eq!(bounds.json_pointer, "/native_quality_bounds");
        assert_eq!(
            (
                bounds.boundary_error_mm,
                bounds.coverage_deficit_fraction,
                bounds.coverage_excess_fraction
            ),
            (0.1, 0.02, 0.05)
        );
        let source = section(&mut b);
        let wall_policy = policy();
        let walls =
            walls::generate_layer_walls(&source, &d::FeatureSet::default(), &wall_policy, &mut b)
                .unwrap();
        let fill_policy = fill::FillPolicy {
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.07,
            phase_mm: 0.07,
            overlap_check_step_mm: 0.01,
            axis: fill::Axis::X,
            tool: 0,
            accuracy: wall_policy.accuracy.clone(),
        };
        let product = fill::fill_region(
            fill::LayerInput {
                section: &source,
                walls: &walls,
            },
            &walls.residual_interior,
            FillKind::InternalSolid,
            &d::FeatureSet::default(),
            &fill_policy,
            &mut b,
        )
        .unwrap();
        assert!(!product.complete_nominal_solid);
        assert!(!product.unfilled.regions.is_empty());
        let mut fills = vec![product];
        let before = m::canonical_hash(&(&source, &walls, &fills)).unwrap();
        let report =
            evaluate_layer(&source, &walls, &fills, 7, &wall_policy, &bounds, &mut b).unwrap();
        assert!(report.accepted, "{:?}", report.checks);
        assert!(report.checks.all());
        assert_eq!(report.source_sha256, source.object.geometry.artifact.sha256);
        assert_eq!(report.section_sha256, walls.section_sha256);
        assert_eq!(report.wall_sha256, fills[0].wall_input_sha256);
        assert_eq!(report.strict_fills[0].original_fill_index, 7);
        assert!(!report.strict_fills[0].complete_nominal_solid);
        assert!(report.strict_fills[0].unfilled_area_mm2 > 0.);
        assert!(report.strict_fills[0].nominal_residual_within_frozen_bounds);
        assert_eq!(report.strict_fills[0].issues_count, fills[0].issues.len());
        assert_eq!(
            report.strict_fills[0].fill_sha256,
            m::canonical_hash(&fills[0]).unwrap()
        );
        assert_eq!(
            before,
            m::canonical_hash(&(&source, &walls, &fills)).unwrap()
        );
        assert!(report.feature_requirements.starts_with("unevaluated:"));
        let wire = serde_json::to_vec(&report).unwrap();
        assert!(
            !String::from_utf8(wire)
                .unwrap()
                .contains("\"protected_features_lost\":")
        );

        let omitted =
            evaluate_layer(&source, &walls, &[], 7, &wall_policy, &bounds, &mut b).unwrap();
        assert!(!omitted.accepted);
        assert!(!omitted.checks.coverage_deficit_fraction);
        assert!(!omitted.checks.whole_missing_confined_to_source_boundary);
        assert!(omitted.strict_fills.is_empty());

        // Identical supplied hashes alone cannot substitute another layer.
        fills[0].slab.index += 1;
        assert_eq!(
            evaluate_layer(&source, &walls, &fills, 7, &wall_policy, &bounds, &mut b)
                .unwrap_err()
                .code,
            "quality_input_identity"
        );
        fills[0].slab.index -= 1;
        assert_eq!(
            evaluate_layer(
                &source,
                &walls,
                &fills,
                usize::MAX,
                &wall_policy,
                &bounds,
                &mut b
            )
            .unwrap_err()
            .code,
            "resource_budget"
        );
        b.cancel();
        assert_eq!(
            evaluate_layer(&source, &walls, &fills, 7, &wall_policy, &bounds, &mut b)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }

    #[test]
    fn tiny_interior_pinhole_fails_whole_missing_confinement_despite_small_area() {
        let mut b = budget();
        let a = policy().accuracy;
        let source = rectangle(0., 0., 10., 10., &mut b);
        let pinhole = rectangle(4.99, 4.99, 0.02, 0.02, &mut b);
        let covered = boolean(&source, &pinhole, p::BooleanOp::Difference, &a, &mut b).unwrap();
        let r = geometric(&source, &covered, &empty(&a), &source, &mut b);
        assert!(r.areas.missing_mm2 > 0.);
        assert!(r.areas.deficit_fraction.unwrap() < 0.02);
        assert!(r.checks.coverage_deficit_fraction);
        assert!(!r.checks.whole_missing_confined_to_source_boundary);
        assert!(r.confinement.cells > 0);
        assert!(r.confinement.maximum_observed_distance_mm > 4.9);
    }

    #[test]
    fn filled_source_hole_fails_even_with_small_whole_excess_fraction() {
        let mut b = budget();
        let a = policy().accuracy;
        let mut hole = ring(4.9, 4.9, 0.2, 0.2);
        hole.points.reverse();
        let source = polygons(vec![ring(0., 0., 10., 10.), hole], &mut b);
        let covered = rectangle(0., 0., 10., 10., &mut b);
        let r = geometric(&source, &covered, &empty(&a), &source, &mut b);
        assert!(r.checks.coverage_excess_fraction);
        assert!(!r.checks.all_source_holes_empty);
        assert_eq!(r.holes.len(), 1);
        assert_eq!(
            (r.holes[0].source_region_index, r.holes[0].source_hole_index),
            (0, 0)
        );
        assert!(r.holes[0].coverage_intersection_mm2 > 0.039);
    }

    #[test]
    fn sparse_exclusion_preserves_other_solid_disjoint_regions_and_holes() {
        let mut b = budget();
        let a = policy().accuracy;
        let source = polygons(vec![ring(0., 0., 4., 4.), ring(8., 0., 4., 4.)], &mut b);
        let sparse = rectangle(0., 0., 4., 4., &mut b);
        let solid = rectangle(8., 0., 4., 4., &mut b);
        let gap = rectangle(9.99, 1.99, 0.02, 0.02, &mut b);
        let covered = boolean(&solid, &gap, p::BooleanOp::Difference, &a, &mut b).unwrap();
        let r = geometric(&source, &covered, &sparse, &solid, &mut b);
        assert_eq!(r.areas.required_mm2, solid.area_mm2(&a).unwrap());
        assert!(r.checks.sparse_exclusion_preserves_solid_targets);
        assert!(r.checks.coverage_deficit_fraction);
        assert!(!r.checks.whole_missing_confined_to_source_boundary);
        assert!(r.areas.missing_mm2 > 0.);
        // A conflicting sparse declaration cannot make the same solid gap pass.
        let conflict = geometric(&source, &covered, &source, &solid, &mut b);
        assert!(!conflict.checks.sparse_exclusion_preserves_solid_targets);
        assert!(conflict.areas.sparse_solid_target_overlap_mm2 > 0.);
    }

    #[test]
    fn nested_source_islands_remain_required_while_the_actual_void_stays_empty() {
        let mut b = budget();
        let a = policy().accuracy;
        let mut hole = ring(2., 2., 6., 6.);
        hole.points.reverse();
        let source = polygons(
            vec![ring(0., 0., 10., 10.), hole, ring(4., 4., 2., 2.)],
            &mut b,
        );
        assert_eq!(source.regions.len(), 2);
        let complete = geometric(&source, &source, &empty(&a), &source, &mut b);
        assert!(complete.checks.all_source_holes_empty);
        assert!(complete.checks.whole_missing_confined_to_source_boundary);
        assert_eq!(complete.holes.len(), 1);
        assert!((complete.holes[0].area_mm2 - 32.).abs() < 1e-10);
        assert_eq!(complete.holes[0].coverage_intersection_mm2, 0.);

        // Keeping the outer shell does not excuse an omitted nested island.
        let island = rectangle(4., 4., 2., 2., &mut b);
        let omitted = boolean(&source, &island, p::BooleanOp::Difference, &a, &mut b).unwrap();
        let missing = geometric(&source, &omitted, &empty(&a), &source, &mut b);
        assert!(!missing.checks.coverage_deficit_fraction);
        assert!(!missing.checks.whole_missing_confined_to_source_boundary);
        assert!(missing.areas.missing_mm2 > 3.99);

        // A small plug in the void still fails independently of whole area.
        let plug = rectangle(2.99, 2.99, 0.02, 0.02, &mut b);
        let obstructed = boolean(&source, &plug, p::BooleanOp::Union, &a, &mut b).unwrap();
        let blocked = geometric(&source, &obstructed, &empty(&a), &source, &mut b);
        assert!(blocked.checks.coverage_excess_fraction);
        assert!(!blocked.checks.all_source_holes_empty);
        assert!(blocked.holes[0].coverage_intersection_mm2 > 0.);
    }

    #[test]
    fn whole_missing_confinement_uses_euclidean_distance_at_a_hole_corner() {
        let mut b = budget();
        let a = policy().accuracy;
        let mut hole = ring(4., 4., 2., 2.);
        hole.points.reverse();
        let source = polygons(vec![ring(0., 0., 10., 10.), hole], &mut b);
        // Both axis distances to the hole corner are below .1mm. The real
        // nearest boundary distance is over .11mm: miter erosion is no proof.
        let remote = rectangle(3.918, 3.918, 0.002, 0.002, &mut b);
        let covered = boolean(&source, &remote, p::BooleanOp::Difference, &a, &mut b).unwrap();
        let rejected = geometric(&source, &covered, &empty(&a), &source, &mut b);
        assert!(rejected.checks.coverage_deficit_fraction);
        assert!(rejected.checks.all_source_holes_empty);
        assert!(!rejected.checks.whole_missing_confined_to_source_boundary);
        assert!(rejected.confinement.maximum_observed_distance_mm > 0.11);
        assert!(rejected.confinement.cells > 0);

        let near = rectangle(3.95, 3.95, 0.002, 0.002, &mut b);
        let covered = boolean(&source, &near, p::BooleanOp::Difference, &a, &mut b).unwrap();
        let accepted = geometric(&source, &covered, &empty(&a), &source, &mut b);
        assert!(accepted.areas.missing_mm2 > 0.);
        assert!(accepted.checks.coverage_deficit_fraction);
        assert!(accepted.checks.whole_missing_confined_to_source_boundary);
        assert!(accepted.confinement.maximum_distance_upper_bound_mm <= 0.1);
        assert!(accepted.confinement.cells > 0);
    }

    #[test]
    fn tighter_caller_boundary_limit_also_rejects_a_complete_missing_band_region() {
        let mut b = budget();
        let mut policy = policy();
        let a = policy.accuracy.clone();
        let bounds = QualityBounds::frozen(&mut b).unwrap();
        let source = rectangle(0., 0., 10., 10., &mut b);
        // The complete deficit lies about .08mm from the actual source edge.
        // A .1mm confinement contract accepts it; a .05mm contract must not.
        let gap = rectangle(0.079, 4., 0.002, 0.002, &mut b);
        let coverage = boolean(&source, &gap, p::BooleanOp::Difference, &a, &mut b).unwrap();
        let loose = geometry_checks(
            &source,
            &coverage,
            &empty(&a),
            &source,
            source.boundary_error_bound_mm,
            &policy,
            &bounds,
            &mut b,
        )
        .unwrap();
        assert!(loose.checks.coverage_deficit_fraction);
        assert!(loose.checks.whole_missing_confined_to_source_boundary);
        assert!(loose.confinement.maximum_distance_upper_bound_mm <= 0.1);

        policy.max_boundary_deviation_mm = 0.05;
        let tight = geometry_checks(
            &source,
            &coverage,
            &empty(&a),
            &source,
            source.boundary_error_bound_mm,
            &policy,
            &bounds,
            &mut b,
        )
        .unwrap();
        assert!(tight.checks.coverage_deficit_fraction);
        assert!(!tight.checks.whole_missing_confined_to_source_boundary);
        assert!(tight.confinement.maximum_observed_distance_mm > 0.075);
        assert!(tight.confinement.cells > 0);
        assert_eq!(tight.areas.missing_mm2, loose.areas.missing_mm2);
        assert_eq!(bounds.boundary_error_mm, 0.1);
    }

    #[test]
    fn empty_required_domain_is_explicit_and_does_not_hide_excess_or_missing_source() {
        let mut b = budget();
        let a = policy().accuracy;
        let source = rectangle(0., 0., 4., 4., &mut b);
        let none = empty(&a);
        let no_solid = geometric(&source, &none, &source, &none, &mut b);
        assert!(no_solid.areas.empty_required_domain);
        assert!(no_solid.areas.deficit_fraction.is_none());
        assert!(no_solid.areas.excess_fraction.is_none());
        assert!(no_solid.checks.required_area_or_exact_empty_domain);
        // These geometry-only checks never mint the missing path boundary pass.
        assert!(!no_solid.checks.all());
        let excess = rectangle(5., 0., 1., 1., &mut b);
        let bad = geometric(&source, &excess, &source, &none, &mut b);
        assert!(!bad.checks.required_area_or_exact_empty_domain);
        assert!(!bad.checks.coverage_excess_fraction);
        let forgotten = geometric(&source, &none, &none, &none, &mut b);
        assert_eq!(forgotten.areas.deficit_fraction, Some(1.));
        assert!(!forgotten.checks.coverage_deficit_fraction);
        assert!(!forgotten.checks.whole_missing_confined_to_source_boundary);
    }

    fn path(points: &[[f64; 2]], width: f64) -> d::NativePath {
        d::NativePath {
            id: "boundary-test".into(),
            object_id: "model".into(),
            material_id: "pla".into(),
            tool: 0,
            role: d::ExtrusionRole::Model,
            stratum: d::Stratum {
                id: "s".into(),
                top_z_mm: 0.2,
                height_mm: 0.2,
            },
            points: points
                .iter()
                .map(|p| d::PointMm([p[0], p[1], 0.2]))
                .collect(),
            bead: d::DesiredBead {
                width_mm: width,
                height_mm: 0.2,
                cross_section: d::CrossSection::RoundedRectangle,
            },
            desired_volume_mm3: 1.,
            memberships: vec![],
        }
    }
    #[test]
    fn variable_width_union_uses_minimum_at_each_sample_not_cohort_maxima() {
        let mut b = budget();
        let source = rectangle(0., 0., 2., 2., &mut b);
        let paths = [
            path(&[[0., 0.], [2., 0.], [2., 2.]], 0.2),
            path(&[[2., 2.], [0., 2.], [0., 0.]], 0.4),
        ];
        let combined = variable_boundary(&source, paths.iter(), 0.01, 0.00004, &mut b).unwrap();
        assert_eq!(combined.maximum_observed_deficit_mm, 0.);
        assert!(combined.maximum_deficit_upper_bound_mm <= 0.006);
        for path in &paths {
            let cohort =
                variable_boundary(&source, std::iter::once(path), 0.01, 0.00004, &mut b).unwrap();
            assert!(cohort.maximum_deficit_upper_bound_mm > 1.7);
        }
        // Same radii, changed actual geometry: a missing complete edge fails.
        let incomplete = [
            path(&[[0., 0.], [2., 0.]], 0.2),
            path(&[[2., 2.], [0., 2.]], 0.4),
        ];
        let missing = variable_boundary(&source, incomplete.iter(), 0.01, 0.00004, &mut b).unwrap();
        assert!(missing.maximum_observed_deficit_mm > 0.8);
    }

    #[test]
    fn cancellation_refuses_quality_checks() {
        let mut build = budget();
        let a = policy().accuracy;
        let source = rectangle(0., 0., 10., 10., &mut build);
        let gap = rectangle(4., 4., 1., 1., &mut build);
        let covered = boolean(&source, &gap, p::BooleanOp::Difference, &a, &mut build).unwrap();
        let bounds = QualityBounds::frozen(&mut build).unwrap();
        build.cancel();
        assert_eq!(
            geometry_checks(
                &source,
                &covered,
                &empty(&a),
                &source,
                0.,
                &policy(),
                &bounds,
                &mut build
            )
            .err()
            .unwrap()
            .code,
            "cancelled"
        );
    }
}
