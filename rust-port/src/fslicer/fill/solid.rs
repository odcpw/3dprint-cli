//! Bounded solid constructions and a pinned classic-spacing overlap
//! reference. Nominal footprints and ownership cells are not deposited material.
use super::*;
#[path = "connected_end.rs"]
mod connected_end;
pub(super) use connected_end::{
    accept as accept_connected_ends, materialize as materialize_connected_ends,
    minimum_covering_subspan, plan as plan_connected_ends,
};

const REFERENCE_SETTINGS: &str = include_str!("../lowering/q2-effective-settings.json");
// QIDIStudio c58fdc56629005395a672cb4e8713018a087df1b,
// Fill/FillBase.cpp:164-184: adjustment never reduces spacing, and growth is
// capped at 20% before rounding to the donor coordinate grid. Our continuous
// ownership cells use the 1.2 bound directly; no donor-grid rounding surplus.
const MAX_SPACING_FACTOR: f64 = 1.2;
const SPACING_SOURCE_SHA256: &str =
    "3834a9184f5e7060366f2bf823421078db67d5b8012b58e8ec7ead78c011b3db";
const SPACING_SOURCE: &str = "https://github.com/QIDITECH/QIDIStudio/blob/c58fdc56629005395a672cb4e8713018a087df1b/src/libslic3r/Fill/FillBase.cpp#L164-L184";
const REFERENCE_SOURCE: &str = "9dba91e701cf819f0bf71db0786e28822d6a3d648316499f4d3565b0b7fd93cd";

#[derive(Debug, Clone, Serialize)]
pub struct OverlapLimit {
    /// Reference data only: this component does not bind a complete print profile.
    pub reference_settings_sha256: String,
    pub reference_source_sha256: &'static str,
    pub reference_commit: &'static str,
    pub reference_fraction: f64,
    pub wall_flow_spacing_mm: f64,
    pub solid_flow_spacing_mm: f64,
    pub source_fill_boundary_intrusion_mm: f64,
    /// Native maximum: boundary intrusion plus half the fill width/spacing
    /// difference. This is NOT claimed to reproduce donor pattern clipping.
    pub maximum_nominal_reach_mm: f64,
}

fn reference_fraction(text: &str, b: &mut WorkBudget) -> p::Result<f64> {
    #[derive(serde::Deserialize)]
    struct Values<'a> {
        #[serde(borrow)]
        infill_wall_overlap: &'a str,
        #[serde(borrow)]
        wall_generator: &'a str,
    }
    #[derive(serde::Deserialize)]
    struct Capture<'a> {
        #[serde(borrow)]
        values: Values<'a>,
    }
    // These two strings borrow the embedded capture; unknown settings are
    // scanned without constructing a Value tree or allocating their strings.
    b.charge(0, text.len() as u64)?;
    let capture: Capture<'_> =
        serde_json::from_str(text).map_err(|e| p::error("fill_overlap_source", e.to_string()))?;
    let fraction = capture
        .values
        .infill_wall_overlap
        .strip_suffix('%')
        .and_then(|n| n.parse::<f64>().ok())
        .map(|n| n / 100.);
    if capture.values.wall_generator != "classic" {
        return Err(p::error(
            "fill_overlap_source",
            "The retained overlap reference must use classic wall generation.",
        ));
    }
    match fraction {
        Some(f) if f.is_finite() && (0. ..=1.).contains(&f) => Ok(f),
        _ => Err(p::error(
            "fill_overlap_source",
            "The retained overlap reference needs a finite percentage.",
        )),
    }
}

pub(super) fn overlap_limit(
    input: LayerInput<'_>,
    h: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<OverlapLimit> {
    overlap_limit_with_junctions(input, h, policy, None, b)
}

pub(super) fn overlap_limit_with_junctions(
    input: LayerInput<'_>,
    h: f64,
    policy: &FillPolicy,
    backing: Option<&JunctionBacking<'_>>,
    b: &mut WorkBudget,
) -> p::Result<OverlapLimit> {
    let fraction = reference_fraction(REFERENCE_SETTINGS, b)?;
    let loss = h * (1. - std::f64::consts::PI / 4.);
    let solid_spacing = policy.width_mm - loss;
    let mut wall_spacing = f64::INFINITY;
    let mut maximum = f64::INFINITY;
    let mut intrusion = f64::INFINITY;
    for wall in input.walls.paths.values() {
        b.charge(0, 1)?;
        if wall.stratum.height_mm != h
            || wall.bead.height_mm != h
            || !wall.bead.width_mm.is_finite()
            || wall.bead.width_mm < h
            || wall.bead.cross_section != d::CrossSection::RoundedRectangle
        {
            return Err(p::error(
                "fill_overlap_source",
                "Overlap needs actual same-slab rounded wall beads.",
            ));
        }
        let spacing = wall.bead.width_mm - loss;
        // PerimeterGenerator.cpp at the pinned commit, archived text lines
        // 1388-1416: ov = fraction * (wall_spacing/2 + solid_spacing/2).
        // The native residual starts at wall_width/2 rather than spacing/2.
        // This transports that surface boundary into the residual frame. A
        // native spacing-centered bead adds fill_loss/2 to its maximum reach.
        // Actual donor FillRectilinear clipping is NOT inferred from this rule.
        let delta = loss / 2. + fraction * (spacing + solid_spacing) / 2.;
        wall_spacing = wall_spacing.min(spacing);
        intrusion = intrusion.min(delta);
        maximum = maximum.min(delta + loss / 2.);
    }
    if let Some(backing) = backing {
        let generation = backing.generation;
        if generation.junction_paths.is_empty()
            || generation.junction_paths.len() != generation.junction_certificates.len()
            || generation.object_id != input.section.object.id
            || generation.source_sha256 != input.section.object.geometry.artifact.sha256
            || generation.layer_index != input.section.slab.index
            || generation.policy.tool != policy.tool
            || generation.policy.accuracy != policy.accuracy
            || backing.coverage.regions.is_empty()
        {
            return Err(p::error(
                "fill_junction_backing",
                "Actual source-bound junction paths and certificates are required for backed fill overlap.",
            ));
        }
        let q = Quantizer::new(&policy.accuracy)?;
        for (path, certificate) in generation
            .junction_paths
            .iter()
            .zip(&generation.junction_certificates)
        {
            b.charge(0, 1)?;
            b.charge(path.stratum.id.len() as u64 + 32, 0)?;
            let diameter = path.bead.width_mm;
            let expected_area = std::f64::consts::PI * diameter * diameter / 4.;
            if path.id != certificate.path_id
                || path.object_id != input.section.object.id
                || path.material_id != input.section.object.material_id
                || path.tool != policy.tool
                || path.role != d::ExtrusionRole::Bridge
                || path.stratum.id != format!("layer:{}", input.section.slab.index)
                || path.stratum.height_mm != h
                || q.tick(path.stratum.top_z_mm)? != input.section.slab.top
                || !diameter.is_finite()
                || diameter <= 0.
                || generation.policy.diameter_mm != diameter
                || path.bead.height_mm != h
                || diameter != h
                || path.points.len() != 2
                || path.bead.cross_section
                    != (d::CrossSection::DeclaredArea { area_mm2: expected_area })
                || q.tick(certificate.previous_top_z_mm)? != input.section.slab.bottom
                || q.tick(certificate.bead_bottom_z_mm)? != input.section.slab.bottom
                || certificate.supporting_paths.is_empty()
            {
                return Err(p::error(
                    "fill_junction_backing",
                    "Junction overlap requires same-slab circular, fully supported source beads.",
                ));
            }
            let spacing = diameter - loss;
            let delta = loss / 2. + fraction * (spacing + solid_spacing) / 2.;
            intrusion = intrusion.min(delta);
            maximum = maximum.min(delta + loss / 2.);
        }
    }
    if input.walls.paths.is_empty() {
        wall_spacing = 0.;
    }
    if input.walls.paths.is_empty() && backing.is_none() {
        intrusion = 0.;
        maximum = 0.;
    }
    b.charge(64, 0)?;
    Ok(OverlapLimit {
        reference_settings_sha256: crate::evidence::digest_bytes(REFERENCE_SETTINGS.as_bytes()),
        reference_source_sha256: REFERENCE_SOURCE,
        reference_commit: "c58fdc56629005395a672cb4e8713018a087df1b",
        reference_fraction: fraction,
        wall_flow_spacing_mm: wall_spacing,
        solid_flow_spacing_mm: solid_spacing,
        source_fill_boundary_intrusion_mm: intrusion,
        maximum_nominal_reach_mm: maximum,
    })
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FillOrdering {
    MonotonicRows,
    /// Native ordering: the contour's seam and surface appearance have no
    /// verified donor equivalence or physical qualification.
    BoundaryContourThenMonotonicRows,
    /// Every outer/hole boundary precedes globally phased, independently clipped
    /// rows. Full path contributions are retained, including nominal overlap.
    BoundaryContoursThenClippedRows,
    /// Original contour prefix and rows remain ordered; independently funded
    /// short paths follow the rows by actual width and then source-pocket order.
    BoundaryContoursRowsAndConnectedEnds,
}
#[derive(Debug, Clone, Serialize)]
pub struct SolidCellAccounting {
    pub boundary_spacing_mm: f64,
    pub boundary_path_length_mm: f64,
    pub boundary_intended_volume_mm3: f64,
    pub row_pitch_mm: f64,
    pub spacing_adjustment_factor: f64,
    pub maximum_spacing_adjustment_factor: f64,
    pub spacing_adjustment_source: &'static str,
    pub spacing_adjustment_source_sha256: &'static str,
    pub row_width_mm: f64,
    pub row_count: usize,
    pub row_intended_volume_mm3: f64,
    /// Rectangular ownership cells, NOT nominal swept footprint/endcap area.
    pub ownership_cell_bounds_mm: [[f64; 2]; 2],
    pub ownership_cell_area_mm2: f64,
    pub ownership_cell_intended_volume_mm3: f64,
    /// Analytic ownership-cell volume outside the rectangular target. It is
    /// intended overlap allocation, separate from nominal footprint/end caps
    /// and from simulated or measured deposited material.
    pub ownership_outside_target_volume_mm3: f64,
    pub first_row_coordinate_mm: f64,
}

pub(super) enum RectangleAttempt {
    Other,
    WidthLimited { factor: f64, point_mm: [f64; 2] },
    Ready(RectangleLayout),
}

pub(super) struct RectangleLayout {
    pub boundary: [[f64; 2]; 5],
    pub row_start: f64,
    pub row_end: f64,
    pub accounting: SolidCellAccounting,
}

pub(super) fn rectangular_bounds(
    region: &PolygonSet,
    b: &mut WorkBudget,
) -> p::Result<Option<[[i64; 2]; 2]>> {
    if region.regions.len() != 1 || !region.regions[0].holes.is_empty() {
        return Ok(None);
    }
    let ring = &region.regions[0].outer;
    let (mut lo, mut hi) = ([i64::MAX; 2], [i64::MIN; 2]);
    for point in &ring.points {
        b.charge(0, 1)?;
        lo[0] = lo[0].min(point.x);
        lo[1] = lo[1].min(point.y);
        hi[0] = hi[0].max(point.x);
        hi[1] = hi[1].max(point.y);
    }
    if lo[0] >= hi[0] || lo[1] >= hi[1] {
        return Ok(None);
    }
    let mut twice_area = 0i128;
    for (a, z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
        b.charge(0, 1)?;
        if !((a.x == z.x && (a.x == lo[0] || a.x == hi[0]))
            || (a.y == z.y && (a.y == lo[1] || a.y == hi[1])))
        {
            return Ok(None);
        }
        twice_area += a.x as i128 * z.y as i128 - z.x as i128 * a.y as i128;
    }
    if twice_area != 2 * (hi[0] - lo[0]) as i128 * (hi[1] - lo[1]) as i128 {
        return Ok(None);
    }
    Ok(Some([lo, hi]))
}

pub(super) fn rectangle_layout(
    center: &PolygonSet,
    allowance: &PolygonSet,
    target: &PolygonSet,
    h: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<RectangleAttempt> {
    let Some([lo, hi]) = rectangular_bounds(center, b)? else {
        return Ok(RectangleAttempt::Other);
    };
    let Some([allowed_lo, allowed_hi]) = rectangular_bounds(allowance, b)? else {
        return Ok(RectangleAttempt::Other);
    };
    let Some([target_lo, target_hi]) = rectangular_bounds(target, b)? else {
        return Ok(RectangleAttempt::Other);
    };
    let q = Quantizer::new(&policy.accuracy)?;
    let lo = [q.mm(lo[0]), q.mm(lo[1])];
    let hi = [q.mm(hi[0]), q.mm(hi[1])];
    let loss = h * (1. - std::f64::consts::PI / 4.);
    let spacing = policy.width_mm - loss;
    // This rectangle partitions intended-volume ownership, not physical bead
    // shape. Its boundary band has area perimeter(center) * spacing; the
    // remaining inset rectangle is tiled by rows with area/height = pitch.
    // Both terms are funded by line length times rounded cross section.
    let cell_lo = [lo[0] - spacing / 2., lo[1] - spacing / 2.];
    let cell_hi = [hi[0] + spacing / 2., hi[1] + spacing / 2.];
    if (0..2).any(|k| cell_lo[k] < q.mm(allowed_lo[k]) || cell_hi[k] > q.mm(allowed_hi[k])) {
        return Err(p::error(
            "fill_volume_accounting",
            "Solid ownership cells exceed the source-clipped allowance.",
        ));
    }
    let core = [hi[0] - lo[0] - spacing, hi[1] - lo[1] - spacing];
    let (u, v) = match policy.axis {
        Axis::X => (0, 1),
        Axis::Y => (1, 0),
    };
    // One fixed-width boundary cell; the interior must admit at least one row
    // whose adjusted width is no smaller than the declared width/nozzle.
    if core[u] <= 0. || core[v] < spacing {
        return Ok(RectangleAttempt::Other);
    }
    let count = (core[v] / spacing).floor();
    if !count.is_finite() || count < 1. || count > usize::MAX as f64 {
        return Err(p::error(
            "resource_budget",
            "Solid rectangle row count exceeds its range.",
        ));
    }
    let count = count as usize;
    b.charge(0, count as u64)?;
    let pitch = core[v] / count as f64;
    let factor = pitch / spacing;
    if pitch > spacing * MAX_SPACING_FACTOR {
        // floor(core/spacing) is the largest count that never narrows a bead.
        // Fewer rows only widen it further, so this equal-cell construction
        // cannot fit the sourced range. Existing fixed-width clipped rows may
        // still cover useful material; their actual deficit remains visible.
        return Ok(RectangleAttempt::WidthLimited {
            factor,
            point_mm: [(lo[0] + hi[0]) / 2., (lo[1] + hi[1]) / 2.],
        });
    }
    // Algebraically pitch + loss, evaluated from the declared width so an
    // exactly unadjusted row does not fall one ULP below its declared minimum.
    let row_width = policy.width_mm + (pitch - spacing);
    if !row_width.is_finite()
        || pitch < spacing
        || row_width < policy.width_mm
        || factor > MAX_SPACING_FACTOR
    {
        return Err(p::error(
            "numeric_uncertainty",
            "Adjusted solid row width lost its cell bound.",
        ));
    }
    let length = 2. * (hi[0] - lo[0] + hi[1] - lo[1]);
    let boundary_volume = length * h * spacing;
    let row_volume = core[u] * core[v] * h;
    let cell_area = (hi[0] - lo[0] + spacing) * (hi[1] - lo[1] + spacing);
    let extent = [cell_hi[0] - cell_lo[0], cell_hi[1] - cell_lo[1]];
    let intersection = [0, 1].map(|k| {
        (cell_hi[k].min(q.mm(target_hi[k])) - cell_lo[k].max(q.mm(target_lo[k])))
            .max(0.)
            .min(extent[k])
    });
    // Disjoint strips of the cell rectangle outside its target intersection.
    // This avoids subtracting nearly equal areas or counting endcap footprint.
    let outside_area =
        (extent[0] - intersection[0]) * extent[1] + intersection[0] * (extent[1] - intersection[1]);
    Ok(RectangleAttempt::Ready(RectangleLayout {
        boundary: [lo, [hi[0], lo[1]], hi, [lo[0], hi[1]], lo],
        row_start: lo[u] + spacing / 2.,
        row_end: hi[u] - spacing / 2.,
        accounting: SolidCellAccounting {
            boundary_spacing_mm: spacing,
            boundary_path_length_mm: length,
            boundary_intended_volume_mm3: boundary_volume,
            row_pitch_mm: pitch,
            spacing_adjustment_factor: factor,
            maximum_spacing_adjustment_factor: MAX_SPACING_FACTOR,
            spacing_adjustment_source: SPACING_SOURCE,
            spacing_adjustment_source_sha256: SPACING_SOURCE_SHA256,
            row_width_mm: row_width,
            row_count: count,
            row_intended_volume_mm3: row_volume,
            ownership_cell_bounds_mm: [cell_lo, cell_hi],
            ownership_cell_area_mm2: cell_area,
            ownership_cell_intended_volume_mm3: cell_area * h,
            ownership_outside_target_volume_mm3: outside_area * h,
            first_row_coordinate_mm: lo[v] + spacing / 2. + pitch / 2.,
        },
    }))
}

/// A boundary/row path owns exactly one intended-volume contribution. This is
/// NOT a rectangular material cell: rounded footprint overlap never mints or
/// subtracts extrusion. Target-role ownership is the exact surface partition
/// checked before fill_region; no target component is removed by this layout.
#[derive(Debug, Clone, Serialize)]
pub struct GeneralPathAllocation {
    pub path_index: usize,
    pub path_sha256: String,
    pub intended_volume_mm3: f64,
    pub kind: GeneralPathKind,
    pub ownership: Option<GeneralRowOwnership>,
    pub nominal_footprint_area_mm2: Option<f64>,
    /// Exact source-cell transfers that fund a connected-end path. Empty for
    /// the original boundary and row construction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub funding: Vec<GeneralFunding>,
}
#[derive(Debug, Clone, Serialize)]
pub struct GeneralFunding {
    pub donor_path_index: usize,
    pub cell_sha256: String,
    pub area_mm2: f64,
}
fn connected_end_zero(value: &f64) -> bool { *value == 0. }
#[derive(Debug, Clone, Serialize)]
pub struct GeneralRowOwnership {
    pub cell_sha256: String,
    pub core_region_index: usize,
    pub bounds_ticks: [[i64; 2]; 2],
    pub band_bounds_ticks: [[i64; 2]; 2],
    pub area_mm2: f64,
    pub flow_spacing_mm: f64,
    /// Present only when the SAME funded segment was translated from its
    /// original core-clipped placement into the admitted contour band. Length,
    /// width, transverse row and cell funding are unchanged. Actual endpoints
    /// live in NativePath; this records their exact pre-translation origin.
    pub translated_from_span_ticks: Option<[[i64; 2]; 2]>,
    /// Original core chord contained by a longer admitted center row.
    /// The emitted path records the new length; this is not a translation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extended_core_span_ticks: Option<[[i64; 2]; 2]>,
}
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GeneralPathKind {
    Boundary {
        region: usize,
        hole: Option<usize>,
        vertex_count: usize,
    },
    ClippedRow {
        row_tick: i64,
    },
    ConnectedEnd {
        pocket_index: usize,
        outside_core: bool,
    },
}
#[derive(Debug, Clone, Serialize)]
pub struct GeneralSolidAccounting {
    pub center_domain_sha256: String,
    pub target_sha256: String,
    pub row_core_sha256: String,
    pub ownership_envelope_sha256: String,
    pub center_inset_mm: f64,
    pub center_rule: CenterRule,
    pub allowance_sha256: String,
    pub nominal_flow_spacing_mm: f64,
    pub actual_row_spacing_mm: f64,
    pub spacing_adjustment_factor: f64,
    pub maximum_spacing_adjustment_factor: f64,
    pub spacing_adjustment_source: &'static str,
    pub spacing_adjustment_source_sha256: &'static str,
    pub boundary_intended_volume_mm3: f64,
    pub row_intended_volume_mm3: f64,
    /// Commanded short-path volume transferred from existing clipped cells.
    #[serde(default, skip_serializing_if = "connected_end_zero")]
    pub connected_end_intended_volume_mm3: f64,
    pub intended_volume_mm3: f64,
    /// One and only one allocation per emitted NativePath, including every
    /// boundary segment. No free links, endcaps or omitted repeated extrusion.
    pub allocations: Vec<GeneralPathAllocation>,
    /// General boundaries/row ends can intentionally overlap nominally. No
    /// donor equivalence or equality with area(target)*height is asserted.
    /// The exact signed difference below exposes that independently of coverage.
    pub target_area_height_mm3: f64,
    pub intended_minus_target_area_height_mm3: f64,
    pub row_core_area_mm2: f64,
    pub ownership_envelope_area_mm2: f64,
    pub row_allocated_area_mm2: f64,
    /// Local clipping-rounding tube bound for the sum of the actual integer
    /// cell polygons versus the uncut core. No inherited source error is spent
    /// again, and no nominal deficit is removed using this area bound.
    pub row_partition_rounding_area_bound_mm2: f64,
    pub ownership_volume_difference_mm3: f64,
    pub ownership_numeric_volume_bound_mm3: f64,
    /// Only an explicit admitted corner construction has this signed term.
    /// Positive: ownership area not funded by contour/core deposition. Negative:
    /// actual contour material beyond that ownership area. Neither sign is
    /// coverage, excess, overlap or numerical-tolerance credit.
    pub corner_construction_area_mm2: f64,
    pub corner_construction_area_height_mm3: f64,
    /// Actual additional line-based material relative to the replayed base
    /// contour; already INCLUDED in boundary/total desired volume above.
    pub corner_additional_contour_volume_mm3: f64,
    /// On corner layers the expanded envelope cancels algebraically: this
    /// checks actual contour-length/core allocation consistency. Independent
    /// ownership evidence remains the separately replayed base balance below.
    pub ownership_after_construction_volume_difference_mm3: f64,
    /// Retain the original unmodified base construction's independent balance.
    /// A corner term cannot hide an invalid base core or row allocation.
    pub corner_base_ownership_volume_difference_mm3: Option<f64>,
    pub corner_base_ownership_numeric_volume_bound_mm3: Option<f64>,
    pub material_allocation_resolved: bool,
    /// Nominal XY footprints, independent of line-based intended extrusion.
    pub nominal_path_footprint_area_sum_mm2: f64,
    pub nominal_union_area_mm2: f64,
    /// Signed sum(path footprint areas) minus area(union); numerical sweep
    /// differences are retained, never silently converted into commanded mass.
    pub nominal_multiplicity_area_mm2: f64,
    pub nominal_multiplicity_area_height_proxy_mm3: f64,
}
impl GeneralSolidAccounting {
    pub(super) fn retained_bytes(&self) -> p::Result<u64> {
        let mut bytes = (self.center_domain_sha256.capacity()
            + self.target_sha256.capacity()
            + self.row_core_sha256.capacity()
            + self.ownership_envelope_sha256.capacity()
            + self.allowance_sha256.capacity()
            + self.allocations.capacity() * std::mem::size_of::<GeneralPathAllocation>())
            as u64;
        bytes = bytes
            .checked_add(self.center_rule.retained_bytes()?)
            .ok_or_else(|| p::error("resource_budget", "General center metadata overflow"))?;
        for path in &self.allocations {
            if let Some(ownership) = &path.ownership {
                bytes = bytes
                    .checked_add(ownership.cell_sha256.capacity() as u64)
                    .ok_or_else(|| p::error("resource_budget", "General row ownership overflow"))?;
            }
            bytes = bytes
                .checked_add(path.path_sha256.capacity() as u64)
                .ok_or_else(|| p::error("resource_budget", "General fill allocation overflow"))?;
            bytes = bytes.checked_add((path.funding.capacity() * std::mem::size_of::<GeneralFunding>()) as u64)
                .ok_or_else(|| p::error("resource_budget", "Connected-end funding overflow"))?;
            for debit in &path.funding {
                bytes = bytes.checked_add(debit.cell_sha256.capacity() as u64)
                    .ok_or_else(|| p::error("resource_budget", "Connected-end source hash overflow"))?;
            }
        }
        Ok(bytes)
    }
}

/// Intended-volume ownership is distinct from round footprint multiplicity.
/// A contour funds its spacing-wide band; rows fund disjoint clipped cells in
/// the remaining core. The independent sweep still decides actual coverage.
pub(super) fn general_fill(
    result: &mut FillResult,
    center: &PolygonSet,
    center_inset_mm: f64,
    center_rule: &CenterRule,
    allowance: &PolygonSet,
    input: LayerInput<'_>,
    features: &d::FeatureSet,
    height: f64,
    b: &mut WorkBudget,
) -> p::Result<()> {
    if center.regions.is_empty() {
        return Ok(());
    }
    let policy = result.policy.clone();
    let q = Quantizer::new(&policy.accuracy)?;
    let loss = height * (1. - std::f64::consts::PI / 4.);
    let spacing = policy.width_mm - loss;
    if !result.paths.is_empty() {
        return Err(p::error(
            "fill_geometry",
            "General construction requires an unpopulated target",
        ));
    }
    // The same admitted construction binds center, core and envelope. A
    // clipped role boundary cannot retain an unconstrained ownership cell.
    let core = domain::domain(
        &result.target,
        allowance,
        center_inset_mm,
        center_rule,
        spacing / 2.,
        &policy.accuracy,
        &mut result.topology,
        b,
    ).map_err(|mut e| {
        e.message = format!("general_fill row_core (target_bound {}, allowance_bound {}, center_bound {}): {}",
            result.target.boundary_error_bound_mm, allowance.boundary_error_bound_mm,
            center.boundary_error_bound_mm, e.message);
        e
    })?;
    // Expand actual retained contours. Expanding the original target here
    // would resurrect components erased by the center inset and assign them
    // an unfunded envelope. This affects ownership only: target/unfilled keep
    // ALL original material, including components with no generated contour.
    let envelope = ownership_envelope(center, spacing, &policy, &mut result.topology, b)
        .map_err(|mut e| {
            e.message = format!("general_fill ownership_envelope (center_bound {}, core_bound {}): {}",
                center.boundary_error_bound_mm, core.boundary_error_bound_mm, e.message);
            e
        })?;
    let core_area = charged_area(&core, &policy.accuracy, b)?;
    let envelope_area = charged_area(&envelope, &policy.accuracy, b)?;
    b.charge(center_rule.retained_bytes()?, 0)?;
    let mut accounting = GeneralSolidAccounting {
        center_domain_sha256: hash(center, b)?,
        target_sha256: hash(&result.target, b)?,
        row_core_sha256: hash(&core, b)?,
        ownership_envelope_sha256: hash(&envelope, b)?,
        center_inset_mm,
        center_rule: center_rule.clone(),
        allowance_sha256: hash(allowance, b)?,
        nominal_flow_spacing_mm: spacing,
        actual_row_spacing_mm: spacing,
        spacing_adjustment_factor: 1.,
        maximum_spacing_adjustment_factor: MAX_SPACING_FACTOR,
        spacing_adjustment_source: SPACING_SOURCE,
        spacing_adjustment_source_sha256: SPACING_SOURCE_SHA256,
        boundary_intended_volume_mm3: 0.,
        row_intended_volume_mm3: 0.,
        connected_end_intended_volume_mm3: 0.,
        intended_volume_mm3: 0.,
        allocations: vec![],
        target_area_height_mm3: charged_area(&result.target, &policy.accuracy, b)? * height,
        intended_minus_target_area_height_mm3: 0.,
        row_core_area_mm2: core_area,
        ownership_envelope_area_mm2: envelope_area,
        row_allocated_area_mm2: 0.,
        row_partition_rounding_area_bound_mm2: 0.,
        ownership_volume_difference_mm3: 0.,
        ownership_numeric_volume_bound_mm3: 0.,
        corner_construction_area_mm2: 0.,
        corner_construction_area_height_mm3: 0.,
        corner_additional_contour_volume_mm3: 0.,
        ownership_after_construction_volume_difference_mm3: 0.,
        corner_base_ownership_volume_difference_mm3: None,
        corner_base_ownership_numeric_volume_bound_mm3: None,
        material_allocation_resolved: true,
        nominal_path_footprint_area_sum_mm2: 0.,
        nominal_union_area_mm2: 0.,
        nominal_multiplicity_area_mm2: 0.,
        nominal_multiplicity_area_height_proxy_mm3: 0.,
    };
    let (mut boundary_compensation, mut row_compensation) = (0., 0.);
    for (region, shape) in center.regions.iter().enumerate() {
        for (index, ring) in std::iter::once(&shape.outer)
            .chain(&shape.holes)
            .enumerate()
        {
            reserve::<[f64; 2]>(ring.points.len() + 1, b)?;
            let mut xy = Vec::with_capacity(ring.points.len() + 1);
            xy.extend(ring.points.iter().map(|v| [q.mm(v.x), q.mm(v.y)]));
            xy.push(xy[0]);
            append_path(result, &xy, policy.width_mm, height, input, features, b)?;
            let path = result.paths.last().unwrap();
            compensated_add(
                &mut accounting.boundary_intended_volume_mm3,
                &mut boundary_compensation,
                path.desired_volume_mm3,
            );
            grow(&mut accounting.allocations, b)?;
            accounting.allocations.push(GeneralPathAllocation {
                path_index: result.paths.len() - 1,
                path_sha256: hash(path, b)?,
                intended_volume_mm3: path.desired_volume_mm3,
                ownership: None,
                nominal_footprint_area_mm2: None,
                funding: vec![],
                kind: GeneralPathKind::Boundary {
                    region,
                    hole: index.checked_sub(1),
                    vertex_count: ring.points.len(),
                },
            });
        }
    }
    result.boundary_path_count = result.paths.len();
    // Build the actual nominal contour footprint once. Merely checking cell
    // edges or sampled rays can miss a small internal hole between a contour
    // and a row endcap. Ownership/volume still use the ORIGINAL core cells;
    // this separate remainder supplies the material a row must actually cover.
    let contour_coverage =
        boundary_coverage_for_rows(&result.paths, result.centerline_error_bound_mm, &policy, b)
            .map_err(|mut e| {
                e.message = format!("general_fill contour_coverage (centerline_bound {}): {}",
                    result.centerline_error_bound_mm, e.message);
                e
            })?;
    // Separate deposited islands have independent end bands. A distant
    // shorter component must not insert a near-zero row band into its peer.
    for core_index in 0..core.regions.len() {
        let core_part = core.select_region(core_index, &policy.accuracy, b)?;
        let row_required = core_part
            .boolean(
                &contour_coverage,
                BooleanOp::Difference,
                &policy.accuracy,
                b,
            ).map_err(|mut e| {
                e.message = format!("general_fill row_required core_component {core_index} (core_bound {}, contour_bound {}): {}",
                    core_part.boundary_error_bound_mm, contour_coverage.boundary_error_bound_mm, e.message);
                e
            })?
            .polygons;
        let (u, v) = match policy.axis {
            Axis::X => (0, 1),
            Axis::Y => (1, 0),
        };
        let (mut lo, mut hi) = ([i64::MAX; 2], [i64::MIN; 2]);
        for ring in core_part.rings() {
            for p in &ring.points {
                b.charge(0, 1)?;
                let xy = [p.x, p.y];
                for k in 0..2 {
                    lo[k] = lo[k].min(xy[k]);
                    hi[k] = hi[k].max(xy[k]);
                }
            }
        }
        // Long edges parallel to the rows are actual topology/width jumps.
        // Put an ownership-band boundary there instead of forcing one row to
        // fund incompatible widths on its two sides. Short steps may remain
        // inside a band only if its exact allocation and coverage checks pass.
        let coordinate = |p: p::Point| match policy.axis {
            Axis::X => (p.x, p.y),
            Axis::Y => (p.y, p.x),
        };
        let mut critical = Vec::new();
        for ring in core_part.rings() {
            for (a, z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
                b.charge(0, 1)?;
                let (a_u, a_v) = coordinate(*a);
                let (z_u, z_v) = coordinate(*z);
                if a_v == z_v && q.mm((z_u - a_u).abs()) >= spacing && a_v > lo[v] && a_v < hi[v] {
                    grow(&mut critical, b)?;
                    critical.push(a_v);
                }
            }
        }
        b.charge(
            0,
            (critical.len() as u64)
                .checked_mul(critical.len().max(1).ilog2() as u64 + 1)
                .ok_or_else(|| p::error("resource_budget", "Solid band sort overflow"))?,
        )?;
        critical.sort_unstable();
        critical.dedup();
        let mut knots = Vec::new();
        grow(&mut knots, b)?;
        knots.push(lo[v]);
        for at in critical {
            if q.mm(at - *knots.last().unwrap()) >= spacing && q.mm(hi[v] - at) >= spacing {
                grow(&mut knots, b)?;
                knots.push(at);
            }
        }
        grow(&mut knots, b)?;
        knots.push(hi[v]);
        // Row beads are explicitly widened from their funded cell spacing.
        // Capping pitch at the UNADJUSTED width can force an extra sub-spacing
        // band and then shorten both rows to fund it, creating a real hole at
        // their ends. The bound is the SAME sourced flow-spacing adjustment
        // used by rectangle_layout; actual width/band reach is checked below.
        let max_pitch = spacing * MAX_SPACING_FACTOR;
        // Adjust ownership cuts, never accepted source vertices. An interval
        // just below N nominal spacings cannot be funded by N thinner beads.
        // Move only its internal cut to N spacings when the adjacent interval
        // has room; exact clipped cell areas and all original geometry gates
        // still decide whether the resulting representative rows are valid.
        for j in 1..knots.len() - 1 {
            b.charge(0, 1)?;
            let extent = q.mm(knots[j] - knots[j - 1]);
            let n = (extent / max_pitch).ceil().max(1.);
            if extent < n * spacing {
                let at = knots[j - 1] + (n * spacing / policy.accuracy.quantum_mm).ceil() as i64;
                if at < knots[j + 1] && q.mm(knots[j + 1] - at) >= spacing {
                    knots[j] = at;
                }
            }
        }
        if knots.len() > 2 {
            let last = knots.len() - 1;
            let extent = q.mm(knots[last] - knots[last - 1]);
            let n = (extent / max_pitch).ceil().max(1.);
            if extent < n * spacing {
                let at = knots[last] - (n * spacing / policy.accuracy.quantum_mm).ceil() as i64;
                if at > knots[last - 2] && q.mm(at - knots[last - 2]) >= spacing {
                    knots[last - 1] = at;
                }
            }
        }
        let mut bands = Vec::new();
        for bounds in knots.windows(2) {
            let count_f = general_band_count(q.mm(bounds[1] - bounds[0]), spacing, max_pitch);
            if !count_f.is_finite() || count_f > policy.accuracy.max_coordinate_ticks as f64 {
                return Err(p::error(
                    "resource_budget",
                    "General ownership band count exceeds bounded grid",
                ));
            }
            let count = count_f as i64;
            b.charge(0, count as u64)?;
            for band in 0..count {
                let bottom = bounds[0]
                    + ((bounds[1] - bounds[0]) as i128 * band as i128 / count as i128) as i64;
                let top = bounds[0]
                    + ((bounds[1] - bounds[0]) as i128 * (band + 1) as i128 / count as i128) as i64;
                grow(&mut bands, b)?;
                bands.push((bottom, top));
            }
        }
        let mut first_row = None;
        let first_core_row_path = result.paths.len();
        let mut allocated = 0.;
        let mut area_compensation = 0.;
        for (bottom, top) in bands {
            if top <= bottom {
                return Err(p::error(
                    "solid_material_allocation",
                    "Sub-tick solid ownership band",
                ));
            }
            let mut band_lo = lo;
            let mut band_hi = hi;
            band_lo[v] = bottom;
            band_hi[v] = top;
            let band_domain = box_intersection(&core_part, band_lo, band_hi, &policy.accuracy, b)?;
            if band_domain.regions.is_empty() {
                continue;
            }
            let band_area = charged_area(&band_domain, &policy.accuracy, b)?;
            // Preserve the original candidate phase limits and exact funding
            // cells. Only the construction objective may include a reachable
            // gap in the preceding band, whose generated rows are now known.
            let max_radius_mm = (spacing * MAX_SPACING_FACTOR + loss) / 2.;
            let widest_radius = q.tick(max_radius_mm)?;
            let lowest = (top - widest_radius).max(bottom + 1);
            let highest = (bottom + widest_radius).min(top - 1);
            let mut required_lo = band_lo;
            let outward_radius = (max_radius_mm / policy.accuracy.quantum_mm).ceil() as i64;
            required_lo[v] = lo[v].max(required_lo[v].min(lowest - outward_radius));
            let band_required = band_uncovered_by_generated_rows(
                &row_required,
                required_lo,
                band_hi,
                &result.paths[first_core_row_path..],
                result.centerline_error_bound_mm,
                height,
                &policy,
                b,
            )?;
            result.clipping_error_bound_mm = result
                .clipping_error_bound_mm
                .max(band_domain.boundary_error_bound_mm + policy.accuracy.quantum_mm);
            result.centerline_error_bound_mm = result
                .centerline_error_bound_mm
                .max(result.clipping_error_bound_mm);
            // Keep the actual row inside the band that its bead can cover.
            // An endpoint-near row in a full-height band creates a genuine
            // interior hole even if its total line volume is conserved.
            let mid = bottom + (top - bottom) / 2;
            // A row's actual funded width may be much smaller than the
            // widest admissible bead. Sampling only the extreme/halfway
            // positions can leave midpoint as the sole valid candidate even
            // when a small shift would close a curved-end gap. Visit bounded
            // eighth steps from the midpoint; exact actual-width checks below
            // still reject positions whose bead cannot cover its whole band.
            let mut candidates = [mid; 17];
            for step in 1..=8 {
                candidates[2 * step - 1] = mid - (mid - lowest) * step as i64 / 8;
                candidates[2 * step] = mid + (highest - mid) * step as i64 / 8;
            }
            let mut selected: Option<Vec<OwnedRow>> = None;
            let mut best_score = (f64::INFINITY, f64::INFINITY);
            // Keep every original core-funded candidate eligible first. A
            // center-funded extension is a fallback for an otherwise
            // unresolved whole band, not a competitor in the score search.
            for extended_pass in [false, true] {
            for (candidate_index, row) in candidates.into_iter().enumerate() {
                if row <= bottom || row >= top || candidates[..candidate_index].contains(&row) {
                    continue;
                }
                let candidate = b.temporary(|b| {
                    let spans = clip::rows(&band_domain, policy.axis, top - bottom + 1, row, b)?;
                    let mut rows = Vec::new();
                    let mut valid = spans.collapsed.is_empty() && !spans.spans.is_empty();
                    let mut area_sum = 0.;
                    for (i, span) in spans.spans.iter().enumerate() {
                        let mut cell_lo = band_lo;
                        let mut cell_hi = band_hi;
                        let uv = |p: p::Point| match policy.axis {
                            Axis::X => p.x,
                            Axis::Y => p.y,
                        };
                        if i > 0 {
                            cell_lo[u] = uv(spans.spans[i - 1][1])
                                + (uv(span[0]) - uv(spans.spans[i - 1][1])) / 2;
                        }
                        if i + 1 < spans.spans.len() {
                            cell_hi[u] =
                                uv(span[1]) + (uv(spans.spans[i + 1][0]) - uv(span[1])) / 2;
                        }
                        let cell =
                            box_intersection(&band_domain, cell_lo, cell_hi, &policy.accuracy, b)?;
                        let cell_area = charged_area(&cell, &policy.accuracy, b)?;
                        let available = uv(span[1]) - uv(span[0]);
                        // A row may use an additional end setback to fund its
                        // own clipped cell without a sub-nozzle bead or free
                        // endcap material. The common actual sweep must still
                        // cover that cell/target; no area is deleted here.
                        let funded_ticks =
                            (cell_area / spacing / policy.accuracy.quantum_mm).floor();
                        if !funded_ticks.is_finite() || funded_ticks < 1. || available < 1 {
                            return Ok(((Vec::new(), false), 0));
                        }
                        let core_funded = funded_ticks.min(available as f64) as i64;
                        let core_flow = exact_flow_spacing(
                            &cell,
                            core_funded,
                            policy.accuracy.quantum_mm,
                            b,
                        )?;
                        let core_epsilon =
                            64. * f64::EPSILON * spacing.max(core_flow.abs()).max(1.);
                        // A curved ownership cell can be longer along the
                        // admitted center interval than its core cross-section.
                        // Try that actual interval only when the core chord
                        // would exceed the unchanged source spacing cap.
                        let needs_extension =
                            core_flow > MAX_SPACING_FACTOR * spacing + core_epsilon;
                        if needs_extension && !extended_pass {
                            return Ok(((Vec::new(), false), 0));
                        }
                        let extend_from_center = needs_extension && extended_pass;
                        let funded = if extend_from_center {
                            let reach = q.mm(row - bottom).max(q.mm(top - row));
                            let minimum_flow = spacing.max(2. * reach - loss);
                            if minimum_flow > MAX_SPACING_FACTOR * spacing + core_epsilon {
                                return Ok(((Vec::new(), false), 0));
                            }
                            let ticks =
                                (cell_area / minimum_flow / policy.accuracy.quantum_mm).floor();
                            if !ticks.is_finite()
                                || ticks < 1.
                                || ticks > (2 * policy.accuracy.max_coordinate_ticks) as f64
                                || ticks <= available as f64
                            {
                                return Ok(((Vec::new(), false), 0));
                            }
                            ticks as i64
                        } else {
                            core_funded
                        };
                        let flow_spacing =
                            exact_flow_spacing(&cell, funded, policy.accuracy.quantum_mm, b)?;
                        // The sole allowance here is floating representation;
                        // manufacturing spacing bounds are never widened.
                        let epsilon = 64. * f64::EPSILON * spacing.max(flow_spacing.abs()).max(1.);
                        if !flow_spacing.is_finite()
                            || flow_spacing + epsilon < spacing
                            || flow_spacing > MAX_SPACING_FACTOR * spacing + epsilon
                        {
                            valid = false;
                        }
                        let mut width =
                            flow_spacing.max(spacing).min(MAX_SPACING_FACTOR * spacing) + loss;
                        // Choose the neighbouring f64 representation INSIDE
                        // the original bounds; never enlarge those bounds.
                        for _ in 0..4 {
                            let factor = (width - loss) / spacing;
                            if factor > MAX_SPACING_FACTOR {
                                width = width.next_down();
                            } else if factor < 1. {
                                width = width.next_up();
                            } else {
                                break;
                            }
                        }
                        valid &= (1. ..=MAX_SPACING_FACTOR).contains(&((width - loss) / spacing));
                        valid &= q.mm(row - bottom).max(q.mm(top - row)) <= width / 2.;
                        if !valid {
                            // An invalid funded width/phase cannot become this
                            // band's representative. Avoid scoring more cells
                            // for a candidate that will necessarily be rejected.
                            return Ok(((Vec::new(), false), 0));
                        }
                        let placement_span = if extend_from_center {
                            let Some(containing) = containing_center_cell_span(
                                center,
                                *span,
                                [cell_lo, cell_hi],
                                funded,
                                &policy,
                                b,
                            )? else {
                                return Ok(((Vec::new(), false), 0));
                            };
                            containing
                        } else {
                            *span
                        };
                        // Cell area fixes line length and width, not which
                        // end pays the setback. Curved and straight ends can
                        // have different coverage obligations; retain material
                        // exactly while choosing the actual endpoint placement.
                        let Some((actual_span, coverage_score, translated_from)) = b.temporary(|b| {
                            let mut cell_required_lo = cell_lo;
                            cell_required_lo[v] = required_lo[v];
                            let required = box_intersection(
                                &band_required,
                                cell_required_lo,
                                cell_hi,
                                &policy.accuracy,
                                b,
                            )?;
                            let choice = if extend_from_center {
                                let Some(choice) = funded_extended_band_placement(
                                    &required,
                                    *span,
                                    placement_span,
                                    [cell_lo, cell_hi],
                                    center,
                                    allowance,
                                    funded,
                                    width,
                                    height,
                                    &policy,
                                    b,
                                )? else {
                                    return Ok((None, 0));
                                };
                                choice
                            } else {
                                funded_swept_band_placement(
                                    &required,
                                    *span,
                                    [cell_lo, cell_hi],
                                    center,
                                    allowance,
                                    funded,
                                    width,
                                    height,
                                    result.centerline_error_bound_mm.max(
                                        cell.boundary_error_bound_mm
                                            .max(center.boundary_error_bound_mm)
                                            + policy.accuracy.quantum_mm,
                                    ),
                                    &policy,
                                    b,
                                )?
                            };
                            Ok((Some(choice), 0))
                        })? else {
                            return Ok(((Vec::new(), false), 0));
                        };
                        grow(&mut rows, b)?;
                        rows.push(OwnedRow {
                            span: actual_span,
                            width,
                            area: cell_area,
                            cell_sha256: hash(&cell, b)?,
                            bounds: [cell_lo, cell_hi],
                            error: if extend_from_center || translated_from.is_some() {
                                cell.boundary_error_bound_mm
                                    .max(center.boundary_error_bound_mm)
                            } else {
                                cell.boundary_error_bound_mm
                            },
                            coverage_score,
                            translated_from: if extend_from_center {
                                None
                            } else {
                                translated_from
                            },
                            extended_core_span: extend_from_center.then_some(*span),
                            rounding_area_bound: partition_rounding_bound(
                                &cell,
                                core.boundary_error_bound_mm,
                                b,
                            )?,
                        });
                        area_sum += cell_area;
                    }
                    let area_rounding =
                        (band_area.abs() + area_sum.abs()).max(1.) * 256. * f64::EPSILON;
                    valid &= (area_sum - band_area).abs() <= area_rounding;
                    let bytes = rows.iter().try_fold(
                        (rows.capacity() * std::mem::size_of::<OwnedRow>()) as u64,
                        |n, r| {
                            n.checked_add(r.cell_sha256.capacity() as u64)
                                .ok_or_else(|| {
                                    p::error("resource_budget", "Row ownership size overflow")
                                })
                        },
                    )?;
                    Ok(((rows, valid), bytes))
                })?;
                if candidate.1 {
                    // Own-band loss is primary. A reachable earlier gap may
                    // break a tie, never buy a new hole in the current band.
                    // Sum disjoint cell areas so candidate span counts do not
                    // change the comparison. Both scores use the inward
                    // construction differences, including the SAME preceding
                    // domain for every phase/width (not the clipped objective).
                    let score = candidate.0.iter().fold((0., 0.), |sum, row| {
                        (sum.0 + row.coverage_score.0, sum.1 + row.coverage_score.1)
                    });
                    if score < best_score {
                        best_score = score;
                        selected = Some(candidate.0);
                    }
                    // Zero is the minimum of this nonnegative heuristic;
                    // later tied candidates cannot improve its deterministic
                    // choice. Final coverage is still checked independently.
                    if score == (0., 0.) {
                        break;
                    }
                }
            }
            if selected.is_some() {
                break;
            }
            }
            if let Some(rows) = selected {
                for row in rows {
                    let row_tick = match policy.axis {
                        Axis::X => row.span[0].y,
                        Axis::Y => row.span[0].x,
                    };
                    first_row.get_or_insert(row_tick);
                    result.clipping_error_bound_mm = result
                        .clipping_error_bound_mm
                        .max(row.error + policy.accuracy.quantum_mm);
                    result.centerline_error_bound_mm = result
                        .centerline_error_bound_mm
                        .max(result.clipping_error_bound_mm);
                    append_path(
                        result,
                        &[
                            [q.mm(row.span[0].x), q.mm(row.span[0].y)],
                            [q.mm(row.span[1].x), q.mm(row.span[1].y)],
                        ],
                        row.width,
                        height,
                        input,
                        features,
                        b,
                    )?;
                    let path = result.paths.last().unwrap();
                    compensated_add(
                        &mut accounting.row_intended_volume_mm3,
                        &mut row_compensation,
                        path.desired_volume_mm3,
                    );
                    compensated_add(&mut allocated, &mut area_compensation, row.area);
                    accounting.row_partition_rounding_area_bound_mm2 += row.rounding_area_bound;
                    accounting.spacing_adjustment_factor = accounting
                        .spacing_adjustment_factor
                        .max((row.width - loss) / spacing);
                    grow(&mut accounting.allocations, b)?;
                    accounting.allocations.push(GeneralPathAllocation {
                        path_index: result.paths.len() - 1,
                        path_sha256: hash(path, b)?,
                        intended_volume_mm3: path.desired_volume_mm3,
                        kind: GeneralPathKind::ClippedRow { row_tick },
                        nominal_footprint_area_mm2: None,
                        funding: vec![],
                        ownership: Some(GeneralRowOwnership {
                            cell_sha256: row.cell_sha256,
                            core_region_index: core_index,
                            bounds_ticks: row.bounds,
                            band_bounds_ticks: [band_lo, band_hi],
                            area_mm2: row.area,
                            flow_spacing_mm: row.width - loss,
                            translated_from_span_ticks: row
                                .translated_from
                                .map(|span| span.map(|p| [p.x, p.y])),
                            extended_core_span_ticks: row
                                .extended_core_span
                                .map(|span| span.map(|p| [p.x, p.y])),
                        }),
                    });
                }
            } else {
                accounting.material_allocation_resolved = false;
                // Real fallback paths remain useful, but no volume/coverage
                // success is invented for an unresolved core cell.
                let row = bottom + (top - bottom) / 2;
                let clipped = clip::rows(&band_domain, policy.axis, top - bottom + 1, row, b)?;
                for span in clipped.spans {
                    append_path(
                        result,
                        &[
                            [q.mm(span[0].x), q.mm(span[0].y)],
                            [q.mm(span[1].x), q.mm(span[1].y)],
                        ],
                        policy.width_mm,
                        height,
                        input,
                        features,
                        b,
                    )?;
                    let path = result.paths.last().unwrap();
                    compensated_add(
                        &mut accounting.row_intended_volume_mm3,
                        &mut row_compensation,
                        path.desired_volume_mm3,
                    );
                    grow(&mut accounting.allocations, b)?;
                    accounting.allocations.push(GeneralPathAllocation {
                        path_index: result.paths.len() - 1,
                        path_sha256: hash(path, b)?,
                        intended_volume_mm3: path.desired_volume_mm3,
                        kind: GeneralPathKind::ClippedRow { row_tick: row },
                        ownership: None,
                        nominal_footprint_area_mm2: None,
                        funding: vec![],
                    });
                }
                let mut point = [q.mm(lo[0]), q.mm(lo[1])];
                point[v] = q.mm(row);
                issue(
                    result,
                    "solid_material_allocation",
                    "No representative row funds this exact clipped core band within the bound source spacing range.",
                    Some(point),
                    b,
                )?;
            }
            accounting.actual_row_spacing_mm =
                accounting.actual_row_spacing_mm.max(q.mm(top - bottom));
        }
        accounting.row_allocated_area_mm2 += allocated;
        if let Some(row) = first_row {
            result.actual_phase_mm = if core_index == 0 {
                q.mm(row)
            } else {
                result.actual_phase_mm.min(q.mm(row))
            };
        }
    }
    if result.paths.len() > result.boundary_path_count {
        let n = result.paths.len() - result.boundary_path_count;
        reserve::<(d::NativePath, GeneralPathAllocation)>(n, b)?;
        let mut rows: Vec<_> = result
            .paths
            .drain(result.boundary_path_count..)
            .zip(accounting.allocations.drain(result.boundary_path_count..))
            .collect();
        b.charge(0, (n as u64).saturating_mul(n.max(1).ilog2() as u64 + 1))?;
        rows.sort_by(|(a, _), (z, _)| {
            let axis = if policy.axis == Axis::X { 1 } else { 0 };
            a.points[0].0[axis]
                .total_cmp(&z.points[0].0[axis])
                .then_with(|| a.points[0].0[1 - axis].total_cmp(&z.points[0].0[1 - axis]))
                .then_with(|| a.id.cmp(&z.id))
        });
        for (path, mut allocation) in rows {
            allocation.path_index = result.paths.len();
            result.paths.push(path);
            accounting.allocations.push(allocation);
        }
    }
    accounting.intended_volume_mm3 =
        accounting.boundary_intended_volume_mm3 + accounting.row_intended_volume_mm3;
    accounting.intended_minus_target_area_height_mm3 =
        accounting.intended_volume_mm3 - accounting.target_area_height_mm3;
    accounting.ownership_volume_difference_mm3 =
        accounting.intended_volume_mm3 - envelope_area * height;
    accounting.ownership_numeric_volume_bound_mm3 =
        ownership_numeric_bound(&envelope, &core, center, height, &policy, b)?;
    accounting.ownership_after_construction_volume_difference_mm3 =
        accounting.ownership_volume_difference_mm3;
    let mut base_resolved = true;
    if let Some(base_rule) = center_rule.base_for_corner_accounting() {
        let corner = corner_construction_balance(
            &result.target,
            allowance,
            center_inset_mm,
            base_rule,
            &core,
            &envelope,
            &result.paths[..result.boundary_path_count],
            accounting.row_intended_volume_mm3,
            spacing,
            height,
            &policy,
            b,
        )?;
        accounting.corner_construction_area_mm2 = corner.area_difference_mm2;
        accounting.corner_construction_area_height_mm3 = corner.area_difference_mm2 * height;
        accounting.corner_additional_contour_volume_mm3 = corner.additional_contour_volume_mm3;
        accounting.ownership_after_construction_volume_difference_mm3 +=
            accounting.corner_construction_area_height_mm3;
        accounting.corner_base_ownership_volume_difference_mm3 =
            Some(corner.base_volume_difference_mm3);
        accounting.corner_base_ownership_numeric_volume_bound_mm3 =
            Some(corner.base_numeric_volume_bound_mm3);
        base_resolved = corner.base_resolved();
    }
    let inside_allowance = domain::subset(&envelope, allowance, b)?;
    if !inside_allowance
        || (accounting.row_allocated_area_mm2 - core_area).abs()
            > accounting.row_partition_rounding_area_bound_mm2
                + 256. * f64::EPSILON * core_area.max(1.)
        || !base_resolved
        || accounting
            .ownership_after_construction_volume_difference_mm3
            .abs()
            > accounting.ownership_numeric_volume_bound_mm3
        || (accounting.row_intended_volume_mm3 - core_area * height).abs()
            > accounting.ownership_numeric_volume_bound_mm3
    {
        accounting.material_allocation_resolved = false;
        issue(
            result,
            "solid_material_allocation",
            &format!(
                "Actual line volume/ownership failed: envelope_in_allowance={inside_allowance}, raw_contour_and_rows_delta={} mm3, signed_corner_construction={} mm3, corrected_delta={} mm3 (bound {}), base_resolved={base_resolved} base_delta={:?} mm3 (bound {:?}), row_core_delta={} mm3, clipped_area_delta={} mm2 (local bound {}).",
                accounting.ownership_volume_difference_mm3,
                accounting.corner_construction_area_height_mm3,
                accounting.ownership_after_construction_volume_difference_mm3,
                accounting.ownership_numeric_volume_bound_mm3,
                accounting.corner_base_ownership_volume_difference_mm3,
                accounting.corner_base_ownership_numeric_volume_bound_mm3,
                accounting.row_intended_volume_mm3 - core_area * height,
                accounting.row_allocated_area_mm2 - core_area,
                accounting.row_partition_rounding_area_bound_mm2
            ),
            None,
            b,
        )?;
    }
    if !accounting.intended_volume_mm3.is_finite() {
        return Err(p::error(
            "numeric_overflow",
            "General solid allocation is nonfinite",
        ));
    }
    result.ordering = FillOrdering::BoundaryContoursThenClippedRows;
    result.actual_spacing_mm = Some(accounting.actual_row_spacing_mm);
    result.general_solid = Some(accounting);
    Ok(())
}

// A source-derived branch plan only. The caller must audit the complete new
// ordered path set against its old actual sweep before publishing any paths.
// In particular, this plan cannot itself certify whole-source coverage.
#[derive(Debug, Clone)]
pub(super) struct BranchChild {
    pub(super) original_path_index: usize,
    pub(super) span: [p::Point; 2],
    pub(super) width_mm: f64,
    pub(super) area_mm2: f64,
    pub(super) cell_boundary_error_mm: f64,
    pub(super) cell_sha256: String,
    pub(super) bounds_ticks: [[i64; 2]; 2],
    pub(super) band_bounds_ticks: [[i64; 2]; 2],
    pub(super) core_region_index: usize,
}

#[derive(Debug, Clone)]
pub(super) struct BranchPlan {
    pub(super) children: Vec<BranchChild>,
    pub(super) required_centerline_error_mm: f64,
}

impl BranchPlan {
    fn retained_bytes(&self) -> p::Result<u64> {
        let mut bytes = self.children.capacity() as u64 * std::mem::size_of::<BranchChild>() as u64;
        for child in &self.children {
            bytes = bytes
                .checked_add(child.cell_sha256.capacity() as u64)
                .ok_or_else(|| p::error("resource_budget", "Branch plan size overflow"))?;
        }
        Ok(bytes)
    }
}

fn adjoining_branch_owners(
    a: &GeneralRowOwnership,
    left: &GeneralRowOwnership,
    right: &GeneralRowOwnership,
    axis: Axis,
) -> bool {
    let (u, v) = if axis == Axis::X { (0, 1) } else { (1, 0) };
    a.core_region_index == left.core_region_index
        && left.core_region_index == right.core_region_index
        && a.band_bounds_ticks[1][v] == left.band_bounds_ticks[0][v]
        && left.band_bounds_ticks == right.band_bounds_ticks
        && a.bounds_ticks[0][u] == left.bounds_ticks[0][u]
        && left.bounds_ticks[1][u] == right.bounds_ticks[0][u]
        && right.bounds_ticks[1][u] == a.bounds_ticks[1][u]
}

// Construct one parent's disjoint funded children. The preceding parent is
// independent of the upper-row cut and is called only once per branch.
fn branch_parent_children(
    parent: usize,
    cell: &PolygonSet,
    owner: &GeneralRowOwnership,
    old: &d::NativePath,
    path_index: usize,
    cuts: &[i64],
    center: &PolygonSet,
    allowance: &PolygonSet,
    height: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<Option<Vec<BranchChild>>> {
    b.temporary(|b| {
        let q = Quantizer::new(&policy.accuracy)?;
        let axis = policy.axis;
        let (u, v) = if axis == Axis::X { (0, 1) } else { (1, 0) };
        let coord = |p: p::Point, k: usize| if k == 0 { p.x } else { p.y };
        let point = |along: i64, across: i64| {
            if axis == Axis::X {
                p::Point { x: along, y: across }
            } else {
                p::Point { x: across, y: along }
            }
        };
        if old.points.len() != 2 || old.bead.height_mm != height
            || old.bead.cross_section != d::CrossSection::RoundedRectangle
            || cuts.len() != if parent == 0 { 4 } else { 3 }
            || cuts[0] != owner.bounds_ticks[0][u]
            || *cuts.last().unwrap() != owner.bounds_ticks[1][u]
            || cuts.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Ok((None, 0));
        }
        let old_start = q.point([old.points[0].0[0], old.points[0].0[1]])?;
        let old_end = q.point([old.points[1].0[0], old.points[1].0[1]])?;
        let old_phase = coord(old_start, v);
        if old_phase != coord(old_end, v) { return Ok((None, 0)); }
        let old_lo = coord(old_start, u).min(coord(old_end, u));
        let old_hi = coord(old_start, u).max(coord(old_end, u));
        let loss = height * (1. - std::f64::consts::PI / 4.);
        let spacing = policy.width_mm - loss;
        let mut partition = empty(&policy.accuracy);
        let mut area_sum = 0.;
        let mut children = Vec::new();
        for child_index in 0..cuts.len() - 1 {
            let mut child_lo = owner.bounds_ticks[0];
            let mut child_hi = owner.bounds_ticks[1];
            child_lo[u] = cuts[child_index];
            child_hi[u] = cuts[child_index + 1];
            let child = box_intersection(cell, child_lo, child_hi, &policy.accuracy, b)?;
            if child.regions.is_empty() { return Ok((None, 0)); }
            if !partition.regions.is_empty() && !partition.boolean(
                &child, BooleanOp::Intersection, &policy.accuracy, b)?.polygons.regions.is_empty()
            { return Ok((None, 0)); }
            partition = partition.boolean(&child, BooleanOp::Union, &policy.accuracy, b)?.polygons;
            let pitch = owner.band_bounds_ticks[1][v] - owner.band_bounds_ticks[0][v] + 1;
            let mut phase = old_phase;
            let mut chord = clip::rows(&child, axis, pitch, phase, b)?;
            if !chord.collapsed.is_empty() || chord.spans.len() != 1 { return Ok((None, 0)); }
            let mut chord_lo = coord(chord.spans[0][0], u);
            let mut chord_hi = coord(chord.spans[0][1], u);
            let area = charged_area(&child, &policy.accuracy, b)?;
            let minimum = (area / (spacing * MAX_SPACING_FACTOR) / policy.accuracy.quantum_mm).ceil() as i64;
            let nominal = (area / spacing / policy.accuracy.quantum_mm).floor() as i64;
            if minimum <= 0 || nominal < minimum { return Ok((None, 0)); }
            // A terminal child keeps the parent's original end cap only if
            // its actual bead is at least as wide. The same floor on every
            // child also keeps a translated lower-row edge from receding.
            let old_flow = old.bead.width_mm - loss;
            if !old_flow.is_finite() || old_flow <= 0. { return Ok((None, 0)); }
            let width_preserving =
                (area / old_flow / policy.accuracy.quantum_mm).floor() as i64;
            let outer = (parent == 1 && child_index == 0) || (parent == 2 && child_index == 1);
            let target = if parent == 0 {
                // Fund toward the whole child chord, then keep the old width.
                // Conservation can leave a short join gap, so keep each old
                // terminal rather than moving its cap inward to meet the cut.
                nominal.min(chord_hi - chord_lo)
            } else if parent == 1 {
                if outer { cuts[1] - chord_lo } else { old_hi - cuts[1] }
            } else if outer {
                chord_hi - cuts[1]
            } else {
                cuts[1] - old_lo
            };
            let funded = (if parent == 0 { target } else { target.clamp(minimum, nominal) })
                .min(width_preserving);
            if funded < minimum { return Ok((None, 0)); }
            let flow = exact_flow_spacing(&child, funded, policy.accuracy.quantum_mm, b)?;
            let epsilon = 64. * f64::EPSILON * spacing.max(flow.abs()).max(1.);
            if !flow.is_finite() || flow + epsilon < spacing
                || flow > spacing * MAX_SPACING_FACTOR + epsilon
            { return Ok((None, 0)); }
            let mut width = flow.max(spacing).min(spacing * MAX_SPACING_FACTOR) + loss;
            for _ in 0..4 {
                let factor = (width - loss) / spacing;
                if factor > MAX_SPACING_FACTOR { width = width.next_down(); }
                else if factor < 1. { width = width.next_up(); }
                else { break; }
            }
            if width < old.bead.width_mm { return Ok((None, 0)); }
            if (parent == 0 && child_index != 1) || outer {
                phase = old_phase + q.tick((width - old.bead.width_mm) / 2.)?;
                chord = clip::rows(&child, axis, pitch, phase, b)?;
                if !chord.collapsed.is_empty() || chord.spans.len() != 1 { return Ok((None, 0)); }
                chord_lo = coord(chord.spans[0][0], u);
                chord_hi = coord(chord.spans[0][1], u);
            }
            if funded > chord_hi - chord_lo
                || !(1. ..=MAX_SPACING_FACTOR).contains(&((width - loss) / spacing))
                || q.mm(phase - owner.band_bounds_ticks[0][v])
                    .max(q.mm(owner.band_bounds_ticks[1][v] - phase)) > width / 2.
            { return Ok((None, 0)); }
            let (lo, hi) = if parent == 0 {
                if child_index == 0 { (old_lo, old_lo + funded) }
                else if child_index == 1 { (chord_lo, chord_lo + funded) }
                else { (old_hi - funded, old_hi) }
            } else if parent == 1 && outer {
                let hi = cuts[1].min(chord_hi);
                (hi - funded, hi)
            } else if parent == 1 {
                let mut hi = old_hi.min(chord_hi);
                let mut lo = hi - funded;
                if lo < cuts[1] { lo = cuts[1]; hi = lo + funded; }
                (lo, hi)
            } else if outer {
                let lo = cuts[1].max(chord_lo);
                (lo, lo + funded)
            } else {
                let mut lo = old_lo.max(chord_lo);
                let mut hi = lo + funded;
                if hi > cuts[1] { hi = cuts[1]; lo = hi - funded; }
                (lo, hi)
            };
            if parent == 0 && (match child_index {
                0 => lo != old_lo || hi > cuts[1],
                1 => lo != cuts[1] || hi != cuts[2],
                _ => hi != old_hi || lo < cuts[2],
            }) { return Ok((None, 0)); }
            if lo < child_lo[u] || hi > child_hi[u] || lo < chord_lo || hi > chord_hi || lo >= hi
            { return Ok((None, 0)); }
            let span = [point(lo, phase), point(hi, phase)];
            // The funded length above is an integer grid distance, while the
            // emitted NativePath carries absolute f64 endpoints. Subtracting
            // those endpoints can round by several ULPs far from the origin.
            // Use the actual emitted metric when setting the bead width, so
            // its commanded volume still debits this exact ownership cell.
            let emitted_length = (q.mm(hi) - q.mm(lo)).abs();
            if !emitted_length.is_finite() || emitted_length <= 0. {
                return Ok((None, 0));
            }
            width = area / emitted_length + loss;
            if !width.is_finite() || width < old.bead.width_mm
                || !(1. ..=MAX_SPACING_FACTOR).contains(&((width - loss) / spacing))
                || q.mm(phase - owner.band_bounds_ticks[0][v])
                    .max(q.mm(owner.band_bounds_ticks[1][v] - phase)) > width / 2.
                || ((parent == 0 && child_index != 1) || outer)
                    && old_phase + q.tick((width - old.bead.width_mm) / 2.)? != phase
            { return Ok((None, 0)); }
            let emitted_volume = emitted_length
                * (height * (width - height)
                    + std::f64::consts::PI * height.powi(2) / 4.);
            let funded_volume = area * height;
            if (emitted_volume - funded_volume).abs()
                > 64. * f64::EPSILON * emitted_volume.abs().max(funded_volume.abs())
            { return Ok((None, 0)); }
            if !endpoints_in_open_center(span, center, b)?
                || !domain::admits_span(span, allowance, width / 2., &policy.accuracy, b)?
            { return Ok((None, 0)); }
            area_sum += area;
            grow(&mut children, b)?;
            children.push(BranchChild {
                original_path_index: path_index, span, width_mm: width, area_mm2: area,
                cell_boundary_error_mm: child.boundary_error_bound_mm,
                cell_sha256: hash(&child, b)?, bounds_ticks: [child_lo, child_hi],
                band_bounds_ticks: owner.band_bounds_ticks, core_region_index: owner.core_region_index,
            });
        }
        if !domain::subset(&partition, cell, b)? || !domain::subset(cell, &partition, b)?
            || (area_sum - owner.area_mm2).abs()
                > 256. * f64::EPSILON * area_sum.abs().max(owner.area_mm2.abs()).max(1.)
        { return Ok((None, 0)); }
        let bytes = children.capacity() as u64 * std::mem::size_of::<BranchChild>() as u64
            + children.iter().map(|c| c.cell_sha256.capacity() as u64).sum::<u64>();
        Ok((Some(children), bytes))
    })
}

/// Derive at most seven disjoint upper-row cuts from the old row spans. The
/// preceding band's three children and all parent ownership hashes are computed
/// once. These plans have no coverage authority until the local and global
/// actual-sweep audits accept one.
pub(super) fn branch_candidates(
    core_part: &PolygonSet,
    center: &PolygonSet,
    allowance: &PolygonSet,
    rows: [(&d::NativePath, &GeneralRowOwnership, usize); 3],
    height: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<Vec<BranchPlan>> {
    b.temporary(|b| {
        let q = Quantizer::new(&policy.accuracy)?;
        let (u, v) = if policy.axis == Axis::X { (0, 1) } else { (1, 0) };
        let coord = |p: p::Point, k: usize| if k == 0 { p.x } else { p.y };
        let [(_, a, _), (_, left, _), (_, right, _)] = rows;
        if !adjoining_branch_owners(a, left, right, policy.axis)
            || rows.iter().any(|(_, owner, _)| owner.extended_core_span_ticks.is_some())
            || rows.iter().any(|(path, _, _)| path.points.len() != 2)
        { return Ok((Vec::new(), 0)); }
        let old_row = q.point([rows[0].0.points[0].0[0], rows[0].0.points[0].0[1]])?;
        let old_phase = coord(old_row, v);
        let max_width = (policy.width_mm - height * (1. - std::f64::consts::PI / 4.))
            * MAX_SPACING_FACTOR + height * (1. - std::f64::consts::PI / 4.);
        let maximum_radius = q.tick(max_width / 2.)?;
        let bottom = left.band_bounds_ticks[0][v];
        let top = left.band_bounds_ticks[1][v];
        let slack = maximum_radius - (top - bottom + 1) / 2;
        if slack < 4 || old_phase <= a.band_bounds_ticks[0][v]
            || old_phase >= a.band_bounds_ticks[1][v]
        { return Ok((Vec::new(), 0)); }
        let next_band = box_intersection(core_part, left.band_bounds_ticks[0],
            left.band_bounds_ticks[1], &policy.accuracy, b)?;
        let branches = clip::rows(&next_band, policy.axis, top - bottom + 1, bottom + 1, b)?;
        if !branches.collapsed.is_empty() || branches.spans.len() != 2
        { return Ok((Vec::new(), 0)); }
        let inner_left = coord(branches.spans[0][1], u);
        let inner_right = coord(branches.spans[1][0], u);
        if !(a.bounds_ticks[0][u] < inner_left && inner_left < inner_right
            && inner_right < a.bounds_ticks[1][u])
        { return Ok((Vec::new(), 0)); }
        let first_band = box_intersection(core_part, a.band_bounds_ticks[0],
            a.band_bounds_ticks[1], &policy.accuracy, b)?;
        let bands = [&first_band, &next_band, &next_band];
        let mut parents = Vec::new();
        for ((_, owner, _), band) in rows.iter().zip(bands) {
            let cell = box_intersection(band, owner.bounds_ticks[0], owner.bounds_ticks[1],
                &policy.accuracy, b)?;
            if hash(&cell, b)? != owner.cell_sha256.as_str() {
                return Err(p::error("solid_material_allocation", "Changed branch ownership cell"));
            }
            grow(&mut parents, b)?;
            parents.push(cell);
        }
        let row_cuts = [a.bounds_ticks[0][u], inner_left, inner_right, a.bounds_ticks[1][u]];
        let Some(first_children) = branch_parent_children(0, &parents[0], a, rows[0].0,
            rows[0].2, &row_cuts, center, allowance, height, policy, b)?
        else { return Ok((Vec::new(), 0)); };
        let mut old_ends = [[0i64; 2]; 2];
        for (k, (path, owner, _)) in rows[1..].iter().enumerate() {
            let p0 = q.point([path.points[0].0[0], path.points[0].0[1]])?;
            let p1 = q.point([path.points[1].0[0], path.points[1].0[1]])?;
            if coord(p0, v) != coord(p1, v) { return Ok((Vec::new(), 0)); }
            let lo = coord(p0, u).min(coord(p1, u));
            let hi = coord(p0, u).max(coord(p1, u));
            if !(owner.bounds_ticks[0][u] < lo && lo < hi && hi < owner.bounds_ticks[1][u])
            { return Ok((Vec::new(), 0)); }
            old_ends[k] = [lo, hi];
        }
        let mut plans = Vec::new();
        for eighth in [4, 3, 5, 2, 6, 1, 7] {
            b.charge(0, 1)?;
            let left_span = old_ends[0][1] - old_ends[0][0];
            let right_span = old_ends[1][1] - old_ends[1][0];
            let left_cut = old_ends[0][0] + (i128::from(left_span) * eighth / 8) as i64;
            let right_cut = old_ends[1][1] - (i128::from(right_span) * eighth / 8) as i64;
            let left_cuts = [left.bounds_ticks[0][u], left_cut, left.bounds_ticks[1][u]];
            let right_cuts = [right.bounds_ticks[0][u], right_cut, right.bounds_ticks[1][u]];
            let Some(left_children) = branch_parent_children(1, &parents[1], left, rows[1].0,
                rows[1].2, &left_cuts, center, allowance, height, policy, b)?
            else { continue; };
            let Some(right_children) = branch_parent_children(2, &parents[2], right, rows[2].0,
                rows[2].2, &right_cuts, center, allowance, height, policy, b)?
            else { continue; };
            reserve::<BranchChild>(7, b)?;
            let mut children = Vec::with_capacity(7);
            for child in &first_children {
                b.charge(child.cell_sha256.capacity() as u64, 1)?;
                children.push(child.clone());
            }
            children.extend(left_children);
            children.extend(right_children);
            children.sort_by(|a, z| a.original_path_index.cmp(&z.original_path_index)
                .then_with(|| coord(a.span[0], v).cmp(&coord(z.span[0], v)))
                .then_with(|| coord(a.span[0], u).cmp(&coord(z.span[0], u))));
            let required_centerline_error_mm = children.iter().fold(0.0_f64, |bound, child|
                bound.max(child.cell_boundary_error_mm + policy.accuracy.quantum_mm));
            grow(&mut plans, b)?;
            plans.push(BranchPlan { children, required_centerline_error_mm });
        }
        let bytes = plans.capacity() as u64 * std::mem::size_of::<BranchPlan>() as u64
            + plans.iter().map(BranchPlan::retained_bytes).collect::<p::Result<Vec<_>>>()?
                .into_iter().sum::<u64>();
        Ok((plans, bytes))
    })
}

#[cfg(test)]
pub(super) fn plan_adjacent_branch(
    core_part: &PolygonSet, center: &PolygonSet, allowance: &PolygonSet,
    rows: [(&d::NativePath, &GeneralRowOwnership, usize); 3], height: f64,
    policy: &FillPolicy, b: &mut WorkBudget,
) -> p::Result<Option<BranchPlan>> {
    Ok(branch_candidates(core_part, center, allowance, rows, height, policy, b)?
        .into_iter().next())
}

fn branch_path_bounds(
    path: &d::NativePath, error_mm: f64, q: &Quantizer,
    b: &mut WorkBudget,
) -> p::Result<[[i64; 2]; 2]> {
    if path.points.len() < 2 { return Err(p::error("fill_geometry", "Empty branch path")); }
    let radius = ((path.bead.width_mm / 2. + error_mm) / q.mm(1)).ceil();
    if !radius.is_finite() || radius < 0. || radius > i64::MAX as f64 {
        return Err(p::error("numeric_overflow", "Branch capsule bounds overflow"));
    }
    let pad = radius as i64;
    let mut lo = [i64::MAX; 2];
    let mut hi = [i64::MIN; 2];
    for point in &path.points {
        b.charge(0, 1)?;
        let tick = q.point([point.0[0], point.0[1]])?;
        lo[0] = lo[0].min(tick.x); lo[1] = lo[1].min(tick.y);
        hi[0] = hi[0].max(tick.x); hi[1] = hi[1].max(tick.y);
    }
    for k in 0..2 {
        lo[k] = lo[k].checked_sub(pad).ok_or_else(|| p::error("numeric_overflow", "Branch window overflow"))?;
        hi[k] = hi[k].checked_add(pad).ok_or_else(|| p::error("numeric_overflow", "Branch window overflow"))?;
    }
    Ok([lo, hi])
}

#[cfg(test)]
fn branch_rect(bounds: [[i64; 2]; 2], a: &AccuracyPolicy, b: &mut WorkBudget) -> p::Result<PolygonSet> {
    reserve::<p::Ring>(1, b)?;
    reserve::<p::Point>(4, b)?;
    PolygonSet::from_rings(vec![p::Ring { points: vec![
        p::Point { x: bounds[0][0], y: bounds[0][1] },
        p::Point { x: bounds[1][0], y: bounds[0][1] },
        p::Point { x: bounds[1][0], y: bounds[1][1] },
        p::Point { x: bounds[0][0], y: bounds[1][1] },
    ] }], a, b)
}

fn branch_clone_path(path: &d::NativePath, b: &mut WorkBudget) -> p::Result<d::NativePath> {
    let mut bytes = path.id.capacity() + path.object_id.capacity()
        + path.material_id.capacity() + path.stratum.id.capacity()
        + path.points.capacity() * std::mem::size_of::<d::PointMm>()
        + path.memberships.capacity() * std::mem::size_of::<Vec<d::FeatureMembership>>();
    for members in &path.memberships {
        bytes += members.capacity() * std::mem::size_of::<d::FeatureMembership>();
        for member in members { bytes += member.feature_id.capacity(); }
    }
    b.charge(bytes as u64, 1)?;
    Ok(path.clone())
}

fn branch_sweep_path(
    child: &BranchChild, old: &d::NativePath, q: &Quantizer,
    height: f64, b: &mut WorkBudget,
) -> p::Result<d::NativePath> {
    let mut path = branch_clone_path(old, b)?;
    reserve::<d::PointMm>(2, b)?;
    path.points = vec![
        d::PointMm([q.mm(child.span[0].x), q.mm(child.span[0].y), old.stratum.top_z_mm]),
        d::PointMm([q.mm(child.span[1].x), q.mm(child.span[1].y), old.stratum.top_z_mm]),
    ];
    path.bead.width_mm = child.width_mm;
    path.desired_volume_mm3 = child.area_mm2 * height;
    Ok(path)
}

fn branch_local_sweep(
    paths: &[d::NativePath], center_error: f64, policy: &FillPolicy,
    original_arc_mm: f64,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    if paths.is_empty() { return Ok(empty(&policy.accuracy)); }
    b.temporary(|b| {
        let mut topology = Vec::new();
        let (coverage, _) = sweep_fill_paths_with_arc(paths, center_error, policy,
            Some(original_arc_mm), &mut topology, b)?;
        let bytes = coverage.retained_bytes()?;
        Ok((coverage, bytes))
    })
}

// Local old-coverage filter. Sweep unchanged neighbours and the three old
// rows once, then all seven new rows for each cut. Exact face membership in
// these original sweep polygons decides local no-loss and improvement without
// rounding a new required intersection. This filter can reject but cannot
// publish a path or waive the final complete FillResult audit.
pub(super) fn choose_locally_covered_branch(
    paths: &[d::NativePath], target: &PolygonSet, policy: &FillPolicy,
    center_error: f64, original_construction: &SweepConstruction,
    plans: &[BranchPlan], first: usize,
    height: f64, b: &mut WorkBudget,
) -> p::Result<Option<usize>> {
    b.temporary(|b| {
        if plans.is_empty() || first.checked_add(3).is_none_or(|end| end > paths.len())
            || plans.iter().any(|plan| plan.children.len() != 7
                || plan.children.iter().any(|c| c.original_path_index >= paths.len()))
        { return Ok((None, 0)); }
        let q = Quantizer::new(&policy.accuracy)?;
        let error = plans.iter().fold(center_error, |e, plan|
            e.max(plan.required_centerline_error_mm));
        let u = if policy.axis == Axis::X { 0 } else { 1 };
        let first_lo = plans[0].children[..3].iter().map(|c| c.bounds_ticks[0][u]).min().unwrap();
        let first_hi = plans[0].children[..3].iter().map(|c| c.bounds_ticks[1][u]).max().unwrap();
        let Some(_middle_index) = plans[0].children[..3].iter().position(|c|
            c.bounds_ticks[0][u] > first_lo && c.bounds_ticks[1][u] < first_hi)
        else { return Ok((None, 0)); };
        let mut boxes = Vec::new();
        for path in &paths[first..first + 3] {
            grow(&mut boxes, b)?;
            boxes.push(branch_path_bounds(path, error, &q, b)?);
        }
        reserve::<d::NativePath>(3, b)?;
        let mut first_paths = Vec::with_capacity(3);
        for child in &plans[0].children[..3] {
            first_paths.push(branch_sweep_path(child, &paths[child.original_path_index],
                &q, height, b)?);
        }
        for path in &first_paths {
            grow(&mut boxes, b)?;
            boxes.push(branch_path_bounds(path, error, &q, b)?);
        }
        #[cfg(test)]
        let mut window = empty(&policy.accuracy);
        #[cfg(test)]
        {
        for bounds in &boxes {
            let rect = branch_rect(*bounds, &policy.accuracy, b)?;
            window = window.boolean(&rect, BooleanOp::Union, &policy.accuracy, b)?.polygons;
        }
        window = window.boolean(&target, BooleanOp::Intersection,
            &policy.accuracy, b)?.polygons;
        }
        let mut neighbours = Vec::new();
        for (index, path) in paths.iter().enumerate() {
            if (first..first + 3).contains(&index) { continue; }
            let span = branch_path_bounds(path, error, &q, b)?;
            if boxes.iter().any(|w| (0..2).all(|k| span[0][k] <= w[1][k] && w[0][k] <= span[1][k])) {
                grow(&mut neighbours, b)?;
                neighbours.push(branch_clone_path(path, b)?);
            }
        }
        let original_arc_mm = original_construction.arc_tolerance_mm;
        let neighbour_cov = branch_local_sweep(&neighbours, error, &policy, original_arc_mm, b)?;
        let old_cov = branch_local_sweep(&paths[first..first + 3], error, &policy, original_arc_mm, b)?;
        #[cfg(test)]
        let old_full = neighbour_cov.boolean(&old_cov, BooleanOp::Union,
            &policy.accuracy, b)?.polygons;
        #[cfg(test)]
        let base_lost = window.boolean(&old_full, BooleanOp::Difference,
            &policy.accuracy, b)?.polygons;
        for (index, plan) in plans.iter().enumerate() {
            let passed = b.temporary(|b| {
                reserve::<d::NativePath>(7, b)?;
                let mut changed = Vec::with_capacity(7);
                for child in &plan.children {
                    changed.push(branch_sweep_path(child,
                        &paths[child.original_path_index], &q, height, b)?);
                }
                let coverage = match branch_local_sweep(&changed, error, &policy, original_arc_mm, b) {
                    Ok(v) => v,
                    Err(e) if e.code == "numeric_uncertainty" || e.code == "fill_geometry" => {
                        #[cfg(test)]
                        eprintln!("branch_local candidate={index} sweep_refusal={} {}", e.code, e.message);
                        return Ok((false, 0));
                    }
                    Err(e) => return Err(e),
                };
                // Search original integer rings for an open face actually lost
                // or gained. A newly rounded Difference/Intersection polygon
                // cannot certify a sub-grid missing sliver.
                let loss_witness = match exact_face::uncovered_face(
                    target, &old_cov, &neighbour_cov, &coverage, &boxes, b)
                {
                    Ok(witness) => witness,
                    Err(e) if e.code == "numeric_uncertainty" => {
                        #[cfg(test)]
                        eprintln!("branch_local candidate={index} exact_loss_uncertain={}", e.message);
                        return Ok((false, 0));
                    }
                    Err(e) => return Err(e),
                };
                let gain_witness = if loss_witness.is_none() {
                    match exact_face::uncovered_face(
                        target, &coverage, &neighbour_cov, &old_cov, &boxes, b)
                    {
                        Ok(witness) => witness,
                        Err(e) if e.code == "numeric_uncertainty" => {
                            #[cfg(test)]
                            eprintln!("branch_local candidate={index} exact_gain_uncertain={}", e.message);
                            return Ok((false, 0));
                        }
                        Err(e) => return Err(e),
                    }
                } else { None };
                let no_new_loss = loss_witness.is_none();
                let improves = gain_witness.is_some();
                #[cfg(test)]
                let full = neighbour_cov.boolean(&coverage, BooleanOp::Union,
                    &policy.accuracy, b)?.polygons;
                #[cfg(test)]
                let lost = window.boolean(&full, BooleanOp::Difference,
                    &policy.accuracy, b)?.polygons;
                #[cfg(test)]
                let (rounded_no_new_loss, subset_refusal) =
                    domain::subset_with_refusal(&lost, &base_lost, b)?;
                #[cfg(test)]
                {
                    // Retain the old rounded-difference result for comparison;
                    // only the direct exact face witness controls admission.
                    let extra = lost.boolean(&base_lost, BooleanOp::Difference,
                        &policy.accuracy, b)?.polygons;
                    eprintln!("branch_local candidate={index} exact_no_new_loss={no_new_loss} loss_witness={loss_witness:?} rounded_no_new_loss={rounded_no_new_loss} subset_refusal={subset_refusal:?} exact_improves={improves} gain_witness={gain_witness:?} old_missing_mm2={} new_missing_mm2={} extra_mm2={} extra_regions={} old_error_mm={} new_error_mm={}",
                        charged_area(&base_lost, &policy.accuracy, b)?,
                        charged_area(&lost, &policy.accuracy, b)?,
                        charged_area(&extra, &policy.accuracy, b)?,
                        extra.regions.len(), base_lost.boundary_error_bound_mm,
                        lost.boundary_error_bound_mm);
                    if no_new_loss && improves {
                        let cohorts = |paths: &[d::NativePath]| {
                            paths.first().map_or(0, |_| 1 + paths.windows(2)
                                .filter(|pair| pair[0].bead.width_mm != pair[1].bead.width_mm).count())
                        };
                        let neighbour_construction =
                            path_sweep_construction_with_arc(error, &neighbours, policy, Some(original_arc_mm), b);
                        let old_construction =
                            path_sweep_construction_with_arc(error, &paths[first..first + 3], policy, Some(original_arc_mm), b);
                        let new_construction =
                            path_sweep_construction_with_arc(error, &changed, policy, Some(original_arc_mm), b);
                        eprintln!("branch_local_construction candidate={index} center_error_mm={error} neighbour_paths={} neighbour_cohorts={} neighbours={neighbour_construction:?} old_paths=3 old_cohorts={} old_three={old_construction:?} new_paths=7 new_cohorts={} new_seven={new_construction:?}",
                            neighbours.len(), cohorts(&neighbours),
                            cohorts(&paths[first..first + 3]), cohorts(&changed));
                    }
                    for (child_index, child) in plan.children.iter().enumerate() {
                        eprintln!("branch_local child={child_index} parent={} span={:?} width_mm={} cell={:?}",
                            child.original_path_index, child.span, child.width_mm,
                            child.bounds_ticks);
                    }
                    for (component_index, component) in extra.regions.iter().enumerate() {
                        let mut low = [i64::MAX; 2];
                        let mut high = [i64::MIN; 2];
                        for point in &component.outer.points {
                            b.charge(0, 1)?;
                            low[0] = low[0].min(point.x);
                            low[1] = low[1].min(point.y);
                            high[0] = high[0].max(point.x);
                            high[1] = high[1].max(point.y);
                        }
                        let located = extra.select_region(component_index, &policy.accuracy, b)?;
                        eprintln!("branch_local extra={component_index} ticks={:?}..{:?} area_mm2={}",
                            low, high, charged_area(&located, &policy.accuracy, b)?);
                    }
                }
                Ok((no_new_loss && improves, 0))
            })?;
            if passed { return Ok((Some(index), 0)); }
        }
        Ok((None, 0))
    })
}

/// Inspect at most one actual uncovered binary branch after the baseline
/// native sweep. All source/ownership identities are recomputed; no proxy
/// score is treated as evidence of deposited coverage.
pub(super) fn plan_uncovered_branch(
    result: &FillResult,
    center: &PolygonSet,
    allowance: &PolygonSet,
    height: f64,
    b: &mut WorkBudget,
) -> p::Result<Option<BranchPlan>> {
    b.temporary(|b| {
        let Some(accounting) = &result.general_solid else {
            return Ok((None, 0));
        };
        if result.paths.len() < result.boundary_path_count + 3 {
            return Ok((None, 0));
        }
        if accounting.allocations.len() != result.paths.len() {
            return Err(p::error(
                "solid_material_allocation",
                "Branch allocations differ from paths",
            ));
        }
        if !accounting.material_allocation_resolved
            || result.policy.width_mm < result.policy.nozzle_diameter_mm
            || !(result.boundary_path_count..result.paths.len() - 2).any(|i| {
                match (
                    &accounting.allocations[i].ownership,
                    &accounting.allocations[i + 1].ownership,
                    &accounting.allocations[i + 2].ownership,
                ) {
                    (Some(a), Some(left), Some(right)) => {
                        adjoining_branch_owners(a, left, right, result.policy.axis)
                    }
                    _ => false,
                }
            })
        {
            return Ok((None, 0));
        }
        if hash(&result.target, b)? != accounting.target_sha256.as_str()
            || hash(center, b)? != accounting.center_domain_sha256.as_str()
            || hash(allowance, b)? != accounting.allowance_sha256.as_str()
        {
            return Err(p::error(
                "solid_material_allocation",
                "Changed branch source identity",
            ));
        }
        let missing = result
            .target
            .boolean(
                &result.coverage,
                BooleanOp::Difference,
                &result.policy.accuracy,
                b,
            )?
            .polygons;
        if missing.regions.is_empty() {
            return Ok((None, 0));
        }
        let loss = height * (1. - std::f64::consts::PI / 4.);
        let spacing = result.policy.width_mm - loss;
        let mut topology = Vec::new();
        let core = domain::domain(
            &result.target,
            allowance,
            accounting.center_inset_mm,
            &accounting.center_rule,
            spacing / 2.,
            &result.policy.accuracy,
            &mut topology,
            b,
        )?;
        if hash(&core, b)? != accounting.row_core_sha256.as_str() {
            return Err(p::error(
                "solid_material_allocation",
                "Changed branch core identity",
            ));
        }
        for i in result.boundary_path_count..result.paths.len() - 2 {
            let [a, left, right] = [
                &accounting.allocations[i],
                &accounting.allocations[i + 1],
                &accounting.allocations[i + 2],
            ];
            let (Some(a_owner), Some(left_owner), Some(right_owner)) =
                (&a.ownership, &left.ownership, &right.ownership)
            else {
                continue;
            };
            for j in i..i + 3 {
                if hash(&result.paths[j], b)? != accounting.allocations[j].path_sha256.as_str() {
                    return Err(p::error(
                        "solid_material_allocation",
                        "Changed branch path identity",
                    ));
                }
            }
            if a_owner.core_region_index >= core.regions.len() {
                return Err(p::error(
                    "solid_material_allocation",
                    "Branch core region missing",
                ));
            }
            // This exact owner predicate is also the first admission check
            // in branch_candidates. Keep all three path identities and the
            // source-bound core index checked above, then avoid constructing
            // a band and intersecting the whole missing set for an ineligible
            // window. Eligible windows still use the original geometry path.
            if !adjoining_branch_owners(a_owner, left_owner, right_owner, result.policy.axis) {
                continue;
            }
            let core_part =
                core.select_region(a_owner.core_region_index, &result.policy.accuracy, b)?;
            let next_band = box_intersection(
                &core_part,
                left_owner.band_bounds_ticks[0],
                left_owner.band_bounds_ticks[1],
                &result.policy.accuracy,
                b,
            )?;
            let local_missing = missing
                .boolean(
                    &next_band,
                    BooleanOp::Intersection,
                    &result.policy.accuracy,
                    b,
                )?
                .polygons;
            if local_missing.regions.is_empty() {
                continue;
            }
            let candidates = branch_candidates(
                &core_part,
                center,
                allowance,
                [
                    (&result.paths[i], a_owner, i),
                    (&result.paths[i + 1], left_owner, i + 1),
                    (&result.paths[i + 2], right_owner, i + 2),
                ],
                height,
                &result.policy,
                b,
            )?;
            let chosen = match choose_locally_covered_branch(
                &result.paths, &result.target, &result.policy,
                result.centerline_error_bound_mm,
                result.sweep_construction.as_ref().ok_or_else(|| p::error(
                    "fill_geometry", "Missing original sweep construction"))?,
                &candidates, i, height, b,
            ) {
                Ok(Some(index)) => index,
                Ok(None) => continue,
                Err(e) if e.code == "numeric_uncertainty" || e.code == "fill_geometry" => continue,
                Err(e) => return Err(e),
            };
            let plan = candidates.into_iter().nth(chosen).unwrap();
            let bytes = plan.retained_bytes()?;
            return Ok((Some(plan), bytes));
        }
        Ok((None, 0))
    })
}

/// Build actual paths from the source-derived plan. All emitted widths and
/// points are explicit; no nominal .4 mm label hides a different bead.
pub(super) fn materialize_branch(
    result: &FillResult,
    plan: &BranchPlan,
    input: LayerInput<'_>,
    features: &d::FeatureSet,
    height: f64,
    b: &mut WorkBudget,
) -> p::Result<Vec<d::NativePath>> {
    let q = Quantizer::new(&result.policy.accuracy)?;
    reserve::<d::NativePath>(plan.children.len(), b)?;
    let mut paths = Vec::with_capacity(plan.children.len());
    for child in &plan.children {
        let old = result
            .paths
            .get(child.original_path_index)
            .ok_or_else(|| p::error("solid_material_allocation", "Branch parent path missing"))?;
        if old.points.len() != 2 || child.width_mm < result.policy.width_mm {
            return Err(p::error(
                "solid_material_allocation",
                "Unqualified branch child",
            ));
        }
        let xy = child.span.map(|p| [q.mm(p.x), q.mm(p.y)]);
        let length = (xy[1][0] - xy[0][0]).hypot(xy[1][1] - xy[0][1]);
        let bead = d::DesiredBead {
            width_mm: child.width_mm,
            height_mm: height,
            cross_section: d::CrossSection::RoundedRectangle,
        };
        let volume = length * d::bead_area(&bead).map_err(|e| p::error(&e.code, e.message))?;
        let charged = child.area_mm2 * height;
        let epsilon = 64. * f64::EPSILON * charged.abs().max(volume.abs()).max(1.);
        if !volume.is_finite() || (volume - charged).abs() > epsilon {
            return Err(p::error(
                "fill_volume_accounting",
                "Branch actual line volume differs from its cell",
            ));
        }
        b.charge(
            old.object_id.len() as u64 + old.material_id.len() as u64 + 256,
            1,
        )?;
        let id = format!(
            "fill-branch:{}:{}:{}",
            result.path_geometry_sha256, child.original_path_index, child.cell_sha256,
        );
        b.metadata(&(&id, &old.object_id, &old.material_id, &old.stratum))?;
        reserve::<d::PointMm>(2, b)?;
        let points = vec![
            d::PointMm([xy[0][0], xy[0][1], q.mm(result.slab.top)]),
            d::PointMm([xy[1][0], xy[1][1], q.mm(result.slab.top)]),
        ];
        let memberships = memberships(&points, &result.object_id, features, b)?;
        paths.push(d::NativePath {
            id,
            object_id: old.object_id.clone(),
            material_id: old.material_id.clone(),
            tool: old.tool,
            role: old.role.clone(),
            stratum: old.stratum.clone(),
            points,
            bead,
            desired_volume_mm3: volume,
            memberships,
        });
    }
    // Memberships and stratum must reflect the exact same bound layer as the
    // original parents, even when the new segment crosses a feature edge.
    if input.section.object.id != result.object_id {
        return Err(p::error("stale_source", "Branch object changed"));
    }
    Ok(paths)
}

/// Publish only a fully swept branch that keeps every previously covered
/// required point and passes the same final source, overlap and construction
/// gates. A failed candidate leaves the original result untouched.
pub(super) fn accept_audited_branch(
    result: &mut FillResult,
    plan: BranchPlan,
    paths: Vec<d::NativePath>,
    coverage: PolygonSet,
    construction: SweepConstruction,
    allowance: &PolygonSet,
    input: LayerInput<'_>,
    features: &d::FeatureSet,
    height: f64,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    if plan.children.len() != 7
        || paths.len() != 7
        || result.policy.width_mm < result.policy.nozzle_diameter_mm
    {
        return Ok(false);
    }
    let first = plan.children[0].original_path_index;
    if first < result.boundary_path_count
        || first + 2 >= result.paths.len()
        || !plan.children[..3]
            .iter()
            .all(|c| c.original_path_index == first)
        || !plan.children[3..5]
            .iter()
            .all(|c| c.original_path_index == first + 1)
        || !plan.children[5..]
            .iter()
            .all(|c| c.original_path_index == first + 2)
    {
        return Ok(false);
    }
    let Some(accounting) = &result.general_solid else {
        return Ok(false);
    };
    if !accounting.material_allocation_resolved
        || accounting.allocations.len() != result.paths.len()
        || construction.inherited_centerline_error_mm
            < result
                .centerline_error_bound_mm
                .max(plan.required_centerline_error_mm)
        || coverage.boundary_error_bound_mm > construction.sweep_error_limit_mm
        || coverage.boundary_error_bound_mm + construction.post_sweep_allowance_mm
            > result.policy.accuracy.max_boundary_error_mm
    {
        return Ok(false);
    }
    let q = Quantizer::new(&result.policy.accuracy)?;
    let old_desired = result.volumes.desired_mm3.ok_or_else(|| {
        p::error(
            "fill_volume_accounting",
            "Branch base desired volume missing",
        )
    })?;
    let (u, v) = if result.policy.axis == Axis::X {
        (0, 1)
    } else {
        (1, 0)
    };
    let mut old_volume = 0.;
    let mut old_area = 0.;
    for i in first..first + 3 {
        let old = &result.paths[i];
        if hash(old, b)? != accounting.allocations[i].path_sha256.as_str() {
            return Err(p::error(
                "solid_material_allocation",
                "Branch parent path changed",
            ));
        }
        old_volume += old.desired_volume_mm3;
        old_area += accounting.allocations[i]
            .ownership
            .as_ref()
            .ok_or_else(|| p::error("solid_material_allocation", "Branch ownership missing"))?
            .area_mm2;
    }
    let mut new_volume = 0.;
    let mut new_area = 0.;
    for (child, path) in plan.children.iter().zip(&paths) {
        if path.points.len() != 2
            || path.bead.width_mm != child.width_mm
            || path.bead.height_mm != height
            || path.object_id != result.object_id
            || path.points[0].0[2] != q.mm(result.slab.top)
            || path.points[1].0[2] != q.mm(result.slab.top)
            || path.points[0].0[u]
                != q.mm(if u == 0 {
                    child.span[0].x
                } else {
                    child.span[0].y
                })
            || path.points[1].0[u]
                != q.mm(if u == 0 {
                    child.span[1].x
                } else {
                    child.span[1].y
                })
            || path.points[0].0[v]
                != q.mm(if v == 0 {
                    child.span[0].x
                } else {
                    child.span[0].y
                })
            || path.points[1].0[v]
                != q.mm(if v == 0 {
                    child.span[1].x
                } else {
                    child.span[1].y
                })
        {
            return Err(p::error(
                "solid_material_allocation",
                "Branch emitted path differs from plan",
            ));
        }
        new_volume += path.desired_volume_mm3;
        new_area += child.area_mm2;
        match check_row_construction_containment(path, &coverage, &result.policy, b) {
            Ok(()) => {}
            Err(e)
                if e.code == "fill_construction_containment" || e.code == "numeric_uncertainty" =>
            {
                // A trial sweep may lack its inward construction footprint.
                // Keep the prior complete product; resource/deadline failures
                // still propagate through the unchanged WorkBudget.
                return Ok(false);
            }
            Err(e) => return Err(e),
        }
    }
    let volume_scale = old_volume.abs().max(new_volume.abs()).max(1.);
    let area_scale = old_area.abs().max(new_area.abs()).max(1.);
    if (new_volume - old_volume).abs() > 256. * f64::EPSILON * volume_scale
        || (new_area - old_area).abs() > 256. * f64::EPSILON * area_scale
        || (accounting.row_allocated_area_mm2 + new_area - old_area - accounting.row_core_area_mm2)
            .abs()
            > accounting.row_partition_rounding_area_bound_mm2
                + 256. * f64::EPSILON * accounting.row_core_area_mm2.abs().max(1.)
        || (accounting.ownership_after_construction_volume_difference_mm3 + new_volume - old_volume)
            .abs()
            > accounting.ownership_numeric_volume_bound_mm3
    {
        return Ok(false);
    }
    let old_missing = result
        .target
        .boolean(
            &result.coverage,
            BooleanOp::Difference,
            &result.policy.accuracy,
            b,
        )?
        .polygons;
    let new_missing = result
        .target
        .boolean(&coverage, BooleanOp::Difference, &result.policy.accuracy, b)?
        .polygons;
    if !domain::subset(&new_missing, &old_missing, b)?
        || domain::subset(&old_missing, &new_missing, b)?
    {
        return Ok(false);
    }
    let beyond_allowance = coverage
        .boolean(allowance, BooleanOp::Difference, &result.policy.accuracy, b)?
        .polygons;
    if !beyond_allowance.regions.is_empty() {
        return Ok(false);
    }
    let beyond_target = coverage
        .boolean(
            &result.target,
            BooleanOp::Difference,
            &result.policy.accuracy,
            b,
        )?
        .polygons;
    if !beyond_target.regions.is_empty()
        && domain::measure_overlap(&beyond_target, &result.target, &result.policy, b)?
            .maximum_distance_upper_bound_mm
            > result.policy.wall_overlap_mm
    {
        return Ok(false);
    }
    let added = coverage
        .boolean(
            &result.coverage,
            BooleanOp::Difference,
            &result.policy.accuracy,
            b,
        )?
        .polygons;
    let object_role = match input.section.object.role {
        m::ObjectRole::FinishedModel => d::ObjectRole::FinishedModel,
        m::ObjectRole::SacrificialPin => d::ObjectRole::SacrificialPin,
    };
    for feature in features
        .features
        .iter()
        .filter(|f| f.object_id == result.object_id)
    {
        if !matches!(&feature.rule, d::CoverageRule::Empty { forbidden_roles } if forbidden_roles.contains(&object_role))
            || q.mm(result.slab.top) <= feature.bounds.min.0[2]
            || q.mm(result.slab.bottom) >= feature.bounds.max.0[2]
        {
            continue;
        }
        let lo = feature.bounds.min.0;
        let hi = feature.bounds.max.0;
        reserve::<p::Ring>(1, b)?;
        reserve::<p::Point>(4, b)?;
        let opening = PolygonSet::from_rings(
            vec![p::Ring {
                points: vec![
                    q.point([lo[0], lo[1]])?,
                    q.point([hi[0], lo[1]])?,
                    q.point([hi[0], hi[1]])?,
                    q.point([lo[0], hi[1]])?,
                ],
            }],
            &result.policy.accuracy,
            b,
        )?;
        if !added
            .boolean(
                &opening,
                BooleanOp::Intersection,
                &result.policy.accuracy,
                b,
            )?
            .polygons
            .regions
            .is_empty()
        {
            return Ok(false);
        }
    }
    reserve::<d::NativePath>(4, b)?;
    reserve::<GeneralPathAllocation>(4, b)?;
    reserve::<GeneralPathAllocation>(7, b)?;
    for child in &plan.children {
        b.charge(child.cell_sha256.capacity() as u64, 0)?;
    }
    let mut replacements = Vec::with_capacity(7);
    for (child, path) in plan.children.iter().zip(&paths) {
        replacements.push(GeneralPathAllocation {
            path_index: 0,
            path_sha256: hash(path, b)?,
            intended_volume_mm3: path.desired_volume_mm3,
            kind: GeneralPathKind::ClippedRow {
                row_tick: if v == 0 {
                    child.span[0].x
                } else {
                    child.span[0].y
                },
            },
            nominal_footprint_area_mm2: None,
            funding: vec![],
            ownership: Some(GeneralRowOwnership {
                cell_sha256: child.cell_sha256.clone(),
                core_region_index: child.core_region_index,
                bounds_ticks: child.bounds_ticks,
                band_bounds_ticks: child.band_bounds_ticks,
                area_mm2: child.area_mm2,
                flow_spacing_mm: child.width_mm - height * (1. - std::f64::consts::PI / 4.),
                translated_from_span_ticks: None,
                extended_core_span_ticks: None,
            }),
        });
    }
    result
        .paths
        .try_reserve(4)
        .map_err(|e| p::error("resource_budget", e.to_string()))?;
    result
        .general_solid
        .as_mut()
        .unwrap()
        .allocations
        .try_reserve(4)
        .map_err(|e| p::error("resource_budget", e.to_string()))?;
    result.paths.splice(first..first + 3, paths);
    let accounting = result.general_solid.as_mut().unwrap();
    accounting
        .allocations
        .splice(first..first + 3, replacements);
    for (i, allocation) in accounting.allocations.iter_mut().enumerate() {
        allocation.path_index = i;
    }
    accounting.row_allocated_area_mm2 += new_area - old_area;
    accounting.row_intended_volume_mm3 += new_volume - old_volume;
    accounting.intended_volume_mm3 += new_volume - old_volume;
    accounting.intended_minus_target_area_height_mm3 =
        accounting.intended_volume_mm3 - accounting.target_area_height_mm3;
    accounting.ownership_volume_difference_mm3 =
        accounting.intended_volume_mm3 - accounting.ownership_envelope_area_mm2 * height;
    accounting.ownership_after_construction_volume_difference_mm3 =
        accounting.ownership_volume_difference_mm3 + accounting.corner_construction_area_height_mm3;
    accounting.spacing_adjustment_factor = accounting
        .allocations
        .iter()
        .filter_map(|a| {
            a.ownership
                .as_ref()
                .map(|o| o.flow_spacing_mm / accounting.nominal_flow_spacing_mm)
        })
        .fold(1., f64::max);
    result.volumes.desired_mm3 = Some(old_desired + new_volume - old_volume);
    result.clipping_error_bound_mm = result
        .clipping_error_bound_mm
        .max(plan.required_centerline_error_mm);
    result.centerline_error_bound_mm = construction.inherited_centerline_error_mm;
    result.coverage = coverage;
    result.sweep_construction = Some(construction);
    Ok(true)
}

// Preserve the original positional tube bound verbatim for each construction.
// The separately reported corner-area term is never part of this uncertainty.
fn ownership_numeric_bound(
    envelope: &PolygonSet,
    core: &PolygonSet,
    center: &PolygonSet,
    height: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<f64> {
    let perimeter = charged_perimeter(envelope, b)?
        + charged_perimeter(core, b)?
        + charged_perimeter(center, b)?;
    let uncertainty = envelope
        .boundary_error_bound_mm
        .max(core.boundary_error_bound_mm)
        .max(center.boundary_error_bound_mm)
        + policy.accuracy.quantum_mm;
    let mut edges = 0u64;
    for domain in [envelope, core, center] {
        for ring in domain.rings() {
            b.charge(0, ring.points.len() as u64)?;
            edges = edges
                .checked_add(ring.points.len() as u64)
                .ok_or_else(|| p::error("resource_budget", "Ownership edge count overflow"))?;
        }
    }
    // Union of segment tubes, including every component and hole ring.
    let bound = (2. * perimeter * uncertainty
        + std::f64::consts::PI * edges as f64 * uncertainty * uncertainty)
        * height;
    if !bound.is_finite() {
        return Err(p::error(
            "numeric_overflow",
            "Ownership uncertainty is nonfinite",
        ));
    }
    Ok(bound)
}

struct CornerConstructionBalance {
    area_difference_mm2: f64,
    additional_contour_volume_mm3: f64,
    base_volume_difference_mm3: f64,
    base_numeric_volume_bound_mm3: f64,
    base_inside_allowance: bool,
}
impl CornerConstructionBalance {
    fn base_resolved(&self) -> bool {
        self.base_inside_allowance
            && self.base_volume_difference_mm3.abs() <= self.base_numeric_volume_bound_mm3
    }
}

/// Replay the named BASE construction independently. Actual expanded ownership
/// minus actual core area minus spacing*ACTUAL contour length is a signed
/// construction discrepancy, not numerical error or permission to omit material.
/// The old base allocation BALANCE must still pass; its failure cannot be
/// canceled by subtracting the discrepancy. Base containment uses the CURRENT
/// admitted allowance, while the final unchanged overlap check stays authoritative.
fn corner_construction_balance(
    target: &PolygonSet,
    allowance: &PolygonSet,
    inset: f64,
    base_rule: &CenterRule,
    core: &PolygonSet,
    envelope: &PolygonSet,
    boundary: &[d::NativePath],
    row_volume: f64,
    spacing: f64,
    height: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<CornerConstructionBalance> {
    b.temporary(|b| {
        let mut records = Vec::new();
        let base = domain::domain(
            target,
            allowance,
            inset,
            base_rule,
            0.,
            &policy.accuracy,
            &mut records,
            b,
        )?;
        let base_envelope = ownership_envelope(&base, spacing, policy, &mut records, b)?;
        let mut actual_length = 0.;
        let mut actual_compensation = 0.;
        for path in boundary {
            for pair in path.points.windows(2) {
                b.charge(0, 1)?;
                compensated_add(
                    &mut actual_length,
                    &mut actual_compensation,
                    (pair[1].0[0] - pair[0].0[0]).hypot(pair[1].0[1] - pair[0].0[1]),
                );
            }
        }
        // Convert endpoints separately exactly as append_path does. Integer
        // delta*quantum can differ by a representational ULP at translated XY.
        let q = Quantizer::new(&policy.accuracy)?;
        let mut base_length = 0.;
        let mut base_compensation = 0.;
        for ring in base.rings() {
            for (a, z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
                b.charge(0, 1)?;
                compensated_add(
                    &mut base_length,
                    &mut base_compensation,
                    (q.mm(z.x) - q.mm(a.x)).hypot(q.mm(z.y) - q.mm(a.y)),
                );
            }
        }
        let result = CornerConstructionBalance {
            area_difference_mm2: charged_area(envelope, &policy.accuracy, b)?
                - charged_area(core, &policy.accuracy, b)?
                - spacing * actual_length,
            additional_contour_volume_mm3: (actual_length - base_length) * spacing * height,
            base_volume_difference_mm3: base_length * spacing * height + row_volume
                - charged_area(&base_envelope, &policy.accuracy, b)? * height,
            base_numeric_volume_bound_mm3: ownership_numeric_bound(
                &base_envelope,
                core,
                &base,
                height,
                policy,
                b,
            )?,
            base_inside_allowance: domain::subset(&base_envelope, allowance, b)?,
        };
        if [
            actual_length,
            base_length,
            result.area_difference_mm2,
            result.additional_contour_volume_mm3,
            result.base_volume_difference_mm3,
        ]
        .iter()
        .any(|v| !v.is_finite())
        {
            return Err(p::error(
                "numeric_overflow",
                "Corner construction accounting is nonfinite",
            ));
        }
        // Only scalars escape. Polygon/topology temporaries are released;
        // their work, peak memory and cancellation checks remain charged.
        Ok((result, 0))
    })
}

/// The SAME bounded nominal path sweep used by the final checker, evaluated
/// before row selection for the already generated fixed-width contour paths.
/// This is construction input only; final coverage is regenerated from every
/// actual emitted path, so no precomputed remainder can certify the output.
fn boundary_coverage_for_rows(
    boundary: &[d::NativePath],
    inherited_error: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    b.temporary(|b| {
        let construction = path_sweep_construction(inherited_error, boundary, policy, b)?;
        let mut accuracy = policy.accuracy.clone();
        accuracy.max_boundary_error_mm = construction.per_cohort_error_limit_mm;
        let wall_policy = walls::WallPolicy {
            width_mm: policy.width_mm,
            nozzle_diameter_mm: policy.nozzle_diameter_mm,
            count: 1,
            spacing_mm: policy.width_mm,
            order: walls::WallOrder::OuterFirst,
            join: p::OffsetJoin::Miter { limit: 2. },
            arc_tolerance_mm: construction.arc_tolerance_mm,
            max_boundary_deviation_mm: policy.accuracy.max_boundary_error_mm,
            boundary_sample_step_mm: policy.accuracy.quantum_mm,
            tool: policy.tool,
            accuracy,
        };
        let (coverage, _) = walls::sweep_fixed_width(boundary, &wall_policy, inherited_error, b)
            .map_err(failure)?;
        let bytes = coverage.retained_bytes()?;
        Ok((coverage, bytes))
    })
}

/// Row placement must not chase material already covered by a real neighboring
/// row. This subtracts actual generated bead sweeps, never an ownership box or
/// a requested width. Ownership, funding and the final independent whole-path
/// sweep remain unchanged. "Generated" is construction order, not deposition
/// chronology or a foundation claim.
fn band_uncovered_by_generated_rows(
    required: &PolygonSet,
    lo: [i64; 2],
    hi: [i64; 2],
    generated: &[d::NativePath],
    inherited_error: f64,
    height: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    b.temporary(|b| {
        let mut remaining = box_intersection(required, lo, hi, &policy.accuracy, b)?;
        let q = Quantizer::new(&policy.accuracy)?;
        let (u, v) = if policy.axis == Axis::X {
            (0, 1)
        } else {
            (1, 0)
        };
        let loss = height * (1. - std::f64::consts::PI / 4.);
        let max_radius = (((policy.width_mm - loss) * MAX_SPACING_FACTOR + loss) / 2.).next_up();
        // Actual generated rows are appended by increasing disjoint band.
        // An outward bound on every allowed bead lets the reverse scan stop
        // before older rows; it does not trust a caller-supplied coverage flag.
        let reach = ((max_radius + inherited_error) / policy.accuracy.quantum_mm).ceil();
        if !reach.is_finite() || reach < 0. || reach > policy.accuracy.max_coordinate_ticks as f64 {
            return Err(p::error(
                "numeric_overflow",
                "Neighbor row sweep reach is invalid",
            ));
        }
        for path in generated.iter().rev() {
            b.charge(0, 1)?;
            if path.points.len() != 2 {
                return Err(p::error(
                    "fill_geometry",
                    "Generated row is not one funded segment",
                ));
            }
            let row = q.tick(path.points[0].0[v])?;
            if path.points[1].0[v] != path.points[0].0[v] {
                return Err(p::error(
                    "fill_geometry",
                    "Generated row changed its declared axis",
                ));
            }
            if row as i128 + (reach as i128) < lo[v] as i128 {
                break;
            }
            let radius = path.bead.width_mm / 2.;
            if !radius.is_finite() || radius <= 0. || radius > max_radius {
                return Err(p::error(
                    "fill_geometry",
                    "Generated bead exceeds bound flow width",
                ));
            }
            let path_lo = path.points[0].0[u].min(path.points[1].0[u]);
            let path_hi = path.points[0].0[u].max(path.points[1].0[u]);
            if path_hi + radius + inherited_error < q.mm(lo[u])
                || path_lo - radius - inherited_error > q.mm(hi[u])
                || path.points[0].0[v] + radius + inherited_error < q.mm(lo[v])
            {
                continue;
            }
            // Preserve this actual row's width. Nominal contour width is not
            // a substitute for the funded variable-width row footprint.
            let mut sweep_policy = policy.clone();
            sweep_policy.width_mm = path.bead.width_mm;
            let covered = boundary_coverage_for_rows(
                std::slice::from_ref(path),
                inherited_error,
                &sweep_policy,
                b,
            )?;
            remaining = remaining
                .boolean(&covered, BooleanOp::Difference, &policy.accuracy, b)?
                .polygons;
        }
        let bytes = remaining.retained_bytes()?;
        Ok((remaining, bytes))
    })
}

/// Restrict only the construction objective to this actual row's transverse
/// reach. Along-axis ownership bounds are unchanged. Callers already checked
/// that the funded bead reaches both edges of its own band; only a preceding
/// extension can be removed. Source, ownership and final residuals stay whole.
fn candidate_row_requirement(
    required: &PolygonSet,
    mut lo: [i64; 2],
    hi: [i64; 2],
    row: i64,
    width: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    b.temporary(|b| {
        let q = Quantizer::new(&policy.accuracy)?;
        let radius = width / 2.;
        if !radius.is_finite() || radius <= 0. {
            return Err(p::error(
                "fill_geometry",
                "Candidate row needs a positive funded width",
            ));
        }
        // Round inward using the declared grid's millimetre conversion, also
        // used by the caller's own-band reach check. A nearest tick followed
        // by a downward correction avoids reciprocal rounding dropping an
        // exactly reachable own-band edge. No uncertainty widens this reach.
        let mut reach = q.tick(radius)?;
        if q.mm(reach) > radius {
            reach -= 1;
        }
        let v = if policy.axis == Axis::X { 1 } else { 0 };
        lo[v] = lo[v].max(row.checked_sub(reach).ok_or_else(|| {
            p::error("numeric_overflow", "Candidate row reach exceeds grid range")
        })?);
        if lo[v] >= hi[v] {
            return Err(p::error(
                "fill_geometry",
                "Candidate row does not reach its ownership band",
            ));
        }
        let required = box_intersection(required, lo, hi, &policy.accuracy, b)?;
        let retained = required.retained_bytes()?;
        Ok((required, retained))
    })
}

/// Most rows that fit without reducing the nominal flow spacing. The original
/// source-spacing-capped fallback remains when an interval admits no such count;
/// its actual cell/flow/coverage checks still decide whether it is useful.
fn general_band_count(extent: f64, nominal_spacing: f64, max_pitch: f64) -> f64 {
    (extent / nominal_spacing)
        .floor()
        .max((extent / max_pitch).ceil())
        .max(1.)
}

/// Sweep one row through the actual cardinal polygon capsule implementation.
/// Only geometry enters this ephemeral path; it is never emitted as a native
/// product, and none of its empty identity fields supplies acceptance evidence.
fn row_footprint(
    span: [p::Point; 2],
    width: f64,
    height: f64,
    inherited_error: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    b.temporary(|b| {
        let q = Quantizer::new(&policy.accuracy)?;
        reserve::<d::PointMm>(2, b)?;
        reserve::<Vec<d::FeatureMembership>>(1, b)?;
        let points: Vec<_> = span
            .into_iter()
            .map(|p| d::PointMm([q.mm(p.x), q.mm(p.y), height]))
            .collect();
        let length = (points[1].0[0] - points[0].0[0]).hypot(points[1].0[1] - points[0].0[1]);
        let path = d::NativePath {
            id: String::new(),
            object_id: String::new(),
            material_id: String::new(),
            tool: policy.tool,
            role: d::ExtrusionRole::Model,
            stratum: d::Stratum {
                id: String::new(),
                top_z_mm: height,
                height_mm: height,
            },
            points,
            bead: d::DesiredBead {
                width_mm: width,
                height_mm: height,
                cross_section: d::CrossSection::RoundedRectangle,
            },
            desired_volume_mm3: length
                * height
                * (width - height * (1. - std::f64::consts::PI / 4.)),
            memberships: vec![Vec::new()],
        };
        let mut actual_policy = policy.clone();
        actual_policy.width_mm = width;
        let footprint = boundary_coverage_for_rows(&[path], inherited_error, &actual_policy, b)?;
        let bytes = footprint.retained_bytes()?;
        Ok((footprint, bytes))
    })
}

/// A deterministic, inward construction operand, never an emitted bead. Leave
/// the ORIGINAL numeric ceiling inside the nominal radius, then one integer
/// tick for the proxy kernel's vertex rounding (q/sqrt(2) < q). Radius rounding
/// is handled before sweeping: the proxy radius must round-trip exactly.
///
/// This margin is NOT a theorem about normalized unions. Validate every proxy
/// vertex against the exact inner grid capsule, and check the selected proxy
/// against the actual final audit union in measure_multiplicity. Neither error
/// metadata nor a successful single-row sweep can replace that final check.
fn row_construction_footprint(
    span: [p::Point; 2],
    width: f64,
    height: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    b.temporary(|b| {
        let q = Quantizer::new(&policy.accuracy)?;
        if span[0] == span[1] || (span[0].x != span[1].x && span[0].y != span[1].y) {
            return Err(p::error("fill_geometry", "Construction needs an axial row"));
        }
        for point in span {
            b.charge(0, 1)?;
            q.check_point(point)?;
            if q.point([q.mm(point.x), q.mm(point.y)])? != point {
                return Err(p::error(
                    "numeric_uncertainty",
                    "Row endpoint does not round-trip",
                ));
            }
        }
        let inner_mm = (width / 2. - policy.accuracy.max_boundary_error_mm).next_down();
        let mut inner = q.tick(inner_mm)?;
        if q.mm(inner).next_up() > inner_mm {
            inner -= 1;
        }
        if inner <= 1 {
            return Err(p::error(
                "numeric_uncertainty",
                "No inward row construction radius",
            ));
        }
        let proxy_width = 2. * q.mm(inner - 1);
        if q.tick(proxy_width / 2.)? != inner - 1 {
            return Err(p::error(
                "numeric_uncertainty",
                "Construction radius does not round-trip",
            ));
        }
        // Zero here describes this synthetic grid operand only. It makes its
        // kernel independent of later inherited-error/cohort changes. The real
        // emitted row and final sweep retain ALL their original uncertainty.
        let footprint = row_footprint(span, proxy_width, height, 0., policy, b)?;
        let radius2 = i128::from(inner) * i128::from(inner);
        for ring in footprint.rings() {
            for point in &ring.points {
                b.charge(0, 1)?;
                let nearest_x = point
                    .x
                    .clamp(span[0].x.min(span[1].x), span[0].x.max(span[1].x));
                let nearest_y = point
                    .y
                    .clamp(span[0].y.min(span[1].y), span[0].y.max(span[1].y));
                let dx = i128::from(point.x) - i128::from(nearest_x);
                let dy = i128::from(point.y) - i128::from(nearest_y);
                if dx * dx + dy * dy > radius2 {
                    return Err(p::error(
                        "numeric_uncertainty",
                        "Construction escaped its inner capsule",
                    ));
                }
            }
        }
        let bytes = footprint.retained_bytes()?;
        Ok((footprint, bytes))
    })
}

/// Check the whole selected construction polygon, including any excluded audit
/// holes, against the successfully normalized FINAL union. Exact grid edge and
/// winding predicates introduce no additional Boolean/rounding allowance.
fn check_row_construction_containment(
    path: &d::NativePath,
    audit: &PolygonSet,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<()> {
    b.temporary(|b| {
        if path.points.len() != 2 || audit.quantum_mm != policy.accuracy.quantum_mm {
            return Err(p::error(
                "fill_geometry",
                "Row containment needs one segment on the audit grid",
            ));
        }
        let q = Quantizer::new(&policy.accuracy)?;
        let mut span = [p::Point { x: 0, y: 0 }; 2];
        for (point, native) in span.iter_mut().zip(&path.points) {
            b.charge(0, 1)?;
            *point = q.point([native.0[0], native.0[1]])?;
            if [q.mm(point.x), q.mm(point.y)] != [native.0[0], native.0[1]] {
                return Err(p::error(
                    "numeric_uncertainty",
                    "Emitted row is not on its construction grid",
                ));
            }
        }
        let footprint =
            row_construction_footprint(span, path.bead.width_mm, path.bead.height_mm, policy, b)?;
        if !domain::subset(&footprint, audit, b)? {
            b.charge(256, 1)?;
            return Err(p::error(
                "fill_construction_containment",
                format!(
                    "Final sweep does not contain the funded row construction at [{:e}, {:e}] mm.",
                    path.points[0].0[0], path.points[0].0[1]
                ),
            ));
        }
        Ok(((), 0))
    })
}

#[cfg(test)]
pub(super) fn diagnostic_check_row_construction_containment(
    path: &d::NativePath,
    audit: &PolygonSet,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<()> {
    check_row_construction_containment(path, audit, policy, b)
}

/// Exact integer translations that contain the ENTIRE required polygon in
/// one convex construction footprint. Every half-plane must contain every
/// required vertex, including disconnected pieces/holes. The selected inward
/// footprint is separately checked against the final emitted audit geometry.
fn swept_covering_shifts(
    required: &PolygonSet,
    footprint: &PolygonSet,
    axis: Axis,
    shifts: [i64; 2],
    b: &mut WorkBudget,
) -> p::Result<Option<[i64; 2]>> {
    let (bounds, transverse) = swept_shift_constraints(required, footprint, axis, shifts, b)?;
    Ok((transverse && bounds[0] <= bounds[1]).then(|| [bounds[0] as i64, bounds[1] as i64]))
}

/// Keep the opposing integer half-plane requirements even when they conflict.
/// Infeasibility of a complete PROXY cover is not a reason to stop comparing
/// bounded translations: an actual audit can cover more than the inward proxy.
fn swept_shift_constraints(
    required: &PolygonSet,
    footprint: &PolygonSet,
    axis: Axis,
    shifts: [i64; 2],
    b: &mut WorkBudget,
) -> p::Result<([i128; 2], bool)> {
    b.checkpoint()?;
    if shifts[0] > shifts[1] {
        return Ok(([shifts[0] as i128, shifts[1] as i128], false));
    }
    if footprint.regions.len() != 1 || !footprint.regions[0].holes.is_empty() {
        return Err(p::error(
            "fill_geometry",
            "A funded row needs one convex sweep",
        ));
    }
    let points = &footprint.regions[0].outer.points;
    if points.len() < 3 {
        return Err(p::error("fill_geometry", "Funded sweep has no area"));
    }
    let (mut lower, mut upper) = (shifts[0] as i128, shifts[1] as i128);
    let mut transverse = true;
    for i in 0..points.len() {
        b.charge(0, 1)?;
        let (a, z, next) = (
            points[i],
            points[(i + 1) % points.len()],
            points[(i + 2) % points.len()],
        );
        let (dx, dy) = (z.x as i128 - a.x as i128, z.y as i128 - a.y as i128);
        if dx * (next.y as i128 - z.y as i128) - dy * (next.x as i128 - z.x as i128) < 0 {
            return Err(p::error("fill_geometry", "Funded sweep is not convex"));
        }
        let slope = if axis == Axis::X { dy } else { -dx };
        for ring in required.rings() {
            for point in &ring.points {
                b.charge(0, 1)?;
                let cross =
                    dx * (point.y as i128 - a.y as i128) - dy * (point.x as i128 - a.x as i128);
                // cross + slope * shift >= 0; all products fit i128 on
                // the validated bounded grid. Signed division rounds inward.
                if slope > 0 {
                    lower = lower.max(-cross.div_euclid(slope));
                } else if slope < 0 {
                    upper = upper.min(cross.div_euclid(-slope));
                } else if cross < 0 {
                    transverse = false;
                }
            }
        }
    }
    Ok(([lower, upper], transverse))
}

/// Score unchanged whole obligations, with own-band residual first. Integer
/// translation is exact for the shared sweep's convex hull of translated
/// cardinal kernels. The final output is still regenerated independently.
fn swept_row_score(
    required: &PolygonSet,
    own_bounds: [[i64; 2]; 2],
    footprint: &PolygonSet,
    shift: i64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<(f64, f64)> {
    b.temporary(|b| {
        b.charge(footprint.retained_bytes()?, 0)?;
        let mut shifted = footprint.clone();
        let q = Quantizer::new(&policy.accuracy)?;
        for region in &mut shifted.regions {
            for point in &mut region.outer.points {
                b.charge(0, 1)?;
                let coordinate = if policy.axis == Axis::X {
                    &mut point.x
                } else {
                    &mut point.y
                };
                *coordinate = coordinate.checked_add(shift).ok_or_else(|| {
                    p::error("numeric_overflow", "Funded sweep translation overflow")
                })?;
                q.check_point(*point)?;
            }
        }
        let missing = required
            .boolean(&shifted, BooleanOp::Difference, &policy.accuracy, b)?
            .polygons;
        let own_missing =
            box_intersection(&missing, own_bounds[0], own_bounds[1], &policy.accuracy, b)?;
        let score = (
            charged_area(&own_missing, &policy.accuracy, b)?,
            charged_area(&missing, &policy.accuracy, b)?,
        );
        Ok((score, 0))
    })
}

/// A length change has no core-clipped original placement. Search only the
/// containing center interval and shifts that still contain the full core
/// chord, then independently admit every candidate's actual capsule.
fn funded_extended_band_placement(
    required: &PolygonSet,
    core_span: [p::Point; 2],
    center_span: [p::Point; 2],
    own_bounds: [[i64; 2]; 2],
    center: &PolygonSet,
    allowance: &PolygonSet,
    funded: i64,
    width: f64,
    height: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<Option<([p::Point; 2], (f64, f64), Option<[p::Point; 2]>)>> {
    b.temporary(|b| {
        let u = if policy.axis == Axis::X { 0 } else { 1 };
        let along = |point: p::Point| if u == 0 { point.x } else { point.y };
        let base = along(center_span[0]);
        let end = along(center_span[1]);
        let core_lo = along(core_span[0]);
        let core_hi = along(core_span[1]);
        let shifts = [(core_hi - funded - base).max(0),
            (core_lo - base).min(end - base - funded)];
        if funded <= core_hi - core_lo || shifts[0] > shifts[1] {
            return Ok((None, 0));
        }
        let own = box_intersection(required, own_bounds[0], own_bounds[1], &policy.accuracy, b)?;
        let scored = funded_span_placement_with_shifts(
            &own, center_span, funded, width, policy.axis, &[],
            policy.accuracy.quantum_mm, shifts, b,
        )?.0;
        let placed = |shift: i64| {
            let mut span = center_span;
            if u == 0 {
                span[0].x = base + shift;
                span[1].x = base + shift + funded;
            } else {
                span[0].y = base + shift;
                span[1].y = base + shift + funded;
            }
            span
        };
        let mut best = None;
        for (i, candidate) in [scored, placed(shifts[0]), placed(shifts[1])]
            .into_iter().enumerate()
        {
            b.charge(0, 1)?;
            if (i > 0 && candidate == scored) || (i == 2 && shifts[0] == shifts[1]) {
                continue;
            }
            if along(candidate[0]) > core_lo || along(candidate[1]) < core_hi
                || !endpoints_in_open_center(candidate, center, b)?
                || !domain::admits_span(candidate, allowance, width / 2., &policy.accuracy, b)?
            {
                continue;
            }
            let footprint = row_construction_footprint(candidate, width, height, policy, b)?;
            let score = swept_row_score(required, own_bounds, &footprint, 0, policy, b)?;
            if best.map_or(true, |(_, prior)| score < prior) {
                best = Some((candidate, score));
            }
        }
        Ok((best.map(|(span, score)| (span, score, None)), 0))
    })
}

/// Find the one actual open-center interval that contains a short core chord.
/// The row stays inside its original along-axis ownership partition; a hole,
/// missing center interval, or insufficient length rejects the candidate.
fn containing_center_cell_span(
    center: &PolygonSet,
    core_span: [p::Point; 2],
    cell_bounds: [[i64; 2]; 2],
    funded: i64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<Option<[p::Point; 2]>> {
    b.temporary(|b| {
        let (u, row) = if policy.axis == Axis::X {
            (0, core_span[0].y)
        } else {
            (1, core_span[0].x)
        };
        let along = |point: p::Point| if u == 0 { point.x } else { point.y };
        let pitch = policy
            .accuracy
            .max_coordinate_ticks
            .checked_mul(2)
            .and_then(|ticks| ticks.checked_add(1))
            .ok_or_else(|| p::error("numeric_overflow", "Center row clipping pitch overflow"))?;
        let clipped = clip::rows(center, policy.axis, pitch, row, b)?;
        for mut span in clipped.spans {
            b.charge(0, 1)?;
            if along(span[0]) > along(core_span[0])
                || along(span[1]) < along(core_span[1])
            {
                continue;
            }
            let mut lo = along(span[0]).max(cell_bounds[0][u]);
            let mut hi = along(span[1]).min(cell_bounds[1][u]);
            if lo > along(core_span[0])
                || hi < along(core_span[1])
                || hi - lo < funded
            {
                continue;
            }
            if u == 0 {
                span[0].x = lo;
                span[1].x = hi;
            } else {
                span[0].y = lo;
                span[1].y = hi;
            }
            if point_on_center_boundary(span[0], center, b)? {
                lo += 1;
            }
            if point_on_center_boundary(span[1], center, b)? {
                hi -= 1;
            }
            if lo > along(core_span[0])
                || hi < along(core_span[1])
                || hi - lo < funded
            {
                continue;
            }
            if u == 0 {
                span[0].x = lo;
                span[1].x = hi;
            } else {
                span[0].y = lo;
                span[1].y = hi;
            }
            return Ok((Some(span), 0));
        }
        Ok((None, 0))
    })
}

/// Earlier-band work can improve only within a placement that preserves the
/// current band's construction coverage. When complete proxy coverage is
/// infeasible, compare the nominal choices and opposing polygon constraints;
/// inward polygon residuals decide between them. Funding and emission stay fixed.
fn funded_swept_band_placement(
    required: &PolygonSet,
    core_span: [p::Point; 2],
    own_bounds: [[i64; 2]; 2],
    center: &PolygonSet,
    allowance: &PolygonSet,
    funded: i64,
    width: f64,
    height: f64,
    _inherited_error: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<([p::Point; 2], (f64, f64), Option<[p::Point; 2]>)> {
    b.temporary(|b| {
        let own = box_intersection(required, own_bounds[0], own_bounds[1], &policy.accuracy, b)?;
        let (u, row) = if policy.axis == Axis::X {
            (0, core_span[0].y)
        } else {
            (1, core_span[0].x)
        };
        let along = |p: p::Point| if u == 0 { p.x } else { p.y };
        let origin = along(core_span[0]);
        let placed = |shift: i64| {
            let mut span = core_span;
            if u == 0 {
                span[0].x = origin + shift;
                span[1].x = origin + shift + funded;
            } else {
                span[0].y = origin + shift;
                span[1].y = origin + shift + funded;
            }
            span
        };
        let original = funded_span_placement(
            &own,
            core_span,
            funded,
            width,
            policy.axis,
            &[],
            policy.accuracy.quantum_mm,
            b,
        )?;
        let footprint = row_construction_footprint(placed(0), width, height, policy, b)?;
        let score = |span: [p::Point; 2], b: &mut WorkBudget| {
            swept_row_score(
                required,
                own_bounds,
                &footprint,
                along(span[0]) - origin,
                policy,
                b,
            )
        };
        let mut best = (original.0, score(original.0, b)?, None);
        if best.1 == (0., 0.) {
            return Ok((best, 0));
        }
        let mut lo = own_bounds[0];
        for ring in required.rings() {
            for point in &ring.points {
                b.charge(0, 1)?;
                lo[1 - u] = lo[1 - u].min(if u == 0 { point.y } else { point.x });
            }
        }
        let reachable =
            candidate_row_requirement(required, lo, own_bounds[1], row, width, policy, b)?;
        for objective in [&own, &reachable] {
            let proposal = funded_center_placement(
                objective, core_span, own_bounds, center, allowance, funded, width, policy, b,
            )?;
            let candidate_score = score(proposal.0, b)?;
            if candidate_score < best.1 {
                best = (proposal.0, candidate_score, proposal.2);
            }
        }
        let mut domains = [None, None];
        domains[0] = Some((core_span, [0, along(core_span[1]) - origin - funded], false));
        let pitch = policy
            .accuracy
            .max_coordinate_ticks
            .checked_mul(2)
            .and_then(|v| v.checked_add(1))
            .ok_or_else(|| p::error("numeric_overflow", "Center row clipping pitch overflow"))?;
        let clipped = clip::rows(center, policy.axis, pitch, row, b)?;
        for mut span in clipped.spans {
            if along(span[0]) > origin || along(span[1]) < along(core_span[1]) {
                continue;
            }
            let lo = along(span[0]).max(own_bounds[0][u]);
            let hi = along(span[1]).min(own_bounds[1][u]);
            if lo > origin || hi < along(core_span[1]) || hi - lo < funded {
                continue;
            }
            if u == 0 {
                span[0].x = lo;
                span[1].x = hi;
            } else {
                span[0].y = lo;
                span[1].y = hi;
            }
            let shifts = [
                lo - origin + i64::from(point_on_center_boundary(span[0], center, b)?),
                hi - origin - funded - i64::from(point_on_center_boundary(span[1], center, b)?),
            ];
            domains[1] = Some((span, shifts, true));
            break;
        }
        for (span, shifts, expanded) in domains.into_iter().flatten() {
            if shifts[0] > shifts[1] {
                continue;
            }
            let (bounds, transverse) =
                swept_shift_constraints(&own, &footprint, policy.axis, shifts, b)?;
            if !transverse || bounds[0] > bounds[1] {
                // At most four additional proposals, all within the SAME
                // admitted center interval and unchanged funded length/width.
                // Test both opposing requirements and the two nearest integer
                // compromises. Area scores decide; no global optimum or zero
                // proxy deficit is assumed for these nonconvex obligations.
                let clamp = |shift: i128| shift.clamp(shifts[0] as i128, shifts[1] as i128) as i64;
                let middle = bounds[0] + (bounds[1] - bounds[0]).div_euclid(2);
                let proposals = [
                    clamp(bounds[0]),
                    clamp(bounds[1]),
                    clamp(middle),
                    clamp(middle + 1),
                ];
                for (index, shift) in proposals.into_iter().enumerate() {
                    b.charge(0, 1)?;
                    if proposals[..index].contains(&shift) {
                        continue;
                    }
                    let candidate = placed(shift);
                    if expanded
                        && (!endpoints_in_open_center(candidate, center, b)?
                            || !domain::admits_span(
                                candidate,
                                allowance,
                                width / 2.,
                                &policy.accuracy,
                                b,
                            )?)
                    {
                        continue;
                    }
                    let candidate_score = score(candidate, b)?;
                    if candidate_score < best.1 {
                        best = (candidate, candidate_score, expanded.then_some(original.0));
                    }
                }
                continue;
            }
            let own_shifts = [bounds[0] as i64, bounds[1] as i64];
            let shift = if let Some(all) =
                swept_covering_shifts(&reachable, &footprint, policy.axis, own_shifts, b)?
            {
                (along(original.0[0]) - origin).clamp(all[0], all[1])
            } else {
                // Even a nominal minimax can help the earlier band, provided
                // its complete search interval preserves construction coverage.
                let offset = along(span[0]) - origin;
                offset
                    + minimax_row_shift(
                        &reachable,
                        span,
                        funded,
                        policy.axis,
                        [own_shifts[0] - offset, own_shifts[1] - offset],
                        b,
                    )?
            };
            let candidate = placed(shift);
            if expanded
                && (!endpoints_in_open_center(candidate, center, b)?
                    || !domain::admits_span(candidate, allowance, width / 2., &policy.accuracy, b)?)
            {
                continue;
            }
            let candidate_score = score(candidate, b)?;
            if candidate_score < best.1 {
                best = (candidate, candidate_score, expanded.then_some(original.0));
            }
        }
        Ok((best, 0))
    })
}

/// Ownership clipping determines how much material this row owns, not where
/// its fixed-length segment may be placed. First retain the old core-clipped
/// placement. If it leaves real required material, allow translation into the
/// actual contour band: ONE containing center interval, the same original
/// along-axis cell partition, and exact full-capsule allowance admission.
/// Length, width, row phase, ownership and source spacing bounds never change.
fn funded_center_placement(
    required: &PolygonSet,
    core_span: [p::Point; 2],
    cell_bounds: [[i64; 2]; 2],
    center: &PolygonSet,
    allowance: &PolygonSet,
    funded: i64,
    width: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<([p::Point; 2], f64, Option<[p::Point; 2]>)> {
    let original = funded_span_placement(
        required,
        core_span,
        funded,
        width,
        policy.axis,
        &[],
        policy.accuracy.quantum_mm,
        b,
    )?;
    if original.1 == 0. {
        return Ok((original.0, original.1, None));
    }
    b.temporary(|b| {
        let (u, row) = match policy.axis {
            Axis::X => (0, core_span[0].y),
            Axis::Y => (1, core_span[0].x),
        };
        let along = |p: p::Point| if u == 0 { p.x } else { p.y };
        // A pitch larger than the validated coordinate diameter produces only
        // this actual row, never another family of proposed deposition paths.
        let pitch = policy
            .accuracy
            .max_coordinate_ticks
            .checked_mul(2)
            .and_then(|v| v.checked_add(1))
            .ok_or_else(|| p::error("numeric_overflow", "Center row clipping pitch overflow"))?;
        let clipped = clip::rows(center, policy.axis, pitch, row, b)?;
        for mut span in clipped.spans {
            b.charge(0, 1)?;
            if along(span[0]) > along(core_span[0]) || along(span[1]) < along(core_span[1]) {
                continue;
            }
            let lo = along(span[0]).max(cell_bounds[0][u]);
            let hi = along(span[1]).min(cell_bounds[1][u]);
            if lo > along(core_span[0]) || hi < along(core_span[1]) || hi - lo < funded {
                continue;
            }
            match policy.axis {
                Axis::X => {
                    span[0].x = lo;
                    span[1].x = hi;
                }
                Axis::Y => {
                    span[0].y = lo;
                    span[1].y = hi;
                }
            }
            // Inward ceil/floor clipping may ALREADY put an endpoint in
            // the open center. Exclude exactly one existing grid tick only
            // when actual center-ring incidence proves boundary contact.
            let trim = hi - lo - funded;
            let shifts = [
                i64::from(point_on_center_boundary(span[0], center, b)?),
                trim - i64::from(point_on_center_boundary(span[1], center, b)?),
            ];
            if shifts[0] > shifts[1] {
                break;
            }
            let candidate = funded_span_placement_with_shifts(
                required,
                span,
                funded,
                width,
                policy.axis,
                &[],
                policy.accuracy.quantum_mm,
                shifts,
                b,
            )?;
            // Being in a center domain is insufficient for a variable-width
            // bead. Check its actual swept capsule, including caps and holes,
            // against the unchanged source/wall-backed allowance before use.
            if candidate.1 < original.1
                && endpoints_in_open_center(candidate.0, center, b)?
                && domain::admits_span(candidate.0, allowance, width / 2., &policy.accuracy, b)?
            {
                return Ok(((candidate.0, candidate.1, Some(original.0)), 0));
            }
            break;
        }
        // Failed/no containing interval is unresolved coverage, not invented
        // material or permission to cross a hole. Final full sweep still runs.
        Ok(((original.0, original.1, None), 0))
    })
}

/// Translation must never put a row endpoint on an emitted contour centreline.
/// This is exact open-set membership on the integer grid, not a new setback
/// distance or a use of numerical uncertainty to admit boundary contact.
pub(super) fn endpoints_in_open_center(
    span: [p::Point; 2],
    center: &PolygonSet,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    for point in span {
        if point_on_center_boundary(point, center, b)? {
            return Ok(false);
        }
        // Charge the independent winding query as well as exact edge checks.
        for ring in center.rings() {
            b.charge(0, ring.points.len() as u64)?;
        }
        if !center.contains_point(point) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
pub(super) fn diagnostic_endpoints_in_open_center(
    span: [p::Point; 2],
    center: &PolygonSet,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    endpoints_in_open_center(span, center, b)
}

fn point_on_center_boundary(
    point: p::Point,
    center: &PolygonSet,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    for ring in center.rings() {
        for (a, z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            b.charge(0, 1)?;
            let cross = (z.x as i128 - a.x as i128) * (point.y as i128 - a.y as i128)
                - (z.y as i128 - a.y as i128) * (point.x as i128 - a.x as i128);
            if cross == 0
                && (a.x.min(z.x)..=a.x.max(z.x)).contains(&point.x)
                && (a.y.min(z.y)..=a.y.max(z.y)).contains(&point.y)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Place the SAME funded line wholly within its actual clipped span. For a
/// contour-subtracted polygon, intersect every vertex's analytic start-position
/// interval, then minimize the nonzero score over the bounded integer shift
/// interval if no zero-deficit position exists. Combined-boundary analytic
/// cases keep their bounded scored candidates. Neither construction adds
/// length, narrows flow spacing or extends through a hole. The final sweep
/// audits the complete output independently of this nominal construction.
fn funded_span_placement(
    cell: &PolygonSet,
    span: [p::Point; 2],
    funded: i64,
    width: f64,
    axis: Axis,
    boundary: &[d::NativePath],
    quantum: f64,
    b: &mut WorkBudget,
) -> p::Result<([p::Point; 2], f64)> {
    let along = |p: p::Point| if axis == Axis::X { p.x } else { p.y };
    let trim = along(span[1])
        .checked_sub(along(span[0]))
        .and_then(|available| available.checked_sub(funded))
        .ok_or_else(|| p::error("numeric_overflow", "Funded row shift range overflow"))?;
    funded_span_placement_with_shifts(
        cell,
        span,
        funded,
        width,
        axis,
        boundary,
        quantum,
        [0, trim],
        b,
    )
}

// The shift interval restricts placement only: it never changes the original
// cell, span midpoint, funded length, width or volume. The caller handles an
// empty open interval by retaining the original row before reaching here.
fn funded_span_placement_with_shifts(
    cell: &PolygonSet,
    span: [p::Point; 2],
    funded: i64,
    width: f64,
    axis: Axis,
    boundary: &[d::NativePath],
    quantum: f64,
    shifts: [i64; 2],
    b: &mut WorkBudget,
) -> p::Result<([p::Point; 2], f64)> {
    let u = |p: p::Point| if axis == Axis::X { p.x } else { p.y };
    let available = u(span[1]) - u(span[0]);
    if funded < 1 || funded > available {
        return Err(p::error(
            "fill_volume_accounting",
            "Funded row length is outside its clipped span",
        ));
    }
    let trim = available - funded;
    if shifts[0] < 0 || shifts[0] > shifts[1] || shifts[1] > trim {
        return Err(p::error(
            "fill_volume_accounting",
            "Row placement shift interval is outside its funded span",
        ));
    }
    if boundary.is_empty() {
        let v = |p: p::Point| if axis == Axis::X { p.y } else { p.x };
        let radius = width / 2.;
        let (mut lower, mut upper) = (shifts[0] as f64, shifts[1] as f64);
        for ring in cell.rings() {
            for point in &ring.points {
                b.charge(0, 1)?;
                let dy = (v(*point) - v(span[0])).abs() as f64 * quantum;
                if dy > radius {
                    lower = f64::INFINITY;
                    break;
                }
                // At this vertex's transverse offset the capsule extends
                // sqrt(r^2-dy^2) beyond either end. Translate only the segment;
                // use integer-relative coordinates to avoid origin cancellation.
                let reach = ((radius - dy) * (radius + dy)).sqrt() / quantum;
                let x = (u(*point) - u(span[0])) as f64;
                lower = lower.max(x - reach - funded as f64);
                upper = upper.min(x + reach);
            }
        }
        let (lo, hi) = (lower.ceil(), upper.floor());
        if lo.is_finite() && hi.is_finite() && lo <= hi {
            let shift = (trim / 2).clamp(lo as i64, hi as i64);
            let mut candidate = span;
            match axis {
                Axis::X => {
                    candidate[0].x += shift;
                    candidate[1].x -= trim - shift;
                }
                Axis::Y => {
                    candidate[0].y += shift;
                    candidate[1].y -= trim - shift;
                }
            }
            // Re-evaluate the exact chosen integer endpoints; a floating
            // interval is never itself permission to claim zero deficit.
            let score = row_cell_deficit(cell, candidate, width, boundary, quantum, b)?;
            if score == 0. {
                return Ok((candidate, score));
            }
        }
        // An empty zero-deficit interval does not make the coarse five
        // endpoint fractions adequate. Minimize the actual worst vertex
        // distance over this SAME bounded integer translation interval.
        let shift = minimax_row_shift(cell, span, funded, axis, shifts, b)?;
        let mut candidate = span;
        match axis {
            Axis::X => {
                candidate[0].x += shift;
                candidate[1].x -= trim - shift;
            }
            Axis::Y => {
                candidate[0].y += shift;
                candidate[1].y -= trim - shift;
            }
        }
        return Ok((
            candidate,
            row_cell_deficit(cell, candidate, width, boundary, quantum, b)?,
        ));
    }
    let choices = [trim / 2, 0, trim, trim / 4, trim - trim / 4]
        .map(|shift| shift.clamp(shifts[0], shifts[1]));
    let mut best = span;
    let mut score = f64::INFINITY;
    for (i, start_trim) in choices.into_iter().enumerate() {
        b.charge(0, 1)?;
        if choices[..i].contains(&start_trim) {
            continue;
        }
        let mut candidate = span;
        match axis {
            Axis::X => {
                candidate[0].x += start_trim;
                candidate[1].x -= trim - start_trim;
            }
            Axis::Y => {
                candidate[0].y += start_trim;
                candidate[1].y -= trim - start_trim;
            }
        }
        let candidate_score = row_cell_deficit(cell, candidate, width, boundary, quantum, b)?;
        if candidate_score < score {
            best = candidate;
            score = candidate_score;
        }
        if score == 0. {
            break;
        }
    }
    Ok((best, score))
}

/// For fixed row phase and funded length, squared distance from a required
/// vertex to the translated segment is convex in its along-axis translation:
/// dy² + max(start-x, 0, x-start-length)². The maximum over ALL vertices is
/// convex too. Two adjacent-value searches find the left/right minimizers
/// within the admissible shift interval. Clamp the ORIGINAL span midpoint to
/// that plateau to preserve the deterministic centred preference. Each search
/// has logarithmically many charged evaluations.
/// No floating comparison, sample pitch, width/volume change or new tolerance
/// chooses the minimizer. Open-center/capsule admission and final sweep still
/// decide whether this nominal construction is usable.
fn minimax_row_shift(
    required: &PolygonSet,
    span: [p::Point; 2],
    funded: i64,
    axis: Axis,
    shifts: [i64; 2],
    b: &mut WorkBudget,
) -> p::Result<i64> {
    let uv = |p: p::Point| {
        if axis == Axis::X {
            (p.x as i128, p.y as i128)
        } else {
            (p.y as i128, p.x as i128)
        }
    };
    let (origin, row) = uv(span[0]);
    let available = uv(span[1]).0 - origin;
    if funded < 1 || funded as i128 > available {
        return Err(p::error(
            "fill_volume_accounting",
            "Minimax row needs a positive funded length within its original span",
        ));
    }
    let trim = available - funded as i128;
    if shifts[0] < 0 || shifts[0] > shifts[1] || shifts[1] as i128 > trim {
        return Err(p::error(
            "fill_volume_accounting",
            "Minimax shift interval is outside its funded span",
        ));
    }
    let mut lower = shifts[0] as i128;
    let mut upper = shifts[1] as i128;
    let objective = |shift: i128, b: &mut WorkBudget| -> p::Result<i128> {
        let start = origin + shift;
        let end = start + funded as i128;
        let mut worst = 0;
        for ring in required.rings() {
            for point in &ring.points {
                b.charge(0, 1)?;
                let (x, y) = uv(*point);
                let dx = (start - x).max(0).max(x - end);
                let dy = y - row;
                let squared = dx
                    .checked_mul(dx)
                    .and_then(|x2| dy.checked_mul(dy).and_then(|y2| x2.checked_add(y2)))
                    .ok_or_else(|| {
                        p::error("numeric_overflow", "Exact row-distance square overflow")
                    })?;
                worst = worst.max(squared);
            }
        }
        Ok(worst)
    };
    while lower < upper {
        b.charge(0, 1)?;
        let middle = lower + (upper - lower) / 2;
        if objective(middle, b)? <= objective(middle + 1, b)? {
            upper = middle;
        } else {
            lower = middle + 1;
        }
    }
    let leftmost = lower;
    upper = shifts[1] as i128;
    while lower < upper {
        b.charge(0, 1)?;
        let middle = lower + (upper - lower) / 2;
        if objective(middle, b)? < objective(middle + 1, b)? {
            upper = middle;
        } else {
            lower = middle + 1;
        }
    }
    i64::try_from((trim / 2).clamp(leftmost, lower))
        .map_err(|_| p::error("numeric_overflow", "Funded translation exceeds grid range"))
}

fn compensated_add(sum: &mut f64, compensation: &mut f64, value: f64) {
    let term = value - *compensation;
    let next = *sum + term;
    *compensation = (next - *sum) - term;
    *sum = next;
}
struct OwnedRow {
    span: [p::Point; 2],
    width: f64,
    area: f64,
    cell_sha256: String,
    bounds: [[i64; 2]; 2],
    error: f64,
    rounding_area_bound: f64,
    coverage_score: (f64, f64),
    translated_from: Option<[p::Point; 2]>,
    extended_core_span: Option<[p::Point; 2]>,
}
/// Nominal construction score, NOT an output coverage certificate. An already
/// contour-subtracted polygon is checked at all vertices against ONE convex
/// capsule. The nonempty-boundary variant retains bounded ray scoring for
/// combined-contour analytic cases; production uses actual contour subtraction.
/// The independent full swept-area difference remains the completion predicate.
fn row_cell_deficit(
    cell: &PolygonSet,
    span: [p::Point; 2],
    width: f64,
    boundary: &[d::NativePath],
    q: f64,
    b: &mut WorkBudget,
) -> p::Result<f64> {
    let projection = |point: [f64; 2], a: [f64; 2], z: [f64; 2]| {
        let delta = [z[0] - a[0], z[1] - a[1]];
        let norm = delta[0] * delta[0] + delta[1] * delta[1];
        let t = if norm == 0. {
            0.
        } else {
            (((point[0] - a[0]) * delta[0] + (point[1] - a[1]) * delta[1]) / norm).clamp(0., 1.)
        };
        [a[0] + t * delta[0], a[1] + t * delta[1]]
    };
    let distance = |point: [f64; 2], a: [f64; 2], z: [f64; 2]| {
        let nearest = projection(point, a, z);
        (point[0] - nearest[0]).hypot(point[1] - nearest[1])
    };
    let start = [span[0].x as f64 * q, span[0].y as f64 * q];
    let end = [span[1].x as f64 * q, span[1].y as f64 * q];
    let deficit = |point: [f64; 2], b: &mut WorkBudget| -> p::Result<f64> {
        b.charge(0, 1)?;
        let mut deficit = distance(point, start, end) - width / 2.;
        if deficit > 0. {
            'boundary: for path in boundary {
                for edge in path.points.windows(2) {
                    b.charge(0, 1)?;
                    deficit = deficit.min(
                        distance(
                            point,
                            [edge[0].0[0], edge[0].0[1]],
                            [edge[1].0[0], edge[1].0[1]],
                        ) - path.bead.width_mm / 2.,
                    );
                    if deficit <= 0. {
                        break 'boundary;
                    }
                }
            }
        }
        Ok(deficit.max(0.))
    };
    let mut worst = 0f64;
    if boundary.is_empty() {
        // Distance to a convex capsule is a convex function. Every point in
        // the polygon is a convex combination of its vertices, so checking
        // ALL vertices proves containment in this single capsule. Nominal
        // clipping/arc errors remain separate and the final audit still runs.
        for ring in cell.rings() {
            for point in &ring.points {
                worst = worst.max(deficit([point.x as f64 * q, point.y as f64 * q], b)?);
            }
        }
        return Ok(worst);
    }
    for ring in cell.rings() {
        for (a, z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            for t in [0., 0.5] {
                b.charge(0, 1)?;
                let point = [
                    (a.x as f64 + t * (z.x - a.x) as f64) * q,
                    (a.y as f64 + t * (z.y - a.y) as f64) * q,
                ];
                worst = worst.max(deficit(point, b)?);
                let nearest = projection(point, start, end);
                if (point[0] - nearest[0]).hypot(point[1] - nearest[1]) <= width / 2. {
                    // The entire ray is in this convex row capsule already.
                    continue;
                }
                for step in 1..16 {
                    b.charge(0, 1)?;
                    let t = step as f64 / 16.;
                    let tick = p::Point {
                        x: ((point[0] + t * (nearest[0] - point[0])) / q).round() as i64,
                        y: ((point[1] + t * (nearest[1] - point[1])) / q).round() as i64,
                    };
                    let sample = [tick.x as f64 * q, tick.y as f64 * q];
                    if distance(sample, start, end) <= width / 2. {
                        break;
                    }
                    let gap = deficit(sample, b)?;
                    if gap > worst {
                        // A segment toward the row may cross an actual hole
                        // or concavity. Outside material is never a deficit.
                        for r in cell.rings() {
                            b.charge(0, r.points.len() as u64)?;
                        }
                        if cell.contains_point(tick) {
                            worst = gap;
                        }
                    }
                }
            }
        }
    }
    Ok(worst)
}
fn ownership_envelope(
    center: &PolygonSet,
    spacing: f64,
    policy: &FillPolicy,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    record(
        center.offset(
            spacing / 2.,
            p::OffsetJoin::Miter { limit: 2. },
            &policy.accuracy,
            b,
        )?,
        "retained_contour_owned_envelope",
        records,
        b,
    )
}
/// Reduce the exact integer area/length ratio before converting to f64.
/// Equal rectangular band pitches then have one identical width representation
/// instead of one cohort per floating evaluation order. No geometric rounding
/// or physical spacing allowance is introduced.
fn exact_flow_spacing(
    cell: &PolygonSet,
    length_ticks: i64,
    quantum: f64,
    b: &mut WorkBudget,
) -> p::Result<f64> {
    let mut twice_area = 0i128;
    for ring in cell.rings() {
        for (a, z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            b.charge(0, 1)?;
            twice_area = twice_area
                .checked_add(a.x as i128 * z.y as i128 - z.x as i128 * a.y as i128)
                .ok_or_else(|| p::error("numeric_overflow", "Row cell exact area overflow"))?;
        }
    }
    if twice_area <= 0 || length_ticks <= 0 {
        return Err(p::error(
            "fill_volume_accounting",
            "Row needs positive exact cell area and length",
        ));
    }
    let denominator = 2 * length_ticks as i128;
    let (mut a, mut z) = (twice_area, denominator);
    while z != 0 {
        b.charge(0, 1)?;
        let rem = a % z;
        a = z;
        z = rem;
    }
    let spacing = ((twice_area / a) as f64 / (denominator / a) as f64) * quantum;
    if !spacing.is_finite() || spacing <= 0. {
        return Err(p::error(
            "numeric_overflow",
            "Row spacing is not finite positive",
        ));
    }
    Ok(spacing)
}
#[cfg(test)]
pub(super) fn diagnostic_exact_flow_spacing(
    cell: &PolygonSet,
    length_ticks: i64,
    quantum: f64,
    b: &mut WorkBudget,
) -> p::Result<f64> {
    exact_flow_spacing(cell, length_ticks, quantum, b)
}

fn partition_rounding_bound(
    cell: &PolygonSet,
    core_error: f64,
    b: &mut WorkBudget,
) -> p::Result<f64> {
    let e = (cell.boundary_error_bound_mm - core_error).max(0.);
    let perimeter = charged_perimeter(cell, b)?;
    let mut count = 0usize;
    for ring in cell.rings() {
        b.charge(0, ring.points.len() as u64)?;
        count += ring.points.len();
    }
    Ok((2. * perimeter * e + std::f64::consts::PI * count as f64 * e * e).next_up())
}
fn charged_area(
    domain: &PolygonSet,
    accuracy: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<f64> {
    for ring in domain.rings() {
        b.charge(0, ring.points.len() as u64)?;
    }
    domain.area_mm2(accuracy)
}
fn charged_perimeter(domain: &PolygonSet, b: &mut WorkBudget) -> p::Result<f64> {
    let mut length = 0.;
    for ring in domain.rings() {
        for (a, z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            b.charge(0, 1)?;
            length += ((z.x - a.x) as f64).hypot((z.y - a.y) as f64) * domain.quantum_mm;
        }
    }
    Ok(length)
}
fn box_intersection(
    domain: &PolygonSet,
    lo: [i64; 2],
    hi: [i64; 2],
    a: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    reserve::<p::Ring>(1, b)?;
    reserve::<p::Point>(4, b)?;
    let rect = PolygonSet::from_rings(
        vec![p::Ring {
            points: vec![
                p::Point { x: lo[0], y: lo[1] },
                p::Point { x: hi[0], y: lo[1] },
                p::Point { x: hi[0], y: hi[1] },
                p::Point { x: lo[0], y: hi[1] },
            ],
        }],
        a,
        b,
    )?;
    Ok(domain
        .boolean(&rect, BooleanOp::Intersection, a, b)?
        .polygons)
}

/// Nominal footprint multiplicity is NOT added commanded extrusion. Each path
/// is swept separately, then compared with the actual union used for coverage.
pub(super) fn measure_multiplicity(
    result: &mut FillResult,
    height: f64,
    b: &mut WorkBudget,
) -> p::Result<()> {
    if result.general_solid.is_none() || result.paths.is_empty() {
        return Ok(());
    }
    let construction = result
        .sweep_construction
        .as_ref()
        .ok_or_else(|| p::error("fill_geometry", "Missing general sweep construction"))?;
    let mut sum = 0.;
    let mut compensation = 0.;
    for (index, path) in result.paths.iter().enumerate() {
        // Only funded general rows used the construction predicate. Boundary
        // contours and unresolved fallback paths keep their existing audit.
        if result.general_solid.as_ref().unwrap().allocations[index]
            .ownership
            .is_some()
        {
            check_row_construction_containment(path, &result.coverage, &result.policy, b)?;
        }
        let area = b.temporary(|b| {
            let mut accuracy = result.policy.accuracy.clone();
            accuracy.max_boundary_error_mm = construction.per_cohort_error_limit_mm;
            let wall_policy = walls::WallPolicy {
                width_mm: path.bead.width_mm,
                nozzle_diameter_mm: result.policy.nozzle_diameter_mm,
                count: 1,
                spacing_mm: path.bead.width_mm,
                order: walls::WallOrder::OuterFirst,
                join: p::OffsetJoin::Miter { limit: 2. },
                arc_tolerance_mm: construction.arc_tolerance_mm,
                max_boundary_deviation_mm: result.policy.accuracy.max_boundary_error_mm,
                boundary_sample_step_mm: result.policy.accuracy.quantum_mm,
                tool: result.policy.tool,
                accuracy,
            };
            let (footprint, _) = walls::sweep_fixed_width(
                std::slice::from_ref(path),
                &wall_policy,
                result.centerline_error_bound_mm,
                b,
            )
            .map_err(failure)?;
            Ok((charged_area(&footprint, &result.policy.accuracy, b)?, 0))
        })?;
        result.general_solid.as_mut().unwrap().allocations[index].nominal_footprint_area_mm2 =
            Some(area);
        let term = area - compensation;
        let next = sum + term;
        compensation = (next - sum) - term;
        sum = next;
    }
    let union = charged_area(&result.coverage, &result.policy.accuracy, b)?;
    let g = result.general_solid.as_mut().unwrap();
    g.nominal_path_footprint_area_sum_mm2 = sum;
    g.nominal_union_area_mm2 = union;
    g.nominal_multiplicity_area_mm2 = sum - union;
    g.nominal_multiplicity_area_height_proxy_mm3 = (sum - union) * height;
    if !g.material_allocation_resolved {
        let proxy = g.nominal_multiplicity_area_height_proxy_mm3;
        b.charge(384, 1)?;
        let point = result
            .paths
            .first()
            .and_then(|p| p.points.first())
            .map(|p| [p.0[0], p.0[1]]);
        issue(
            result,
            "solid_overlap_volume",
            &format!(
                "Unresolved line-volume ownership; nominal path-footprint multiplicity has area*height proxy {proxy} mm3, which is not extra commanded extrusion or measured deposited volume."
            ),
            point,
            b,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{evidence, fill, native_foundation as f};
    #[allow(dead_code)]
    mod bridge_fixture {
        include!("../../../tests/fixtures/fslicer_bridge.rs");
    }
    fn b() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 8 * 1024 * 1024,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1024,
        })
        .unwrap()
    }

    #[test]
    fn actual_supported_junction_caps_overlap_without_admitting_a_forged_bead() {
        let case = bridge_fixture::fixture(8., false);
        let (prior, roots, sections) = bridge_fixture::previous(&case, false, false);
        let mut generation = bridge_fixture::generate(&case, &prior, &roots);
        assert_eq!(generation.junction_paths.len(), 2);
        let section = sections
            .objects
            .iter()
            .flatten()
            .find(|s| s.object.id == generation.object_id && s.slab.index == generation.layer_index)
            .unwrap();
        let accuracy = generation.policy.accuracy.clone();
        let wall_policy = walls::WallPolicy {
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
            accuracy: accuracy.clone(),
        };
        let walls = walls::generate_layer_walls(
            section,
            &d::FeatureSet::default(),
            &wall_policy,
            &mut bridge_fixture::budget(),
        )
        .unwrap();
        let fill_policy = FillPolicy {
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.07,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: accuracy.clone(),
        };
        assert!(!generation.junction_coverage.regions.is_empty());
        let input = LayerInput { section, walls: &walls };
        let height = p::Quantizer::new(&accuracy)
            .unwrap()
            .mm(section.slab.top - section.slab.bottom);
        let ordinary = overlap_limit(input, height, &fill_policy, &mut bridge_fixture::budget())
            .unwrap();
        let backing = generation.junction_backing().unwrap();
        let backed = overlap_limit_with_junctions(
            input,
            height,
            &fill_policy,
            Some(&backing),
            &mut bridge_fixture::budget(),
        )
        .unwrap();
        let loss = height * (1. - std::f64::consts::PI / 4.);
        let expected = loss + backed.reference_fraction
            * (generation.policy.diameter_mm - loss + fill_policy.width_mm - loss) / 2.;
        assert!((backed.maximum_nominal_reach_mm - expected).abs() < 1e-12);
        assert!(fill_policy.wall_overlap_mm <= backed.maximum_nominal_reach_mm);
        assert!(backed.maximum_nominal_reach_mm < ordinary.maximum_nominal_reach_mm);

        generation.junction_paths[0].bead.cross_section = d::CrossSection::DeclaredArea {
            area_mm2: std::f64::consts::PI * height * height / 2.,
        };
        let forged = generation.junction_backing().unwrap();
        assert_eq!(
            overlap_limit_with_junctions(
                input,
                height,
                &fill_policy,
                Some(&forged),
                &mut bridge_fixture::budget(),
            )
            .unwrap_err()
            .code,
            "fill_junction_backing"
        );
        generation.junction_paths[0].bead.cross_section = d::CrossSection::DeclaredArea {
            area_mm2: std::f64::consts::PI * height * height / 4.,
        };
        generation.junction_paths[0].tool = 1;
        let wrong_tool = generation.junction_backing().unwrap();
        assert_eq!(
            overlap_limit_with_junctions(
                input,
                height,
                &fill_policy,
                Some(&wrong_tool),
                &mut bridge_fixture::budget(),
            )
            .unwrap_err()
            .code,
            "fill_junction_backing"
        );
        generation.junction_paths.clear();
        assert!(generation.junction_backing().is_none());
    }
    fn nominal_boundary(points: &[[f64; 2]], width: f64) -> d::NativePath {
        let height = 0.2;
        let length: f64 = points
            .windows(2)
            .map(|v| (v[1][0] - v[0][0]).hypot(v[1][1] - v[0][1]))
            .sum();
        d::NativePath {
            id: "analytic-cell-boundary".into(),
            object_id: "model".into(),
            material_id: "pla".into(),
            tool: 0,
            role: d::ExtrusionRole::Model,
            stratum: d::Stratum {
                id: "slab".into(),
                top_z_mm: height,
                height_mm: height,
            },
            points: points
                .iter()
                .map(|p| d::PointMm([p[0], p[1], height]))
                .collect(),
            bead: d::DesiredBead {
                width_mm: width,
                height_mm: height,
                cross_section: d::CrossSection::RoundedRectangle,
            },
            desired_volume_mm3: length
                * height
                * (width - height * (1. - std::f64::consts::PI / 4.)),
            memberships: vec![vec![]; points.len() - 1],
        }
    }

    // Independent final-audit route: actual funded widths, common resolution,
    // real homogeneous cohorts and the same balanced union order as fill_region.
    // No construction footprint or translated surrogate enters this geometry.
    fn audit_rows(
        paths: &[d::NativePath],
        policy: &FillPolicy,
        inherited: f64,
        budget: &mut WorkBudget,
    ) -> (PolygonSet, SweepConstruction) {
        let construction = path_sweep_construction(inherited, paths, policy, budget).unwrap();
        let mut accuracy = policy.accuracy.clone();
        accuracy.max_boundary_error_mm = construction.per_cohort_error_limit_mm;
        let mut parts = Vec::new();
        let mut first = 0;
        while first < paths.len() {
            let width = paths[first].bead.width_mm;
            let mut end = first + 1;
            while end < paths.len() && paths[end].bead.width_mm == width {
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
                accuracy: accuracy.clone(),
            };
            parts.push(
                walls::sweep_fixed_width(&paths[first..end], &wall_policy, inherited, budget)
                    .unwrap()
                    .0,
            );
            first = end;
        }
        while parts.len() > 1 {
            let mut next = Vec::new();
            let mut iter = parts.into_iter();
            while let Some(a) = iter.next() {
                next.push(if let Some(z) = iter.next() {
                    a.boolean(&z, BooleanOp::Union, &policy.accuracy, budget)
                        .unwrap()
                        .polygons
                } else {
                    a
                });
            }
            parts = next;
        }
        let audit = parts.pop().unwrap();
        assert!(audit.boundary_error_bound_mm <= construction.sweep_error_limit_mm);
        audit.validate(&policy.accuracy, budget).unwrap();
        (audit, construction)
    }

    #[test]
    fn construction_is_inside_actual_audit_across_rounding_coordinates_and_cohorts() {
        let mut check_work = 0;
        for axis in [Axis::X, Axis::Y] {
            for quantum in [1e-5, 3e-5] {
                let policy = FillPolicy {
                    width_mm: 0.4,
                    nozzle_diameter_mm: 0.4,
                    arc_tolerance_mm: 0.001,
                    wall_overlap_mm: 0.085,
                    phase_mm: 0.,
                    overlap_check_step_mm: 0.01,
                    axis,
                    tool: 0,
                    accuracy: AccuracyPolicy {
                        quantum_mm: quantum,
                        ..AccuracyPolicy::default()
                    },
                };
                let q = Quantizer::new(&policy.accuracy).unwrap();
                for base in [-899_000_000i64, 0, 899_000_000] {
                    for radius in [20_000i64, 20_001] {
                        // Half-tick radii exercise both parities, independent of
                        // the floor/ceil used by the construction proxy.
                        let width = 2. * (radius as f64 + 0.5) * quantum;
                        let xy = |u, v| if axis == Axis::X { [u, v] } else { [v, u] };
                        let reference = [
                            q.point(xy(q.mm(base), q.mm(base))).unwrap(),
                            q.point(xy(q.mm(base + 50_000), q.mm(base))).unwrap(),
                        ];
                        let footprint =
                            row_construction_footprint(reference, width, 0.2, &policy, &mut b())
                                .unwrap();
                        for half_shift in [-1.5, -0.5, 0.5, 1.5] {
                            // Native generation canonicalizes to ticks BEFORE
                            // emission. A float half-tick translation is not
                            // silently treated as an integer translation.
                            let start = q.tick(q.mm(base) + half_shift * quantum).unwrap();
                            let shift = start - base;
                            let span = [
                                q.point(xy(q.mm(start), q.mm(base))).unwrap(),
                                q.point(xy(q.mm(start + 50_000), q.mm(base))).unwrap(),
                            ];
                            let mut translated = footprint.clone();
                            for point in &mut translated.regions[0].outer.points {
                                if axis == Axis::X {
                                    point.x += shift;
                                } else {
                                    point.y += shift;
                                }
                            }
                            let regenerated =
                                row_construction_footprint(span, width, 0.2, &policy, &mut b())
                                    .unwrap();
                            assert!(domain::subset(&translated, &regenerated, &mut b()).unwrap());
                            assert!(domain::subset(&regenerated, &translated, &mut b()).unwrap());
                            let primary =
                                nominal_boundary(&span.map(|p| [q.mm(p.x), q.mm(p.y)]), width);
                            let before = m::canonical_hash(&primary).unwrap();
                            let (solo, solo_construction) = audit_rows(
                                std::slice::from_ref(&primary),
                                &policy,
                                0.0028,
                                &mut b(),
                            );
                            let other = |du, dv, width| {
                                nominal_boundary(
                                    &[
                                        xy(q.mm(start + du), q.mm(base + dv)),
                                        xy(q.mm(start + du + 50_000), q.mm(base + dv)),
                                    ],
                                    width,
                                )
                            };
                            let paths = [
                                primary.clone(),
                                other(100, 10_000, width),
                                other(15_000, -9_000, width + 0.02341),
                                other(-12_000, 8_000, width + 0.00612),
                            ];
                            let (cohorts, mixed_construction) =
                                audit_rows(&paths, &policy, 0.0028, &mut b());
                            assert!(
                                mixed_construction.arc_tolerance_mm
                                    < solo_construction.arc_tolerance_mm
                            );
                            for audit in [&solo, &cohorts] {
                                assert!(domain::subset(&translated, audit, &mut b()).unwrap());
                                assert!(
                                    translated
                                        .boolean(
                                            audit,
                                            BooleanOp::Difference,
                                            &policy.accuracy,
                                            &mut b()
                                        )
                                        .unwrap()
                                        .polygons
                                        .regions
                                        .is_empty()
                                );
                                check_row_construction_containment(
                                    &primary,
                                    audit,
                                    &policy,
                                    &mut b(),
                                )
                                .unwrap();
                                check_work += 1;
                            }
                            assert_eq!(m::canonical_hash(&primary).unwrap(), before);
                        }
                    }
                }
            }
        }
        assert!(check_work > 0, "the containment matrix must run at least once");
    }

    #[test]
    fn nonnested_kernel_and_enclosed_audit_hole_do_not_gain_construction_credit() {
        let policy = FillPolicy {
            width_mm: 0.40001,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: AccuracyPolicy::default(),
        };
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let span = [[0., 0.], [0.5, 0.]].map(|p| q.point(p).unwrap());
        let path = nominal_boundary(&span.map(|p| [q.mm(p.x), q.mm(p.y)]), policy.width_mm);
        let old = row_footprint(span, policy.width_mm, 0.2, 0., &policy, &mut b()).unwrap();
        let mut finer = policy.clone();
        finer.arc_tolerance_mm = 0.00065;
        let (audit, _) = audit_rows(std::slice::from_ref(&path), &finer, 0., &mut b());
        assert!(!domain::subset(&old, &audit, &mut b()).unwrap());
        assert!(
            !old.boolean(&audit, BooleanOp::Difference, &policy.accuracy, &mut b())
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
        check_row_construction_containment(&path, &audit, &policy, &mut b()).unwrap();
        let inner =
            row_construction_footprint(span, policy.width_mm, 0.2, &policy, &mut b()).unwrap();
        let hole = PolygonSet::from_rings(
            vec![p::Ring {
                points: [[0.24, -0.01], [0.26, -0.01], [0.26, 0.01], [0.24, 0.01]]
                    .map(|p| q.point(p).unwrap())
                    .to_vec(),
            }],
            &policy.accuracy,
            &mut b(),
        )
        .unwrap();
        let mut damaged = audit
            .boolean(&hole, BooleanOp::Difference, &policy.accuracy, &mut b())
            .unwrap()
            .polygons;
        // Favourable metadata cannot turn a missing interior into coverage.
        damaged.boundary_error_bound_mm = q.rounding_bound_mm();
        damaged.validate(&policy.accuracy, &mut b()).unwrap();
        assert!(
            inner.regions[0]
                .outer
                .points
                .iter()
                .all(|point| damaged.contains_point(*point))
        );
        let mut budget = b();
        let bytes = budget.available_bytes().unwrap();
        assert_eq!(
            check_row_construction_containment(&path, &damaged, &policy, &mut budget)
                .unwrap_err()
                .code,
            "fill_construction_containment"
        );
        assert_eq!(budget.available_bytes().unwrap(), bytes);
        let mut off_grid = path.clone();
        off_grid.points[0].0[0] += policy.accuracy.quantum_mm / 2.;
        assert_eq!(
            check_row_construction_containment(&off_grid, &audit, &policy, &mut b())
                .unwrap_err()
                .code,
            "numeric_uncertainty"
        );
        let mut cancelled = b();
        cancelled.cancel();
        assert_eq!(
            check_row_construction_containment(&path, &audit, &policy, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }

    #[test]
    fn row_objective_reuses_only_actual_generated_neighbor_beads_without_refunding_material() {
        let policy = FillPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: AccuracyPolicy::default(),
        };
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let rectangle = |lo: [f64; 2], hi: [f64; 2]| p::Ring {
            points: [[lo[0], lo[1]], [hi[0], lo[1]], hi, [lo[0], hi[1]]]
                .map(|v| q.point(v).unwrap())
                .to_vec(),
        };
        // Two contour-subtracted pieces in one band. The far piece is covered
        // by an ACTUAL .44mm neighboring row, but not by a nominal .4mm proxy.
        let required = PolygonSet::from_rings(
            vec![
                rectangle([0., 1.05], [0.4, 1.28]),
                rectangle([3.1, 1.105], [3.9, 1.115]),
            ],
            &policy.accuracy,
            &mut b(),
        )
        .unwrap();
        let mut neighbor = nominal_boundary(&[[3., 0.9], [4., 0.9]], 0.44);
        neighbor.id = "analytic-actual-neighbor".into();
        let neighbor_before = m::canonical_hash(&neighbor).unwrap();
        let lo = [q.tick(-1.).unwrap(), q.tick(1.).unwrap()];
        let hi = [q.tick(5.).unwrap(), q.tick(1.3).unwrap()];
        let remaining = band_uncovered_by_generated_rows(
            &required,
            lo,
            hi,
            std::slice::from_ref(&neighbor),
            0.,
            0.2,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert_eq!(remaining.regions.len(), 1);
        // A preceding-band gap can lie inside this candidate's actual bead
        // reach. Ownership clipping alone would hide it from the objective.
        let mut ownership_lo = lo;
        ownership_lo[1] = q.tick(1.1).unwrap();
        let owned_band =
            box_intersection(&required, ownership_lo, hi, &policy.accuracy, &mut b()).unwrap();
        assert!(!owned_band.contains_point(q.point([0.2, 1.06]).unwrap()));
        assert!(remaining.contains_point(q.point([0.2, 1.06]).unwrap()));
        assert!(remaining.contains_point(q.point([0.2, 1.15]).unwrap()));
        assert!(!remaining.contains_point(q.point([3.5, 1.11]).unwrap()));
        let span = [
            q.point([0.05, 1.15]).unwrap(),
            q.point([0.35, 1.15]).unwrap(),
        ];
        let original_gap = row_cell_deficit(&required, span, 0.4, &[], q.mm(1), &mut b()).unwrap();
        assert!(original_gap > 3.);
        let placed = funded_span_placement(
            &remaining,
            span,
            span[1].x - span[0].x,
            0.4,
            Axis::X,
            &[],
            q.mm(1),
            &mut b(),
        )
        .unwrap();
        assert_eq!(placed.0, span);
        assert_eq!(placed.1, 0.);
        let candidate = nominal_boundary(&span.map(|p| [q.mm(p.x), q.mm(p.y)]), 0.4);
        let mut neighbor_policy = policy.clone();
        neighbor_policy.width_mm = 0.44;
        let neighbor_coverage = boundary_coverage_for_rows(
            std::slice::from_ref(&neighbor),
            0.,
            &neighbor_policy,
            &mut b(),
        )
        .unwrap();
        let candidate_coverage =
            boundary_coverage_for_rows(std::slice::from_ref(&candidate), 0., &policy, &mut b())
                .unwrap();
        let union = neighbor_coverage
            .boolean(
                &candidate_coverage,
                BooleanOp::Union,
                &policy.accuracy,
                &mut b(),
            )
            .unwrap()
            .polygons;
        assert!(
            required
                .boolean(&union, BooleanOp::Difference, &policy.accuracy, &mut b())
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
        assert_eq!(m::canonical_hash(&neighbor).unwrap(), neighbor_before);
        let expected_volume = 0.3 * (0.2 * (0.4 - 0.2) + std::f64::consts::PI * 0.2 * 0.2 / 4.);
        assert!((candidate.desired_volume_mm3 - expected_volume).abs() < 1e-14);
        assert_eq!(candidate.points.len(), 2);
        let absent =
            band_uncovered_by_generated_rows(&required, lo, hi, &[], 0., 0.2, &policy, &mut b())
                .unwrap();
        assert!(absent.contains_point(q.point([3.5, 1.11]).unwrap()));
        let narrow = nominal_boundary(&[[3., 0.9], [4., 0.9]], 0.4);
        let wrong_width = band_uncovered_by_generated_rows(
            &required,
            lo,
            hi,
            &[narrow],
            0.,
            0.2,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert!(wrong_width.contains_point(q.point([3.5, 1.11]).unwrap()));
        let disjoint = nominal_boundary(&[[13., 0.9], [14., 0.9]], 0.44);
        let outside = band_uncovered_by_generated_rows(
            &required,
            lo,
            hi,
            &[disjoint],
            0.,
            0.2,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert!(outside.contains_point(q.point([3.5, 1.11]).unwrap()));
        let mut cancelled = b();
        cancelled.cancel();
        assert_eq!(
            band_uncovered_by_generated_rows(
                &required,
                lo,
                hi,
                &[neighbor],
                0.,
                0.2,
                &policy,
                &mut cancelled
            )
            .unwrap_err()
            .code,
            "cancelled"
        );
    }

    #[test]
    fn actual_sweep_translation_interval_matches_independent_grid_containment() {
        for axis in [Axis::X, Axis::Y] {
            let policy = FillPolicy {
                width_mm: 0.4,
                nozzle_diameter_mm: 0.4,
                arc_tolerance_mm: 0.001,
                wall_overlap_mm: 0.085,
                phase_mm: 0.,
                overlap_check_step_mm: 0.01,
                axis,
                tool: 0,
                accuracy: AccuracyPolicy::default(),
            };
            let q = Quantizer::new(&policy.accuracy).unwrap();
            let span = if axis == Axis::X {
                [[0., 0.], [0.5, 0.]]
            } else {
                [[0., 0.], [0., 0.5]]
            };
            let footprint = row_footprint(
                span.map(|p| q.point(p).unwrap()),
                0.4,
                0.2,
                0.,
                &policy,
                &mut b(),
            )
            .unwrap();
            let mut required = footprint.clone();
            for point in &mut required.regions[0].outer.points {
                if axis == Axis::X {
                    point.x += 3;
                } else {
                    point.y += 3;
                }
            }
            let interval =
                swept_covering_shifts(&required, &footprint, axis, [-5, 5], &mut b()).unwrap();
            assert_eq!(interval, Some([3, 3]));
            // Enumerate the tiny whole grid using polygon Boolean difference,
            // independently of the helper's half-plane interval arithmetic.
            for shift in -5..=5 {
                let mut translated = footprint.clone();
                for point in &mut translated.regions[0].outer.points {
                    if axis == Axis::X {
                        point.x += shift;
                    } else {
                        point.y += shift;
                    }
                }
                let missing = required
                    .boolean(
                        &translated,
                        BooleanOp::Difference,
                        &policy.accuracy,
                        &mut b(),
                    )
                    .unwrap()
                    .polygons;
                assert_eq!(missing.regions.is_empty(), shift == 3);
            }
            let mut cancelled = b();
            cancelled.cancel();
            assert_eq!(
                swept_covering_shifts(&required, &footprint, axis, [-5, 5], &mut cancelled)
                    .unwrap_err()
                    .code,
                "cancelled"
            );
        }
    }

    #[test]
    fn reachable_previous_gap_cannot_buy_an_actual_own_band_hole() {
        for axis in [Axis::X, Axis::Y] {
            let policy = FillPolicy {
                width_mm: 0.4,
                nozzle_diameter_mm: 0.4,
                arc_tolerance_mm: 0.001,
                wall_overlap_mm: 0.085,
                phase_mm: 0.,
                overlap_check_step_mm: 0.01,
                axis,
                tool: 0,
                accuracy: AccuracyPolicy::default(),
            };
            let q = Quantizer::new(&policy.accuracy).unwrap();
            let xy = |u, v| if axis == Axis::X { [u, v] } else { [v, u] };
            let tick = |u, v| {
                let p = q.point(xy(u, v)).unwrap();
                [p.x, p.y]
            };
            let polygon = |points: &[[f64; 2]]| {
                let mut points: Vec<_> = points
                    .iter()
                    .map(|p| q.point(xy(p[0], p[1])).unwrap())
                    .collect();
                if axis == Axis::Y {
                    points.reverse();
                }
                PolygonSet::from_rings(vec![p::Ring { points }], &policy.accuracy, &mut b())
                    .unwrap()
            };
            let source = polygon(&[
                [0., 0.],
                [0.65, 0.],
                [0.65, 0.3],
                [0.5, 0.3],
                [0.5, 0.5],
                [0., 0.5],
            ]);
            let before = m::canonical_hash(&source).unwrap();
            let first = polygon(&[[0., 0.], [0.65, 0.], [0.65, 0.3], [0., 0.3]]);
            let own = polygon(&[[0., 0.3], [0.5, 0.3], [0.5, 0.5], [0., 0.5]]);
            let loss = 0.2 * (1. - std::f64::consts::PI / 4.);
            let spacing = policy.width_mm - loss;
            let funding = |cell: &PolygonSet| {
                let length = (cell.area_mm2(&policy.accuracy).unwrap()
                    / spacing
                    / policy.accuracy.quantum_mm)
                    .floor() as i64;
                let flow =
                    exact_flow_spacing(cell, length, policy.accuracy.quantum_mm, &mut b()).unwrap();
                assert!((1. ..=MAX_SPACING_FACTOR).contains(&(flow / spacing)));
                (length, flow + loss)
            };
            let (first_length, first_width) = funding(&first);
            let previous =
                nominal_boundary(&[xy(0., 0.1), xy(q.mm(first_length), 0.1)], first_width);
            let (funded, width) = funding(&own);
            let required = band_uncovered_by_generated_rows(
                &source,
                tick(0., 0.2),
                tick(0.65, 0.5),
                std::slice::from_ref(&previous),
                0.,
                0.2,
                &policy,
                &mut b(),
            )
            .unwrap();
            // The remaining prior corner IS within this row's transverse
            // radius. Reach clipping cannot remove the competing obligation.
            let corner = q.point(xy(0.649, 0.299)).unwrap();
            assert!(required.contains_point(corner));
            assert!(0.4 - 0.299 < width / 2.);
            let span = [
                q.point(xy(0., 0.4)).unwrap(),
                q.point(xy(0.5, 0.4)).unwrap(),
            ];
            let bounds = [tick(0., 0.3), tick(0.65, 0.5)];
            let allowance = polygon(&[[-0.3, -0.3], [1., -0.3], [1., 0.8], [-0.3, 0.8]]);
            let old = funded_center_placement(
                &required,
                span,
                bounds,
                &source,
                &allowance,
                funded,
                width,
                &policy,
                &mut b(),
            )
            .unwrap();
            let fixed = funded_swept_band_placement(
                &required,
                span,
                bounds,
                &source,
                &allowance,
                funded,
                width,
                0.2,
                0.,
                &policy,
                &mut b(),
            )
            .unwrap();
            assert_ne!(old.0, fixed.0);
            assert_eq!(fixed.1.0, 0.);
            assert!(fixed.1.1 > 0., "The earlier residual must remain honest");
            let missing = |span: [p::Point; 2]| {
                let current = nominal_boundary(&span.map(|p| [q.mm(p.x), q.mm(p.y)]), width);
                assert!(
                    (current.desired_volume_mm3 - own.area_mm2(&policy.accuracy).unwrap() * 0.2)
                        .abs()
                        < 1e-14
                );
                let mut covered = empty(&policy.accuracy);
                for path in [&previous, &current] {
                    let mut actual_policy = policy.clone();
                    actual_policy.width_mm = path.bead.width_mm;
                    let sweep = boundary_coverage_for_rows(
                        std::slice::from_ref(path),
                        0.,
                        &actual_policy,
                        &mut b(),
                    )
                    .unwrap();
                    covered = covered
                        .boolean(&sweep, BooleanOp::Union, &policy.accuracy, &mut b())
                        .unwrap()
                        .polygons;
                }
                source
                    .boolean(&covered, BooleanOp::Difference, &policy.accuracy, &mut b())
                    .unwrap()
                    .polygons
            };
            let old_missing = missing(old.0);
            let fixed_missing = missing(fixed.0);
            assert!(
                !box_intersection(
                    &old_missing,
                    bounds[0],
                    bounds[1],
                    &policy.accuracy,
                    &mut b()
                )
                .unwrap()
                .regions
                .is_empty()
            );
            assert!(
                box_intersection(
                    &fixed_missing,
                    bounds[0],
                    bounds[1],
                    &policy.accuracy,
                    &mut b()
                )
                .unwrap()
                .regions
                .is_empty()
            );
            assert!(!fixed_missing.regions.is_empty());
            assert_eq!(m::canonical_hash(&source).unwrap(), before);
        }
    }

    #[test]
    fn conflicting_proxy_ends_still_find_an_actual_complete_funded_row() {
        for axis in [Axis::X, Axis::Y] {
            let policy = FillPolicy {
                width_mm: 0.4,
                nozzle_diameter_mm: 0.4,
                arc_tolerance_mm: 0.001,
                wall_overlap_mm: 0.085,
                phase_mm: 0.,
                overlap_check_step_mm: 0.01,
                axis,
                tool: 0,
                accuracy: AccuracyPolicy::default(),
            };
            let q = Quantizer::new(&policy.accuracy).unwrap();
            let xy = |u, v| if axis == Axis::X { [u, v] } else { [v, u] };
            let point = |u, v| q.point(xy(u, v)).unwrap();
            let tick = |u, v| {
                let p = point(u, v);
                [p.x, p.y]
            };
            let rectangle = |lo: [f64; 2], hi: [f64; 2]| {
                let mut points = vec![
                    point(lo[0], lo[1]),
                    point(hi[0], lo[1]),
                    point(hi[0], hi[1]),
                    point(lo[0], hi[1]),
                ];
                if axis == Axis::Y {
                    points.reverse();
                }
                PolygonSet::from_rings(vec![p::Ring { points }], &policy.accuracy, &mut b())
                    .unwrap()
            };
            // This is a remaining coverage obligation, not a cell from which
            // extra extrusion may be funded. The SAME already funded row must
            // cover both ends; its inward proxy cannot cover their full extent.
            let required = rectangle([-0.197, -0.001], [0.697, 0.001]);
            let before = m::canonical_hash(&required).unwrap();
            let center = rectangle([-0.3, -0.3], [0.9, 0.3]);
            let allowance = rectangle([-0.5, -0.5], [1.1, 0.5]);
            let bounds = [tick(-0.3, -0.3), tick(0.9, 0.3)];
            let span = [point(-0.1, 0.), point(0.7, 0.)];
            let funded = q.tick(0.5).unwrap();
            let footprint =
                row_construction_footprint([span[0], point(0.4, 0.)], 0.4, 0.2, &policy, &mut b())
                    .unwrap();
            assert_eq!(
                swept_covering_shifts(
                    &required,
                    &footprint,
                    axis,
                    [0, q.tick(0.3).unwrap()],
                    &mut b()
                )
                .unwrap(),
                None
            );
            let old = funded_center_placement(
                &required,
                span,
                bounds,
                &center,
                &allowance,
                funded,
                0.4,
                &policy,
                &mut b(),
            )
            .unwrap();
            assert_eq!(old.1, 0., "The ideal capsule covers both ends");
            let fixed = funded_swept_band_placement(
                &required,
                span,
                bounds,
                &center,
                &allowance,
                funded,
                0.4,
                0.2,
                0.,
                &policy,
                &mut b(),
            )
            .unwrap();
            let along = |p: p::Point| if axis == Axis::X { p.x } else { p.y };
            let old_proxy = swept_row_score(
                &required,
                bounds,
                &footprint,
                along(old.0[0]) - along(span[0]),
                &policy,
                &mut b(),
            )
            .unwrap();
            assert!(fixed.1.0 > 0., "Positive proxy deficit is honest here");
            assert!(
                fixed.1 < old_proxy,
                "old {old:?}, fixed {fixed:?}, old proxy {old_proxy:?}"
            );
            assert_eq!(along(fixed.0[1]) - along(fixed.0[0]), funded);
            assert!(endpoints_in_open_center(fixed.0, &center, &mut b()).unwrap());
            assert!(
                domain::admits_span(fixed.0, &allowance, 0.2, &policy.accuracy, &mut b()).unwrap()
            );
            let path =
                |span: [p::Point; 2]| nominal_boundary(&span.map(|p| [q.mm(p.x), q.mm(p.y)]), 0.4);
            let old_path = path(old.0);
            let fixed_path = path(fixed.0);
            assert_eq!(fixed_path.bead.width_mm, old_path.bead.width_mm);
            assert!((fixed_path.desired_volume_mm3 - old_path.desired_volume_mm3).abs() < 1e-14);
            let old_audit = audit_rows(&[old_path], &policy, 0., &mut b()).0;
            let fixed_audit = audit_rows(&[fixed_path], &policy, 0., &mut b()).0;
            // Independent real sweeps and whole-obligation Booleans, not an
            // assertion that merely repeats the candidate constraint formula.
            let old_missing = required
                .boolean(
                    &old_audit,
                    BooleanOp::Difference,
                    &policy.accuracy,
                    &mut b(),
                )
                .unwrap()
                .polygons;
            let fixed_missing = required
                .boolean(
                    &fixed_audit,
                    BooleanOp::Difference,
                    &policy.accuracy,
                    &mut b(),
                )
                .unwrap()
                .polygons;
            assert!(
                !old_missing.regions.is_empty(),
                "Nominal tangent leaves a real chord gap"
            );
            assert!(
                fixed_missing.regions.is_empty(),
                "selected {fixed:?}, actual missing {fixed_missing:?}"
            );
            assert_eq!(m::canonical_hash(&required).unwrap(), before);
        }
    }

    #[cfg(threedp_private_regressions)]
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/src/fslicer/fill/whole-plate-regression.rs"));

    #[test]
    fn unreachable_previous_band_corner_cannot_steal_current_band_end_coverage() {
        for axis in [Axis::X, Axis::Y] {
            for multiple_spans in [false, true] {
                let policy = FillPolicy {
                    width_mm: 0.4,
                    nozzle_diameter_mm: 0.4,
                    arc_tolerance_mm: 0.001,
                    wall_overlap_mm: 0.085,
                    phase_mm: 0.,
                    overlap_check_step_mm: 0.01,
                    axis,
                    tool: 0,
                    accuracy: AccuracyPolicy::default(),
                };
                let a = &policy.accuracy;
                let q = Quantizer::new(a).unwrap();
                let xy = |u: f64, v: f64| if axis == Axis::X { [u, v] } else { [v, u] };
                let ticks = |u: f64, v: f64| {
                    let p = q.point(xy(u, v)).unwrap();
                    [p.x, p.y]
                };
                let along = |p: p::Point| if axis == Axis::X { p.x } else { p.y };
                let ring = |vertices: &[[f64; 2]]| {
                    let mut points: Vec<_> = vertices
                        .iter()
                        .map(|p| q.point(xy(p[0], p[1])).unwrap())
                        .collect();
                    if axis == Axis::Y {
                        points.reverse();
                    }
                    p::Ring { points }
                };
                let rectangle =
                    |lo: [f64; 2], hi: [f64; 2]| ring(&[lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]]);
                let source_ring = if multiple_spans {
                    // Both upper spans belong to ONE connected core, joined
                    // through the lower band; general_fill will not separate
                    // them into independent island passes.
                    ring(&[
                        [-3., 0.],
                        [1.3, 0.],
                        [1.3, 0.3],
                        [0.5, 0.3],
                        [0.5, 0.5],
                        [0., 0.5],
                        [0., 0.3],
                        [-2.5, 0.3],
                        [-2.5, 0.5],
                        [-3., 0.5],
                    ])
                } else {
                    ring(&[
                        [0., 0.],
                        [1.3, 0.],
                        [1.3, 0.3],
                        [0.5, 0.3],
                        [0.5, 0.5],
                        [0., 0.5],
                    ])
                };
                let source = PolygonSet::from_rings(vec![source_ring], a, &mut b()).unwrap();
                assert_eq!(source.regions.len(), 1);
                let upper_spans = clip::rows(
                    &source,
                    axis,
                    q.tick(1.).unwrap(),
                    q.tick(0.4).unwrap(),
                    &mut b(),
                )
                .unwrap();
                assert_eq!(upper_spans.spans.len(), if multiple_spans { 2 } else { 1 });
                let source_before = m::canonical_hash(&source).unwrap();
                let source_lo = if multiple_spans { -3. } else { 0. };
                let first_cell = PolygonSet::from_rings(
                    vec![rectangle([source_lo, 0.], [1.3, 0.3])],
                    a,
                    &mut b(),
                )
                .unwrap();
                let second_cell =
                    PolygonSet::from_rings(vec![rectangle([0., 0.3], [0.5, 0.5])], a, &mut b())
                        .unwrap();
                let ownership_before = m::canonical_hash(&(&first_cell, &second_cell)).unwrap();
                let height = 0.2;
                let loss = height * (1. - std::f64::consts::PI / 4.);
                let spacing = policy.width_mm - loss;
                let funded = |cell: &PolygonSet| {
                    let length =
                        (cell.area_mm2(a).unwrap() / spacing / a.quantum_mm).floor() as i64;
                    let flow = exact_flow_spacing(cell, length, a.quantum_mm, &mut b()).unwrap();
                    let width = flow + loss;
                    assert!((1. ..=MAX_SPACING_FACTOR).contains(&(flow / spacing)));
                    (length, width)
                };
                let (first_length, first_width) = funded(&first_cell);
                // Real first-band row: an admissible .2mm phase reaches its
                // entire .3mm band, but its right bottom end-cap leaves a gap.
                let first_end = q.tick(1.13).unwrap();
                let previous = nominal_boundary(
                    &[
                        xy(q.mm(first_end - first_length), 0.2),
                        xy(q.mm(first_end), 0.2),
                    ],
                    first_width,
                );
                assert!(0.2 <= first_width / 2.);
                assert!(
                    (previous.desired_volume_mm3 - first_cell.area_mm2(a).unwrap() * height).abs()
                        < 1e-14
                );
                let previous_before = m::canonical_hash(&previous).unwrap();
                let (length, width) = funded(&second_cell);
                let span = [
                    q.point(xy(0., 0.4)).unwrap(),
                    q.point(xy(0.5, 0.4)).unwrap(),
                ];
                assert!(0.1 <= width / 2.);
                // The left sibling ends at -2.5, so the original midpoint
                // partition is -1.25. The troublesome right corner stays in
                // this candidate's cell; an along-axis split cannot fix it.
                let cell_left = if multiple_spans { -1.25 } else { 0. };
                let cell_lo = ticks(cell_left, 0.3);
                let cell_hi = ticks(1.3, 0.5);
                let broad_lo = ticks(source_lo, 0.06430);
                let broad_hi = ticks(1.3, 0.5);
                let cell_required_lo = ticks(cell_left, 0.06430);
                let band = band_uncovered_by_generated_rows(
                    &source,
                    broad_lo,
                    broad_hi,
                    std::slice::from_ref(&previous),
                    0.,
                    height,
                    &policy,
                    &mut b(),
                )
                .unwrap();
                let corner = q.point(xy(1.29, 0.075)).unwrap();
                assert!(band.contains_point(corner));
                assert!(0.4 - 0.075 > width / 2.);
                let own_required = box_intersection(&band, cell_lo, cell_hi, a, &mut b()).unwrap();
                let broad_required =
                    box_intersection(&band, cell_required_lo, cell_hi, a, &mut b()).unwrap();
                let corrected = candidate_row_requirement(
                    &band,
                    cell_required_lo,
                    cell_hi,
                    q.tick(0.4).unwrap(),
                    width,
                    &policy,
                    &mut b(),
                )
                .unwrap();
                assert!(!corrected.contains_point(corner));
                let allowance =
                    PolygonSet::from_rings(vec![rectangle([-3.3, -0.3], [1.6, 0.8])], a, &mut b())
                        .unwrap();
                let place = |required: &PolygonSet| {
                    funded_center_placement(
                        required,
                        span,
                        [cell_lo, cell_hi],
                        &source,
                        &allowance,
                        length,
                        width,
                        &policy,
                        &mut b(),
                    )
                    .unwrap()
                };
                let baseline = place(&own_required);
                let old = place(&broad_required);
                let fixed = place(&corrected);
                let trim = along(span[1]) - along(span[0]) - length;
                assert_eq!(along(baseline.0[0]), trim / 2);
                assert_eq!(baseline.1, 0.);
                assert_eq!(fixed, baseline);
                assert_ne!(old.0, baseline.0);
                // Independent capsule geometry: the old shift uncovers the
                // opposite own-band corner; fixed funding covers that corner.
                assert!(q.mm(along(old.0[0])).hypot(0.1) > width / 2.);
                assert!(q.mm(along(fixed.0[0])).hypot(0.1) < width / 2.);
                let as_path = |points: [p::Point; 2]| {
                    nominal_boundary(&points.map(|p| [q.mm(p.x), q.mm(p.y)]), width)
                };
                let baseline_path = as_path(baseline.0);
                let old_path = as_path(old.0);
                let fixed_path = as_path(fixed.0);
                let volume = second_cell.area_mm2(a).unwrap() * height;
                for path in [&baseline_path, &old_path, &fixed_path] {
                    assert!((path.desired_volume_mm3 - volume).abs() < 1e-14);
                    assert_eq!(path.bead.width_mm, width);
                }
                let sibling = nominal_boundary(
                    &[
                        xy(-3. + q.mm(trim / 2), 0.4),
                        xy(-3. + q.mm(trim / 2 + length), 0.4),
                    ],
                    width,
                );
                // Re-sweep every actual path at its ACTUAL funded width and
                // compare the entire unchanged stepped source, not the clipped
                // objective. The unavoidable first-band residual must remain.
                let missing = |current: &d::NativePath| {
                    let mut coverage = empty(a);
                    let mut paths = vec![&previous, current];
                    if multiple_spans {
                        paths.push(&sibling);
                    }
                    for path in paths {
                        let mut actual_policy = policy.clone();
                        actual_policy.width_mm = path.bead.width_mm;
                        let sweep = boundary_coverage_for_rows(
                            std::slice::from_ref(path),
                            0.,
                            &actual_policy,
                            &mut b(),
                        )
                        .unwrap();
                        coverage = coverage
                            .boolean(&sweep, BooleanOp::Union, a, &mut b())
                            .unwrap()
                            .polygons;
                    }
                    source
                        .boolean(&coverage, BooleanOp::Difference, a, &mut b())
                        .unwrap()
                        .polygons
                };
                let baseline_missing = missing(&baseline_path);
                let fixed_missing = missing(&fixed_path);
                let old_missing = missing(&old_path);
                assert!(!baseline_missing.regions.is_empty());
                assert_eq!(fixed_missing, baseline_missing);
                let newly_uncovered = old_missing
                    .boolean(&baseline_missing, BooleanOp::Difference, a, &mut b())
                    .unwrap()
                    .polygons;
                assert!(newly_uncovered.area_mm2(a).unwrap() > 0.0001);
                let witness = q.point(xy(0.01, 0.49)).unwrap();
                assert!(old_missing.contains_point(witness));
                assert!(!fixed_missing.contains_point(witness));
                assert_eq!(m::canonical_hash(&source).unwrap(), source_before);
                assert_eq!(m::canonical_hash(&previous).unwrap(), previous_before);
                assert_eq!(
                    m::canonical_hash(&(&first_cell, &second_cell)).unwrap(),
                    ownership_before
                );
            }
        }
    }

    #[test]
    fn candidate_reach_without_neighbors_keeps_original_placement_and_own_band_edges() {
        for axis in [Axis::X, Axis::Y] {
            let policy = FillPolicy {
                width_mm: 0.4,
                nozzle_diameter_mm: 0.4,
                arc_tolerance_mm: 0.001,
                wall_overlap_mm: 0.085,
                phase_mm: 0.,
                overlap_check_step_mm: 0.01,
                axis,
                tool: 0,
                accuracy: AccuracyPolicy::default(),
            };
            let q = Quantizer::new(&policy.accuracy).unwrap();
            let xy = |u: f64, v: f64| if axis == Axis::X { [u, v] } else { [v, u] };
            let ticks = |u: f64, v: f64| {
                let p = q.point(xy(u, v)).unwrap();
                [p.x, p.y]
            };
            // The second case is exact tangency on a decimal grid; rounding
            // must not cut off an already admitted own-band boundary tick.
            for (width, bottom, top, row) in [(0.4, 0.3, 0.5, 0.4), (0.6, 0.2, 0.8, 0.5)] {
                let mut policy = policy.clone();
                policy.width_mm = width;
                let mut points = [[0.1, bottom], [0.9, bottom], [0.9, top], [0.1, top]]
                    .map(|p| q.point(xy(p[0], p[1])).unwrap())
                    .to_vec();
                if axis == Axis::Y {
                    points.reverse();
                }
                let source =
                    PolygonSet::from_rings(vec![p::Ring { points }], &policy.accuracy, &mut b())
                        .unwrap();
                let before = m::canonical_hash(&source).unwrap();
                let lo = ticks(0., bottom);
                let hi = ticks(1., top);
                let broad_lo = ticks(0., 0.);
                let band = band_uncovered_by_generated_rows(
                    &source,
                    broad_lo,
                    hi,
                    &[],
                    0.,
                    0.2,
                    &policy,
                    &mut b(),
                )
                .unwrap();
                let original =
                    box_intersection(&source, lo, hi, &policy.accuracy, &mut b()).unwrap();
                let clipped = candidate_row_requirement(
                    &band,
                    broad_lo,
                    hi,
                    q.tick(row).unwrap(),
                    width,
                    &policy,
                    &mut b(),
                )
                .unwrap();
                assert_eq!(clipped.regions, original.regions);
                let span = [q.point(xy(0., row)).unwrap(), q.point(xy(1., row)).unwrap()];
                let original_placement = funded_span_placement(
                    &original,
                    span,
                    q.tick(1.).unwrap(),
                    width,
                    axis,
                    &[],
                    q.mm(1),
                    &mut b(),
                )
                .unwrap();
                let clipped_placement = funded_span_placement(
                    &clipped,
                    span,
                    q.tick(1.).unwrap(),
                    width,
                    axis,
                    &[],
                    q.mm(1),
                    &mut b(),
                )
                .unwrap();
                assert_eq!(clipped_placement, original_placement);
                assert_eq!(clipped_placement.0, span);
                assert_eq!(m::canonical_hash(&source).unwrap(), before);
                let mut cancelled = b();
                cancelled.cancel();
                assert_eq!(
                    candidate_row_requirement(
                        &band,
                        broad_lo,
                        hi,
                        q.tick(row).unwrap(),
                        width,
                        &policy,
                        &mut cancelled
                    )
                    .unwrap_err()
                    .code,
                    "cancelled"
                );
            }
        }
    }

    #[test]
    fn candidate_reach_keeps_only_gaps_reachable_at_actual_width_and_phase() {
        for axis in [Axis::X, Axis::Y] {
            let policy = FillPolicy {
                width_mm: 0.4,
                nozzle_diameter_mm: 0.4,
                arc_tolerance_mm: 0.001,
                wall_overlap_mm: 0.085,
                phase_mm: 0.,
                overlap_check_step_mm: 0.01,
                axis,
                tool: 0,
                accuracy: AccuracyPolicy::default(),
            };
            let q = Quantizer::new(&policy.accuracy).unwrap();
            let xy = |u: f64, v: f64| if axis == Axis::X { [u, v] } else { [v, u] };
            let ticks = |u: f64, v: f64| {
                let p = q.point(xy(u, v)).unwrap();
                [p.x, p.y]
            };
            let ring = |lo: [f64; 2], hi: [f64; 2]| {
                let mut points = [lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]]
                    .map(|p| q.point(xy(p[0], p[1])).unwrap())
                    .to_vec();
                if axis == Axis::Y {
                    points.reverse();
                }
                p::Ring { points }
            };
            let gap_ring = ring([0.2, 0.189], [0.3, 0.191]);
            let gap =
                PolygonSet::from_rings(vec![gap_ring.clone()], &policy.accuracy, &mut b()).unwrap();
            let required = PolygonSet::from_rings(
                vec![gap_ring, ring([0., 0.3], [1., 0.5])],
                &policy.accuracy,
                &mut b(),
            )
            .unwrap();
            let before = m::canonical_hash(&required).unwrap();
            let witness = q.point(xy(0.25, 0.19)).unwrap();
            // This same preceding gap is unreachable by a .4mm row, reachable
            // by an actual .44mm row, and unreachable again when that wider
            // row moves up. Nominal/max width or a shared phase gives the wrong
            // objective for at least one case. All rows reach their own band.
            for (width, row, reachable) in
                [(0.4, 0.4, false), (0.44, 0.4, true), (0.44, 0.43, false)]
            {
                let clipped = candidate_row_requirement(
                    &required,
                    ticks(0., 0.1),
                    ticks(1., 0.5),
                    q.tick(row).unwrap(),
                    width,
                    &policy,
                    &mut b(),
                )
                .unwrap();
                assert_eq!(clipped.contains_point(witness), reachable);
                // Independently sweep the actual row and check the WHOLE gap,
                // not just the witness or the helper's clipping coordinates.
                let path = nominal_boundary(&[xy(0., row), xy(1., row)], width);
                let mut actual_policy = policy.clone();
                actual_policy.width_mm = width;
                let covered =
                    boundary_coverage_for_rows(&[path], 0., &actual_policy, &mut b()).unwrap();
                let gap_covered = gap
                    .boolean(
                        &covered,
                        BooleanOp::Intersection,
                        &policy.accuracy,
                        &mut b(),
                    )
                    .unwrap()
                    .polygons;
                let gap_missing = gap
                    .boolean(&covered, BooleanOp::Difference, &policy.accuracy, &mut b())
                    .unwrap()
                    .polygons;
                assert_eq!(gap_missing.regions.is_empty(), reachable);
                assert_eq!(gap_covered.regions.is_empty(), !reachable);
                assert_eq!(m::canonical_hash(&required).unwrap(), before);
            }
        }
    }

    #[test]
    fn integer_minimax_matches_all_translations_and_preserves_bounded_cancellation() {
        let a = AccuracyPolicy::default();
        for axis in [Axis::X, Axis::Y] {
            let point = |u, v| {
                if axis == Axis::X {
                    p::Point { x: u, y: v }
                } else {
                    p::Point { x: v, y: u }
                }
            };
            let mut points = vec![point(0, 0), point(13, 0), point(13, 4), point(0, 4)];
            if axis == Axis::Y {
                points.reverse();
            }
            let required = PolygonSet::from_rings(vec![p::Ring { points }], &a, &mut b()).unwrap();
            let span = [point(-3, 2), point(20, 2)];
            let funded = 8;
            let shift =
                minimax_row_shift(&required, span, funded, axis, [0, 15], &mut b()).unwrap();
            // Enumerate the complete small grid independently, including a
            // two-position tie. Distance uses clamping, not the search formula.
            let score = |t: i64| {
                [(0i64, 0i64), (13, 0), (13, 4), (0, 4)]
                    .into_iter()
                    .map(|(x, y)| {
                        let closest = x.clamp(-3 + t, -3 + t + funded);
                        (x - closest).pow(2) + (y - 2).pow(2)
                    })
                    .max()
                    .unwrap()
            };
            let expected = (0..=15i64)
                .min_by_key(|t| (score(*t), t.abs_diff(15 / 2), *t))
                .unwrap();
            assert_eq!(shift, expected);
            assert_eq!(shift, 6);
            assert_eq!(score(shift), score(shift - 1));
            assert_eq!(
                minimax_row_shift(&required, span, funded, axis, [0, 5], &mut b()).unwrap(),
                5,
                "constrained plateau keeps the best admissible position"
            );
            let mut cancelled = b();
            cancelled.cancel();
            assert_eq!(
                minimax_row_shift(&required, span, funded, axis, [0, 15], &mut cancelled)
                    .unwrap_err()
                    .code,
                "cancelled"
            );
        }
    }

    #[test]
    fn translated_row_refuses_boundary_candidate_but_uses_open_center_alternative() {
        let policy = FillPolicy {
            width_mm: 1.,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: AccuracyPolicy::default(),
        };
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let rectangle = |lo: [f64; 2], hi: [f64; 2]| {
            PolygonSet::from_rings(
                vec![p::Ring {
                    points: [[lo[0], lo[1]], [hi[0], lo[1]], hi, [lo[0], hi[1]]]
                        .map(|v| q.point(v).unwrap())
                        .to_vec(),
                }],
                &policy.accuracy,
                &mut b(),
            )
            .unwrap()
        };
        let center = rectangle([0., 0.], [10., 4.]);
        let allowance = rectangle([-1., -1.], [11., 5.]);
        let required = rectangle([8.5, 1.9], [10.49, 2.1]);
        let original = [q.point([2., 2.]).unwrap(), q.point([4., 2.]).unwrap()];
        let full = [q.point([0., 2.]).unwrap(), q.point([10., 2.]).unwrap()];
        let funded = q.tick(2.).unwrap();
        let old = funded_span_placement(
            &required,
            original,
            funded,
            1.,
            Axis::X,
            &[],
            q.mm(1),
            &mut b(),
        )
        .unwrap();
        let on_edge =
            funded_span_placement(&required, full, funded, 1., Axis::X, &[], q.mm(1), &mut b())
                .unwrap();
        assert!(on_edge.1 < old.1);
        assert_eq!(on_edge.0[1], q.point([10., 2.]).unwrap());
        assert!(
            domain::admits_span(on_edge.0, &allowance, 0.5, &policy.accuracy, &mut b()).unwrap()
        );
        let moved = funded_center_placement(
            &required,
            original,
            [[0, 0], [q.tick(10.).unwrap(), q.tick(4.).unwrap()]],
            &center,
            &allowance,
            funded,
            1.,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert!(!endpoints_in_open_center(on_edge.0, &center, &mut b()).unwrap());
        assert!(moved.1 < old.1);
        assert_eq!(moved.2, Some(original));
        assert_eq!(moved.0[1].x, on_edge.0[1].x - 1);
        assert_eq!(moved.0[0].x, on_edge.0[0].x - 1);
        assert_eq!(moved.0[1].x - moved.0[0].x, funded);
        assert!(endpoints_in_open_center(moved.0, &center, &mut b()).unwrap());
        assert!(domain::admits_span(moved.0, &allowance, 0.5, &policy.accuracy, &mut b()).unwrap());
        // No funded placement fits the open interval when it has no slack.
        let full_funded = q.tick(10.).unwrap();
        let unchanged = funded_center_placement(
            &required,
            full,
            [[0, 0], [q.tick(10.).unwrap(), q.tick(4.).unwrap()]],
            &center,
            &allowance,
            full_funded,
            1.,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert_eq!(unchanged.0, full);
        assert_eq!(unchanged.2, None);
        assert!(unchanged.1 > 0.);
        // One existing grid tick inside is valid: no invented distance floor.
        let inside = [
            on_edge.0[0],
            p::Point {
                x: on_edge.0[1].x - 1,
                y: on_edge.0[1].y,
            },
        ];
        assert!(endpoints_in_open_center(inside, &center, &mut b()).unwrap());
        assert!(
            !endpoints_in_open_center([q.point([0., 0.]).unwrap(), inside[1]], &center, &mut b())
                .unwrap()
        );
    }

    #[test]
    fn open_center_minimax_centres_plateau_and_keeps_inward_rounded_endpoints() {
        let policy = FillPolicy {
            width_mm: 1.,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: AccuracyPolicy::default(),
        };
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let rectangle = |lo: [f64; 2], hi: [f64; 2]| {
            PolygonSet::from_rings(
                vec![p::Ring {
                    points: [[lo[0], lo[1]], [hi[0], lo[1]], hi, [lo[0], hi[1]]]
                        .map(|v| q.point(v).unwrap())
                        .to_vec(),
                }],
                &policy.accuracy,
                &mut b(),
            )
            .unwrap()
        };
        let center = rectangle([0., 0.], [10., 4.]);
        let allowance = rectangle([-1., -1.], [11., 5.]);
        let required = PolygonSet::from_rings(
            vec![p::Ring {
                points: [[0., 2.], [2., 2.], [1., 4.]]
                    .map(|v| q.point(v).unwrap())
                    .to_vec(),
            }],
            &policy.accuracy,
            &mut b(),
        )
        .unwrap();
        let original = [q.point([5., 2.]).unwrap(), q.point([7., 2.]).unwrap()];
        let funded = q.tick(2.).unwrap();
        let bounds = [[0, 0], [q.tick(10.).unwrap(), q.tick(4.).unwrap()]];
        let moved = funded_center_placement(
            &required,
            original,
            bounds,
            &center,
            &allowance,
            funded,
            1.,
            &policy,
            &mut b(),
        )
        .unwrap();
        // The peak at (1,4) fixes squared distance=4 for every start in [0,1].
        // The center interval midpoint prefers start4, so its constrained exact
        // minimizer is start1. Start0 ties but lies on the center boundary.
        let boundary_tie = [q.point([0., 2.]).unwrap(), q.point([2., 2.]).unwrap()];
        assert!(!endpoints_in_open_center(boundary_tie, &center, &mut b()).unwrap());
        assert_eq!(
            moved.0,
            [q.point([1., 2.]).unwrap(), q.point([3., 2.]).unwrap()]
        );
        assert_eq!(moved.2, Some(original));
        assert_eq!(
            moved.1, 1.5,
            "nonzero construction deficit remains explicit"
        );
        assert_eq!(
            row_cell_deficit(&required, boundary_tie, 1., &[], q.mm(1), &mut b()).unwrap(),
            moved.1
        );
        assert_eq!(moved.0[1].x - moved.0[0].x, funded);
        assert!(endpoints_in_open_center(moved.0, &center, &mut b()).unwrap());
        assert!(domain::admits_span(moved.0, &allowance, 0.5, &policy.accuracy, &mut b()).unwrap());

        // Sloping edges meet this row at half ticks. Inward ceil/floor has
        // ALREADY put both clip endpoints in the open domain: do not inset
        // them another tick. The useful optimum is the first rounded tick.
        let sloped = PolygonSet::from_rings(
            vec![p::Ring {
                points: [[0, 0], [1000000, 0], [1000001, 400000], [1, 400000]]
                    .map(|[x, y]| p::Point { x, y })
                    .to_vec(),
            }],
            &policy.accuracy,
            &mut b(),
        )
        .unwrap();
        let clipped = clip::rows(
            &sloped,
            Axis::X,
            q.tick(20.).unwrap(),
            q.tick(2.).unwrap(),
            &mut b(),
        )
        .unwrap();
        assert_eq!(
            clipped.spans,
            vec![[
                p::Point { x: 1, y: 200000 },
                p::Point {
                    x: 1000000,
                    y: 200000
                }
            ]]
        );
        for point in clipped.spans[0] {
            assert!(!point_on_center_boundary(point, &sloped, &mut b()).unwrap());
        }
        assert!(endpoints_in_open_center(clipped.spans[0], &sloped, &mut b()).unwrap());
        let left_required = rectangle([-0.49, 1.9], [1.5, 2.1]);
        let fractional = funded_center_placement(
            &left_required,
            original,
            [[0, 0], [1000001, 400000]],
            &sloped,
            &allowance,
            funded,
            1.,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert_eq!(
            fractional.0,
            [
                p::Point { x: 1, y: 200000 },
                p::Point {
                    x: 200001,
                    y: 200000
                }
            ]
        );
        assert_eq!(fractional.2, Some(original));
        assert_eq!(fractional.0[1].x - fractional.0[0].x, funded);
        assert!(fractional.1 > 0.);
        assert!(endpoints_in_open_center(fractional.0, &sloped, &mut b()).unwrap());
        assert!(
            domain::admits_span(fractional.0, &allowance, 0.5, &policy.accuracy, &mut b()).unwrap()
        );
    }

    #[test]
    fn captured_whole_plate_row_translates_with_fixed_funding_and_actual_capsule_admission() {
        // Exact full center/core/allowance from wave78's WHOLE four-slab plate,
        // failing layer0, capture SHA a8ed77db5aaaa456d37edc7eed48ab507b1c9582da9f8a0a87dbbacbc0723122.
        // This locates the observed row6 defect; the original whole-source
        // integration tests remain the full coverage acceptance, unchanged.
        let center: PolygonSet = serde_json::from_str(r#"{"regions":[{"outer":{"points":[{"x":53232,"y":53232},{"x":1346768,"y":53232},{"x":1346768,"y":546768},{"x":1079437,"y":546768},{"x":1074263,"y":547209},{"x":1067949,"y":548959},{"x":1062021,"y":551972},{"x":1056809,"y":556105},{"x":1052522,"y":561191},{"x":1049332,"y":567029},{"x":1047366,"y":573382},{"x":1046768,"y":579338},{"x":1046768,"y":946768},{"x":53232,"y":946768}]},"holes":[{"points":[{"x":346768,"y":279338},{"x":346768,"y":620563},{"x":347209,"y":625737},{"x":348959,"y":632051},{"x":351972,"y":637979},{"x":356105,"y":643191},{"x":361191,"y":647478},{"x":367029,"y":650668},{"x":373382,"y":652634},{"x":379338,"y":653232},{"x":720563,"y":653232},{"x":725737,"y":652791},{"x":732051,"y":651041},{"x":737979,"y":648028},{"x":743191,"y":643895},{"x":747478,"y":638809},{"x":750668,"y":632971},{"x":752634,"y":626618},{"x":753232,"y":620662},{"x":753232,"y":279437},{"x":752791,"y":274263},{"x":751041,"y":267949},{"x":748028,"y":262021},{"x":743895,"y":256809},{"x":738809,"y":252522},{"x":732971,"y":249332},{"x":726618,"y":247366},{"x":720662,"y":246768},{"x":379437,"y":246768},{"x":374263,"y":247209},{"x":367949,"y":248959},{"x":362021,"y":251972},{"x":356809,"y":256105},{"x":352522,"y":261191},{"x":349332,"y":267029},{"x":347366,"y":273382}]}]}],"quantum_mm":1e-05,"boundary_error_bound_mm":0.00228242045984461}"#).unwrap();
        let core: PolygonSet = serde_json::from_str(r#"{"regions":[{"outer":{"points":[{"x":71086,"y":71086},{"x":1328914,"y":71086},{"x":1328914,"y":528914},{"x":1078677,"y":528914},{"x":1071093,"y":529561},{"x":1061456,"y":532232},{"x":1052332,"y":536869},{"x":1044312,"y":543229},{"x":1037715,"y":551056},{"x":1032806,"y":560039},{"x":1029780,"y":569815},{"x":1028914,"y":578444},{"x":1028914,"y":928914},{"x":71086,"y":928914}]},"holes":[{"points":[{"x":328914,"y":278444},{"x":328914,"y":621323},{"x":329561,"y":628907},{"x":332232,"y":638544},{"x":336869,"y":647668},{"x":343229,"y":655688},{"x":351056,"y":662285},{"x":360039,"y":667194},{"x":369815,"y":670220},{"x":378444,"y":671086},{"x":721323,"y":671086},{"x":728907,"y":670439},{"x":738544,"y":667768},{"x":747668,"y":663131},{"x":755688,"y":656771},{"x":762285,"y":648944},{"x":767194,"y":639961},{"x":770220,"y":630185},{"x":771086,"y":621556},{"x":771086,"y":278677},{"x":770439,"y":271093},{"x":767768,"y":261456},{"x":763131,"y":252332},{"x":756771,"y":244312},{"x":748944,"y":237715},{"x":739961,"y":232806},{"x":730185,"y":229780},{"x":721556,"y":228914},{"x":378677,"y":228914},{"x":371093,"y":229561},{"x":361456,"y":232232},{"x":352332,"y":236869},{"x":344312,"y":243229},{"x":337715,"y":251056},{"x":332806,"y":260039},{"x":329780,"y":269815}]}]}],"quantum_mm":1e-05,"boundary_error_bound_mm":0.0022820531393341575}"#).unwrap();
        let allowance: PolygonSet = serde_json::from_str(r#"{"regions":[{"outer":{"points":[{"x":0,"y":0},{"x":27006,"y":0},{"x":27279,"y":6405},{"x":17855,"y":7208},{"x":15305,"y":7915},{"x":12999,"y":9087},{"x":10968,"y":10697},{"x":9304,"y":12672},{"x":8058,"y":14951},{"x":7293,"y":17423},{"x":6300,"y":27324},{"x":0,"y":27008}]},"holes":[]},{"outer":{"points":[{"x":0,"y":972993},{"x":6405,"y":972721},{"x":7208,"y":982144},{"x":7915,"y":984694},{"x":9087,"y":987000},{"x":10697,"y":989031},{"x":12672,"y":990695},{"x":14951,"y":991941},{"x":17423,"y":992706},{"x":27324,"y":993700},{"x":27009,"y":1000000},{"x":0,"y":1000000}]},"holes":[]},{"outer":{"points":[{"x":33000,"y":33000},{"x":1367000,"y":33000},{"x":1367000,"y":567000},{"x":1080302,"y":567000},{"x":1077855,"y":567208},{"x":1075305,"y":567915},{"x":1072999,"y":569087},{"x":1070968,"y":570697},{"x":1069304,"y":572672},{"x":1068058,"y":574951},{"x":1067293,"y":577423},{"x":1067000,"y":580350},{"x":1067000,"y":967000},{"x":33000,"y":967000}]},"holes":[{"points":[{"x":367000,"y":280350},{"x":367000,"y":619698},{"x":367208,"y":622144},{"x":367915,"y":624694},{"x":369087,"y":627000},{"x":370697,"y":629031},{"x":372672,"y":630695},{"x":374951,"y":631941},{"x":377423,"y":632706},{"x":380350,"y":633000},{"x":719698,"y":633000},{"x":722144,"y":632791},{"x":724694,"y":632084},{"x":727000,"y":630912},{"x":729031,"y":629302},{"x":730695,"y":627327},{"x":731941,"y":625048},{"x":732706,"y":622576},{"x":733000,"y":619649},{"x":733000,"y":280301},{"x":732791,"y":277855},{"x":732084,"y":275305},{"x":730912,"y":272999},{"x":729302,"y":270968},{"x":727327,"y":269304},{"x":725048,"y":268058},{"x":722576,"y":267293},{"x":719650,"y":267000},{"x":380302,"y":267000},{"x":377855,"y":267208},{"x":375305,"y":267915},{"x":372999,"y":269087},{"x":370968,"y":270697},{"x":369304,"y":272672},{"x":368058,"y":274951},{"x":367293,"y":277423}]}]},{"outer":{"points":[{"x":1072721,"y":993595},{"x":1082144,"y":992791},{"x":1084694,"y":992084},{"x":1087000,"y":990912},{"x":1089031,"y":989302},{"x":1090695,"y":987327},{"x":1091941,"y":985048},{"x":1092706,"y":982576},{"x":1093700,"y":972676},{"x":1100000,"y":972991},{"x":1100000,"y":1000000},{"x":1072994,"y":1000000}]},"holes":[]},{"outer":{"points":[{"x":1372676,"y":6300},{"x":1372991,"y":0},{"x":1400000,"y":0},{"x":1400000,"y":27006},{"x":1393595,"y":27279},{"x":1392791,"y":17855},{"x":1392084,"y":15305},{"x":1390912,"y":12999},{"x":1389302,"y":10968},{"x":1387327,"y":9304},{"x":1385048,"y":8058},{"x":1382576,"y":7293}]},"holes":[]},{"outer":{"points":[{"x":1372721,"y":593595},{"x":1382144,"y":592791},{"x":1384694,"y":592084},{"x":1387000,"y":590912},{"x":1389031,"y":589302},{"x":1390695,"y":587327},{"x":1391941,"y":585048},{"x":1392706,"y":582576},{"x":1393700,"y":572676},{"x":1400000,"y":572991},{"x":1400000,"y":600000},{"x":1372994,"y":600000}]},"holes":[]}],"quantum_mm":1e-05,"boundary_error_bound_mm":0.0023141401532815304}"#).unwrap();
        let policy = FillPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.07,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: AccuracyPolicy::default(),
        };
        let q = Quantizer::new(&policy.accuracy).unwrap();
        assert_eq!(
            m::canonical_hash(&core).unwrap(),
            "7b7fb41ef1feb4d1e7457a18d63603108cf2f852280351b5e17c77c02d2f0891"
        );
        assert_eq!(
            m::canonical_hash(&center).unwrap(),
            "dd3295e3ebcc55cfa8ad62e50ac6cefc4f7182705e265d89caf3bb8d190a398a"
        );
        assert_eq!(
            m::canonical_hash(&allowance).unwrap(),
            "e1a1c527577d17e6350919e66281b6dff05522b188df40c559523db36a54a176"
        );
        let boundary: Vec<_> = center
            .rings()
            .map(|ring| {
                let mut xy: Vec<_> = ring.points.iter().map(|p| [q.mm(p.x), q.mm(p.y)]).collect();
                xy.push(xy[0]);
                nominal_boundary(&xy, policy.width_mm)
            })
            .collect();
        let contour =
            boundary_coverage_for_rows(&boundary, 0.00229242045984461, &policy, &mut b()).unwrap();
        let remainder = core
            .boolean(&contour, BooleanOp::Difference, &policy.accuracy, &mut b())
            .unwrap()
            .polygons;
        let cell_bounds = [[71086, 228914], [550046, 266414]];
        let required = box_intersection(
            &remainder,
            cell_bounds[0],
            cell_bounds[1],
            &policy.accuracy,
            &mut b(),
        )
        .unwrap();
        let original = [
            p::Point {
                x: 71086,
                y: 245857,
            },
            p::Point {
                x: 342096,
                y: 245857,
            },
        ];
        let funded = 271010;
        let width = 0.4200834694569629;
        let old = funded_span_placement(
            &required,
            original,
            funded,
            width,
            Axis::X,
            &[],
            q.mm(1),
            &mut b(),
        )
        .unwrap();
        assert_eq!(old.0, original);
        assert!(old.1 > 0., "actual core span has no translation room");
        let moved = funded_center_placement(
            &required,
            original,
            cell_bounds,
            &center,
            &allowance,
            funded,
            width,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert!(moved.1 < old.1);
        // Exact minimax of the actual wave80 required polygon (16 vertices):
        // five old fallback shifts missed this 9517-tick solution entirely.
        assert_eq!(moved.0[0].x, 80603);
        assert_eq!(moved.0[1].x, 351613);
        assert!(
            moved.1 > 0.,
            "remaining nominal deficit is not called coverage"
        );
        assert!(moved.0[0].x > original[0].x);
        assert_eq!(moved.2, Some(original));
        assert!(endpoints_in_open_center(moved.0, &center, &mut b()).unwrap());
        assert_eq!(moved.0[1].x - moved.0[0].x, funded);
        assert_eq!(moved.0[0].y, original[0].y);
        assert_eq!(moved.0[1].y, original[1].y);
        assert!(
            domain::admits_span(moved.0, &allowance, width / 2., &policy.accuracy, &mut b())
                .unwrap()
        );
        let witness = q.point([3.5803, 2.31419]).unwrap();
        assert!(core.contains_point(witness));
        let gap = |span: [p::Point; 2]| {
            let x = witness.x.clamp(span[0].x, span[1].x);
            q.mm(witness.x - x).hypot(q.mm(witness.y - span[0].y)) - width / 2.
        };
        assert!(gap(original) > 0.0049);
        assert!(gap(moved.0) < 0.);
        let length = q.mm(funded);
        let area = 0.2 * (width - 0.2) + std::f64::consts::PI * 0.2 * 0.2 / 4.;
        let row = nominal_boundary(&moved.0.map(|p| [q.mm(p.x), q.mm(p.y)]), width);
        assert!((row.desired_volume_mm3 - length * area).abs() < 1e-12);
        assert!((row.desired_volume_mm3 - 0.20442994462).abs() < 1e-12);

        // No extra center band: keep the old useful row and its honest gap.
        let constrained = funded_center_placement(
            &required,
            original,
            cell_bounds,
            &core,
            &allowance,
            funded,
            width,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert_eq!((constrained.0, constrained.1), old);
        assert_eq!(constrained.2, None);
        // Actual center identity is not sufficient to allow the wider capsule.
        // This synthetic adverse narrows only admission, not funding/required.
        let narrow = PolygonSet::from_rings(
            vec![p::Ring {
                points: [[0., 0.], [3.635, 0.], [3.635, 10.], [0., 10.]]
                    .map(|p| q.point(p).unwrap())
                    .to_vec(),
            }],
            &policy.accuracy,
            &mut b(),
        )
        .unwrap();
        assert!(
            domain::admits_span(original, &narrow, width / 2., &policy.accuracy, &mut b()).unwrap()
        );
        assert!(
            !domain::admits_span(moved.0, &narrow, width / 2., &policy.accuracy, &mut b()).unwrap()
        );
        let refused = funded_center_placement(
            &required,
            original,
            cell_bounds,
            &center,
            &narrow,
            funded,
            width,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert_eq!((refused.0, refused.1), old);
        assert_eq!(refused.2, None);
        let mut cancelled = b();
        cancelled.cancel();
        assert_eq!(
            funded_center_placement(
                &required,
                original,
                cell_bounds,
                &center,
                &allowance,
                funded,
                width,
                &policy,
                &mut cancelled,
            )
            .unwrap_err()
            .code,
            "cancelled"
        );
    }

    #[test]
    fn corner_construction_keeps_signed_ownership_and_actual_extra_material_separate() {
        // Analytic polygon/material accounting only, not a coverage or physical
        // fixture. Actual emitted XY and rounded-section volume fund the tips.
        let a = AccuracyPolicy::default();
        let q = Quantizer::new(&a).unwrap();
        let polygon = |xy: &[[f64; 2]]| {
            PolygonSet::from_rings(
                vec![p::Ring {
                    points: xy.iter().map(|xy| q.point(*xy).unwrap()).collect(),
                }],
                &a,
                &mut b(),
            )
            .unwrap()
        };
        let target = polygon(&[[0., 0.], [4., 0.], [4., 6.], [0., 6.]]);
        let policy = FillPolicy {
            width_mm: 0.36 + 0.2 * (1. - std::f64::consts::PI / 4.),
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: a.clone(),
        };
        let spacing = 0.36;
        let height = 0.2;
        let base = domain::domain(
            &target,
            &target,
            0.2,
            &CenterRule::DirectTargetInset,
            0.,
            &a,
            &mut Vec::new(),
            &mut b(),
        )
        .unwrap();
        let core = domain::domain(
            &target,
            &target,
            0.2,
            &CenterRule::DirectTargetInset,
            spacing / 2.,
            &a,
            &mut Vec::new(),
            &mut b(),
        )
        .unwrap();
        let points = [
            [0.2, 1.1],
            [0.18, 0.18],
            [1.1, 0.2],
            [2.9, 0.2],
            [3.82, 0.18],
            [3.8, 1.1],
            [3.8, 4.9],
            [3.82, 5.82],
            [2.9, 5.8],
            [1.1, 5.8],
            [0.18, 5.82],
            [0.2, 4.9],
        ];
        let center = polygon(&points);
        let envelope =
            ownership_envelope(&center, spacing, &policy, &mut Vec::new(), &mut b()).unwrap();
        let mut closed = points.to_vec();
        closed.push(points[0]);
        let boundary = nominal_boundary(&closed, policy.width_mm);
        let actual_length: f64 = closed
            .windows(2)
            .map(|pair| (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]))
            .sum();
        let base_length: f64 = base
            .rings()
            .map(|ring| {
                ring.points
                    .iter()
                    .zip(ring.points.iter().cycle().skip(1))
                    .map(|(a, z)| (q.mm(z.x) - q.mm(a.x)).hypot(q.mm(z.y) - q.mm(a.y)))
                    .sum::<f64>()
            })
            .sum();
        let row_volume = core.area_mm2(&a).unwrap() * height;
        let balance = corner_construction_balance(
            &target,
            &target,
            0.2,
            &CenterRule::DirectTargetInset,
            &core,
            &envelope,
            std::slice::from_ref(&boundary),
            row_volume,
            spacing,
            height,
            &policy,
            &mut b(),
        )
        .unwrap();
        let expected_delta =
            envelope.area_mm2(&a).unwrap() - core.area_mm2(&a).unwrap() - spacing * actual_length;
        assert!(
            expected_delta.abs() > 1e-4,
            "construction discrepancy must remain visible"
        );
        assert!((expected_delta - balance.area_difference_mm2).abs() < 1e-12);
        assert!(balance.additional_contour_volume_mm3 > 0.);
        assert!(
            (balance.additional_contour_volume_mm3
                - (actual_length - base_length) * spacing * height)
                .abs()
                < 1e-12
        );
        let raw =
            boundary.desired_volume_mm3 + row_volume - envelope.area_mm2(&a).unwrap() * height;
        assert!(
            raw.abs() > 1e-4,
            "raw material/ownership mismatch is not erased"
        );
        assert!((raw + balance.area_difference_mm2 * height).abs() < 1e-12);
        assert!(balance.base_resolved());
        assert!(
            (base_length * spacing * height + balance.additional_contour_volume_mm3
                - boundary.desired_volume_mm3)
                .abs()
                < 1e-12
        );

        // A forged smaller core makes the corrected expanded equation appear
        // balanced if its rows fund only that smaller core. The ORIGINAL base
        // construction gate must still refuse that lost material; no signed
        // construction allowance may cancel this defect.
        let wrong_core = core
            .offset(-0.1, p::OffsetJoin::Miter { limit: 2. }, &a, &mut b())
            .unwrap()
            .polygons;
        let short_rows = wrong_core.area_mm2(&a).unwrap() * height;
        let wrong = corner_construction_balance(
            &target,
            &target,
            0.2,
            &CenterRule::DirectTargetInset,
            &wrong_core,
            &envelope,
            std::slice::from_ref(&boundary),
            short_rows,
            spacing,
            height,
            &policy,
            &mut b(),
        )
        .unwrap();
        let apparent = boundary.desired_volume_mm3 + short_rows
            - envelope.area_mm2(&a).unwrap() * height
            + wrong.area_difference_mm2 * height;
        assert!(apparent.abs() < 1e-12);
        assert!(
            !wrong.base_resolved(),
            "independent original allocation gate must refuse"
        );
        assert!(wrong.base_volume_difference_mm3.abs() > wrong.base_numeric_volume_bound_mm3);

        // Missing funded row material is also refused without modifying core.
        let omitted = corner_construction_balance(
            &target,
            &target,
            0.2,
            &CenterRule::DirectTargetInset,
            &core,
            &envelope,
            std::slice::from_ref(&boundary),
            0.,
            spacing,
            height,
            &policy,
            &mut b(),
        )
        .unwrap();
        assert!(!omitted.base_resolved());
    }

    #[test]
    fn narrow_endpoint_interval_preserves_funded_length_and_checks_every_corner() {
        let a = AccuracyPolicy::default();
        let q = Quantizer::new(&a).unwrap();
        for axis in [Axis::X, Axis::Y] {
            let point = |x: f64, y: f64| {
                q.point(if axis == Axis::X { [x, y] } else { [y, x] })
                    .unwrap()
            };
            let corners = [
                [0.185, -0.199],
                [0.89, -0.199],
                [0.89, 0.199],
                [0.185, 0.199],
            ];
            let mut points: Vec<_> = corners.iter().map(|p| point(p[0], p[1])).collect();
            if axis == Axis::Y {
                points.reverse();
            }
            let required = PolygonSet::from_rings(vec![p::Ring { points }], &a, &mut b()).unwrap();
            let span = [point(0., 0.), point(1., 0.)];
            let funded = q.tick(0.7).unwrap();
            // All five old endpoint candidates miss an actual corner. Only a
            // narrower interval of translations covers this entire polygon.
            for shift in [0., 0.075, 0.15, 0.225, 0.3] {
                let candidate = [point(shift, 0.), point(shift + 0.7, 0.)];
                assert!(
                    row_cell_deficit(&required, candidate, 0.4, &[], a.quantum_mm, &mut b())
                        .unwrap()
                        > 0.
                );
            }
            let (placed, deficit) = funded_span_placement(
                &required,
                span,
                funded,
                0.4,
                axis,
                &[],
                a.quantum_mm,
                &mut b(),
            )
            .unwrap();
            assert_eq!(deficit, 0.);
            let along = |p: p::Point| if axis == Axis::X { p.x } else { p.y };
            assert_eq!(along(placed[1]) - along(placed[0]), funded);
            assert!(along(placed[0]) >= along(span[0]));
            assert!(along(placed[1]) <= along(span[1]));
            let start = q.mm(along(placed[0]));
            let end = q.mm(along(placed[1]));
            for [x, y] in corners {
                let nearest = x.clamp(start, end);
                assert!((x - nearest).hypot(y) <= 0.2);
            }
            // Height/width and funded segment length are unaltered; the rule
            // changes only position and cannot mint line-based material.
            let h = 0.2;
            let section = h * (0.4 - h) + std::f64::consts::PI * h * h / 4.;
            assert_eq!(
                q.mm(along(placed[1]) - along(placed[0])) * section,
                q.mm(funded) * section
            );
            let (_, too_narrow) = funded_span_placement(
                &required,
                span,
                funded,
                0.39,
                axis,
                &[],
                a.quantum_mm,
                &mut b(),
            )
            .unwrap();
            assert!(too_narrow > 0.003);
        }
    }

    #[test]
    fn actual_contour_remainder_requires_the_whole_interior_polygon_to_fit_the_row() {
        let a = AccuracyPolicy::default();
        let q = Quantizer::new(&a).unwrap();
        let xy = [[0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.]];
        let cell = PolygonSet::from_rings(
            vec![p::Ring {
                points: xy[..4].iter().map(|v| q.point(*v).unwrap()).collect(),
            }],
            &a,
            &mut b(),
        )
        .unwrap();
        let boundary = [nominal_boundary(&xy, 0.4)];
        let policy = FillPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.07,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: a.clone(),
        };
        let footprint = boundary_coverage_for_rows(&boundary, 0., &policy, &mut b()).unwrap();
        let required = cell
            .boolean(&footprint, BooleanOp::Difference, &a, &mut b())
            .unwrap()
            .polygons;
        assert!(required.contains_point(q.point([0.5, 0.25]).unwrap()));
        assert!(!required.contains_point(q.point([0.5, 0.1]).unwrap()));
        let row = [q.point([0., 0.5]).unwrap(), q.point([1., 0.5]).unwrap()];
        // Actual contour subtraction exposes the whole .2..8 interior square.
        // Its vertices, not finitely spaced rays, govern row containment.
        let gap = row_cell_deficit(&required, row, 0.4, &[], a.quantum_mm, &mut b()).unwrap();
        assert!((gap - 0.1).abs() < a.quantum_mm);
        // This independent analytic containment is positive for all points:
        // remaining x is inside the segment and remaining |y-.5| <=.3.
        let (placed, positive) = funded_span_placement(
            &required,
            row,
            q.tick(1.).unwrap(),
            0.61,
            Axis::X,
            &[],
            a.quantum_mm,
            &mut b(),
        )
        .unwrap();
        assert_eq!(placed, row);
        assert_eq!(positive, 0.);
        for ring in required.rings() {
            for point in &ring.points {
                assert!((0.2 - a.quantum_mm..=0.8 + a.quantum_mm).contains(&q.mm(point.x)));
                assert!((q.mm(point.y) - 0.5).abs() <= 0.3 + a.quantum_mm);
            }
        }
        // Neither a changed width nor this construction helper may erase the
        // true unfilled product: the final source/coverage audit still owns it.
        assert!(cell.contains_point(q.point([0.5, 0.25]).unwrap()));
        assert_eq!(boundary[0].bead.width_mm, 0.4);
    }
    #[test]
    fn cell_edge_coverage_cannot_hide_an_interior_contour_to_endcap_gap() {
        let a = AccuracyPolicy::default();
        let q = Quantizer::new(&a).unwrap();
        let xy = [[0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.]];
        let cell = PolygonSet::from_rings(
            vec![p::Ring {
                points: xy[..4].iter().map(|v| q.point(*v).unwrap()).collect(),
            }],
            &a,
            &mut b(),
        )
        .unwrap();
        let boundary = [nominal_boundary(&xy, 0.4)];
        // Every cell edge is ON an actual contour. Nevertheless the interior
        // point (0.5,0.25) is 0.05mm outside BOTH nominal footprints.
        let row = [q.point([0., 0.5]).unwrap(), q.point([1., 0.5]).unwrap()];
        let gap = row_cell_deficit(&cell, row, 0.4, &boundary, a.quantum_mm, &mut b()).unwrap();
        assert!((gap - 0.05).abs() < 1e-12);
        // A wider, explicitly declared row closes both strips. This is a
        // geometric score case, not a claim that extra width is freely funded.
        assert_eq!(
            row_cell_deficit(&cell, row, 0.6, &boundary, a.quantum_mm, &mut b()).unwrap(),
            0.
        );
    }
    #[test]
    fn funded_endpoint_translation_closes_unbacked_end_without_adding_line_volume() {
        let a = AccuracyPolicy::default();
        let q = Quantizer::new(&a).unwrap();
        let cell = PolygonSet::from_rings(
            vec![p::Ring {
                points: [[0., 0.], [1.3, 0.], [1.3, 0.3], [0., 0.3]]
                    .into_iter()
                    .map(|v| q.point(v).unwrap())
                    .collect(),
            }],
            &a,
            &mut b(),
        )
        .unwrap();
        let boundary = [nominal_boundary(&[[1.3, 0.], [1.3, 0.3]], 0.4)];
        let span = [q.point([0., 0.15]).unwrap(), q.point([1.3, 0.15]).unwrap()];
        let funded = q.tick(0.93).unwrap();
        let height = 0.2;
        let spacing = cell.area_mm2(&a).unwrap() / q.mm(funded);
        let width = spacing + height * (1. - std::f64::consts::PI / 4.);
        let nominal_spacing = 0.4 - height * (1. - std::f64::consts::PI / 4.);
        assert!((1. ..=1.2).contains(&(spacing / nominal_spacing)));
        let symmetric = [
            q.point([0.185, 0.15]).unwrap(),
            q.point([1.115, 0.15]).unwrap(),
        ];
        assert!(
            row_cell_deficit(&cell, symmetric, width, &boundary, a.quantum_mm, &mut b()).unwrap()
                > 0.005
        );
        let (placed, gap) = funded_span_placement(
            &cell,
            span,
            funded,
            width,
            Axis::X,
            &boundary,
            a.quantum_mm,
            &mut b(),
        )
        .unwrap();
        assert_eq!(placed, [span[0], q.point([0.93, 0.15]).unwrap()]);
        assert_eq!(gap, 0.);
        assert_eq!(placed[1].x - placed[0].x, funded);
        assert_eq!(symmetric[1].x - symmetric[0].x, funded);
        let volume = q.mm(funded) * height * (width - height * (1. - std::f64::consts::PI / 4.));
        assert!((volume - cell.area_mm2(&a).unwrap() * height).abs() < 1e-14);
        // Independent full-cell geometry: the vertical contour covers the
        // final radius-wide strip. The farthest corner of the remaining
        // rectangle is inside the funded horizontal row's rounded endcap.
        let top = q.mm(cell.regions[0]
            .outer
            .points
            .iter()
            .map(|p| p.y)
            .max()
            .unwrap());
        let row_y = q.mm(placed[0].y);
        let dy = row_y.max(top - row_y);
        let dx = boundary[0].points[0].0[0] - boundary[0].bead.width_mm / 2. - q.mm(placed[1].x);
        assert!(dy < width / 2.);
        assert!(dx.hypot(dy) < width / 2.);
        assert_eq!(
            funded_span_placement(
                &cell,
                span,
                q.tick(1.4).unwrap(),
                width,
                Axis::X,
                &boundary,
                a.quantum_mm,
                &mut b()
            )
            .unwrap_err()
            .code,
            "fill_volume_accounting"
        );
    }
    #[test]
    fn equal_exact_cell_pitches_share_one_width_representation() {
        let a = AccuracyPolicy::default();
        let mut values = Vec::new();
        for length in [37_031, 193_721, 987_653] {
            let cell = PolygonSet::from_rings(
                vec![p::Ring {
                    points: vec![
                        p::Point { x: 0, y: 0 },
                        p::Point { x: length, y: 0 },
                        p::Point {
                            x: length,
                            y: 37_859,
                        },
                        p::Point { x: 0, y: 37_859 },
                    ],
                }],
                &a,
                &mut b(),
            )
            .unwrap();
            let spacing = exact_flow_spacing(&cell, length, a.quantum_mm, &mut b()).unwrap();
            values.push(spacing.to_bits());
            let funded = length as f64 * a.quantum_mm * spacing;
            assert!(
                (funded - cell.area_mm2(&a).unwrap()).abs() < 64. * f64::EPSILON * funded.max(1.)
            );
        }
        assert!(values.iter().all(|v| *v == values[0]));
        assert_eq!(f64::from_bits(values[0]), 37_859f64 * a.quantum_mm);
    }
    #[test]
    fn representative_score_checks_cell_edges_and_can_choose_the_lower_deficit_row() {
        let a = AccuracyPolicy::default();
        let q = Quantizer::new(&a).unwrap();
        let cell = PolygonSet::from_rings(
            vec![p::Ring {
                points: [[0., 0.], [10., 0.], [10., 1.], [0., 1.]]
                    .into_iter()
                    .map(|p| q.point(p).unwrap())
                    .collect(),
            }],
            &a,
            &mut b(),
        )
        .unwrap();
        let row = |y: f64| [q.point([0., y]).unwrap(), q.point([10., y]).unwrap()];
        let displaced =
            row_cell_deficit(&cell, row(0.2), 1.2, &[], a.quantum_mm, &mut b()).unwrap();
        let centered = row_cell_deficit(&cell, row(0.5), 1.2, &[], a.quantum_mm, &mut b()).unwrap();
        assert!((displaced - 0.2).abs() < 16. * f64::EPSILON);
        assert_eq!(centered, 0.);
        // This score is NOT the final coverage gate. A too-short row keeps a
        // witnessed endpoint deficit even at the preferred transverse phase.
        let shortened = [q.point([1., 0.5]).unwrap(), q.point([9., 0.5]).unwrap()];
        let deficit = row_cell_deficit(&cell, shortened, 1.2, &[], a.quantum_mm, &mut b()).unwrap();
        assert!((deficit - (1.25f64.sqrt() - 0.6)).abs() < 16. * f64::EPSILON);
    }
    #[test]
    fn ownership_envelope_uses_retained_contours_without_resurrecting_small_target_island() {
        let a = AccuracyPolicy::default();
        let q = Quantizer::new(&a).unwrap();
        let rect = |lo: [f64; 2], hi: [f64; 2]| p::Ring {
            points: [[lo[0], lo[1]], [hi[0], lo[1]], hi, [lo[0], hi[1]]]
                .into_iter()
                .map(|p| q.point(p).unwrap())
                .collect(),
        };
        let target = PolygonSet::from_rings(
            vec![rect([0., 0.], [10., 10.]), rect([20., 0.], [20.02, 0.02])],
            &a,
            &mut b(),
        )
        .unwrap();
        let original = hash(&target, &mut b()).unwrap();
        let center = target
            .offset(-0.2, p::OffsetJoin::Miter { limit: 2. }, &a, &mut b())
            .unwrap()
            .polygons;
        assert_eq!(center.regions.len(), 1);
        let policy = FillPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: a.clone(),
        };
        let envelope =
            ownership_envelope(&center, 0.36, &policy, &mut Vec::new(), &mut b()).unwrap();
        assert_eq!(envelope.regions.len(), 1);
        assert!(envelope.contains_point(q.point([5., 5.]).unwrap()));
        assert!(!envelope.contains_point(q.point([20.01, 0.01]).unwrap()));
        assert_eq!(hash(&target, &mut b()).unwrap(), original);
        assert_eq!(target.regions.len(), 2);
        assert!(domain::subset(&envelope, &target, &mut b()).unwrap());
    }
    #[test]
    fn independently_snapped_cell_areas_need_a_local_rounding_bound_not_float_equality() {
        let a = AccuracyPolicy::default();
        let triangle = PolygonSet::from_rings(
            vec![p::Ring {
                points: vec![
                    p::Point { x: 0, y: 0 },
                    p::Point {
                        x: 500_000,
                        y: 300_000,
                    },
                    p::Point { x: 0, y: 600_000 },
                ],
            }],
            &a,
            &mut b(),
        )
        .unwrap();
        // The exact crossing is x=500000/3 ticks. Both integer clips must
        // represent that noninteger intersection; source remains unchanged.
        let low = box_intersection(&triangle, [0, 0], [500_000, 100_000], &a, &mut b()).unwrap();
        let high =
            box_intersection(&triangle, [0, 100_000], [500_000, 600_000], &a, &mut b()).unwrap();
        let difference =
            low.area_mm2(&a).unwrap() + high.area_mm2(&a).unwrap() - triangle.area_mm2(&a).unwrap();
        assert!(
            difference.abs() > 1e-9,
            "a real rational crossing, not roundoff in summation"
        );
        let bound = partition_rounding_bound(&low, triangle.boundary_error_bound_mm, &mut b())
            .unwrap()
            + partition_rounding_bound(&high, triangle.boundary_error_bound_mm, &mut b()).unwrap();
        assert!(difference.abs() <= bound);
        assert!(
            bound < 0.002,
            "only new clipping error, not a manufacturing-area tolerance"
        );
        assert!((triangle.area_mm2(&a).unwrap() - 15.).abs() < 16. * f64::EPSILON * 15.);
    }
    #[test]
    fn actual_classic_overlap_capture_is_a_spacing_reference_not_width_percentage() {
        assert_eq!(
            reference_fraction(REFERENCE_SETTINGS, &mut b()).unwrap(),
            0.15
        );
        for source in [
            r#"{"values":{"wall_generator":"arachne","infill_wall_overlap":"15%"}}"#,
            r#"{"values":{"wall_generator":"classic","infill_wall_overlap":"0.4"}}"#,
            r#"{"values":{"wall_generator":"classic","infill_wall_overlap":"NaN%"}}"#,
        ] {
            assert_eq!(
                reference_fraction(source, &mut b()).unwrap_err().code,
                "fill_overlap_source"
            );
        }
    }
    #[test]
    fn rectangular_adjustment_keeps_positive_below_source_cap_and_refuses_above() {
        let policy = FillPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.09,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: AccuracyPolicy::default(),
        };
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let rectangle = |lo: [f64; 2], hi: [f64; 2]| {
            PolygonSet::from_rings(
                vec![p::Ring {
                    points: [[lo[0], lo[1]], [hi[0], lo[1]], hi, [lo[0], hi[1]]]
                        .into_iter()
                        .map(|v| q.point(v).unwrap())
                        .collect(),
                }],
                &policy.accuracy,
                &mut b(),
            )
            .unwrap()
        };
        let spacing = 0.4 - 0.2 * (1. - std::f64::consts::PI / 4.);
        for factor in [1.199, 1.201] {
            let extent = spacing * (1. + factor);
            let center = rectangle([0., 0.], [10., extent]);
            let allowance = rectangle([-1., -1.], [11., extent + 1.]);
            let outcome =
                rectangle_layout(&center, &allowance, &center, 0.2, &policy, &mut b()).unwrap();
            match outcome {
                RectangleAttempt::Ready(layout) => {
                    assert!(factor < 1.2);
                    assert_eq!(layout.accounting.row_count, 1);
                    assert!(layout.accounting.row_pitch_mm >= spacing);
                    assert!(layout.accounting.row_pitch_mm <= 1.2 * spacing);
                    assert!((layout.accounting.spacing_adjustment_factor - factor).abs() < 0.0001);
                    assert_eq!(layout.accounting.maximum_spacing_adjustment_factor, 1.2);
                }
                RectangleAttempt::WidthLimited {
                    factor: actual,
                    point_mm,
                } => {
                    assert!(factor > 1.2);
                    assert!(actual > 1.2);
                    assert!(point_mm.iter().all(|v| v.is_finite()));
                }
                RectangleAttempt::Other => panic!("analytic rectangle lost its bounded layout"),
            }
        }
    }
    #[test]
    fn rejected_branch_construction_keeps_original_fill_result_bytes() {
        let resources = m::ResourceBudget {
            memory_bytes: 512 * 1024 * 1024,
            wall_time_seconds: 60,
            max_candidates: 4,
            max_input_bytes: 1024 * 1024,
        };
        let mut b = WorkBudget::new(&resources).unwrap();
        let accuracy = AccuracyPolicy::default();
        let q = Quantizer::new(&accuracy).unwrap();
        let ring = p::Ring {
            points: [[0., 0.], [12., 0.], [12., 3.], [7., 3.], [7., 8.], [0., 8.]]
                .map(|p| q.point(p).unwrap())
                .into(),
        };
        let section = p::LayerSection {
            implementation: p::implementation_identity(),
            object: m::ManufacturingObject {
                id: "branch-rollback".into(),
                instance_id: "branch-rollback-instance".into(),
                role: m::ObjectRole::FinishedModel,
                geometry: m::Geometry {
                    artifact: crate::evidence::Artifact {
                        path: "analytic-branch-rollback".into(),
                        sha256: crate::evidence::digest_bytes(b"analytic-branch-rollback"),
                    },
                    units: "mm".into(),
                    source_to_part: m::IDENTITY,
                    part_to_plate: m::IDENTITY,
                },
                material_id: "pla".into(),
                pin_contacts: vec![],
            },
            slab: p::LayerSlab {
                index: 0,
                bottom: 0,
                section: q.tick(0.1).unwrap(),
                top: q.tick(0.2).unwrap(),
                requested_bottom_mm: 0.,
                requested_top_mm: 0.2,
                final_sliver: false,
                source_top_mm: None,
                top_quantization_delta_mm: 0.,
            },
            polygons: PolygonSet::from_rings(vec![ring], &accuracy, &mut b).unwrap(),
            segments: vec![],
            inherited_features: vec![],
            numerical_error_bound_mm: q.rounding_bound_mm(),
            source_tessellation_error_mm: Some(0.),
            half_open_rule: "analytic branch rollback",
        };
        let wall_policy = walls::WallPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            count: 1,
            spacing_mm: 0.4,
            order: walls::WallOrder::OuterFirst,
            join: p::OffsetJoin::Miter { limit: 2. },
            arc_tolerance_mm: 0.001,
            max_boundary_deviation_mm: 0.1,
            boundary_sample_step_mm: 0.01,
            tool: 0,
            accuracy: accuracy.clone(),
        };
        let features = d::FeatureSet::default();
        let walls = walls::generate_layer_walls(&section, &features, &wall_policy, &mut b).unwrap();
        let policy = FillPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.07,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: accuracy.clone(),
        };
        let input = LayerInput {
            section: &section,
            walls: &walls,
        };
        let mut result = fill_region(
            input,
            &walls.residual_interior,
            FillKind::InternalSolid,
            &features,
            &policy,
            &mut b,
        )
        .unwrap();
        let accounting = result
            .general_solid
            .as_ref()
            .expect("actual general-solid source");
        assert!(accounting.material_allocation_resolved);
        assert!(result.paths.len() >= result.boundary_path_count + 3);
        let first = (result.boundary_path_count..result.paths.len() - 2)
            .find(|&i| {
                accounting.allocations[i..i + 3]
                    .iter()
                    .all(|a| a.ownership.is_some())
            })
            .expect("three actual owned paths");
        let mut children = Vec::new();
        let mut paths = Vec::new();
        for (offset, count) in [3, 2, 2].into_iter().enumerate() {
            let path = &result.paths[first + offset];
            let owner = accounting.allocations[first + offset]
                .ownership
                .as_ref()
                .unwrap();
            let span = [
                q.point([path.points[0].0[0], path.points[0].0[1]]).unwrap(),
                q.point([path.points[1].0[0], path.points[1].0[1]]).unwrap(),
            ];
            for _ in 0..count {
                children.push(BranchChild {
                    original_path_index: first + offset,
                    span,
                    width_mm: path.bead.width_mm,
                    area_mm2: owner.area_mm2 / count as f64,
                    cell_boundary_error_mm: 0.,
                    cell_sha256: owner.cell_sha256.clone(),
                    bounds_ticks: owner.bounds_ticks,
                    band_bounds_ticks: owner.band_bounds_ticks,
                    core_region_index: owner.core_region_index,
                });
                paths.push(path.clone());
            }
        }
        let plan = BranchPlan {
            children,
            required_centerline_error_mm: 0.,
        };
        check_row_construction_containment(&paths[0], &result.coverage, &policy, &mut b).unwrap();
        let construction = result.sweep_construction.clone().unwrap();
        let before = serde_json::to_vec(&result).unwrap();
        assert!(
            !accept_audited_branch(
                &mut result,
                plan,
                paths,
                empty(&accuracy),
                construction,
                &section.polygons,
                input,
                &features,
                0.2,
                &mut b
            )
            .unwrap()
        );
        assert_eq!(serde_json::to_vec(&result).unwrap(), before);
    }

    #[test]
    fn extended_center_row_covers_own_chord_and_rejects_capsule_intrusion() {
        for axis in [Axis::X, Axis::Y] {
            let policy = FillPolicy {
                width_mm: 0.42, nozzle_diameter_mm: 0.4, arc_tolerance_mm: 0.001,
                wall_overlap_mm: 0.07, phase_mm: 0., overlap_check_step_mm: 0.01,
                axis, tool: 0, accuracy: AccuracyPolicy::default(),
            };
            let q = Quantizer::new(&policy.accuracy).unwrap();
            let xy = |u, v| if axis == Axis::X { [u, v] } else { [v, u] };
            let point = |u, v| q.point(xy(u, v)).unwrap();
            let rectangle = |lo: [f64; 2], hi: [f64; 2]| {
                let mut points = vec![point(lo[0], lo[1]), point(hi[0], lo[1]),
                    point(hi[0], hi[1]), point(lo[0], hi[1])];
                if axis == Axis::Y { points.reverse(); }
                PolygonSet::from_rings(vec![p::Ring { points }], &policy.accuracy, &mut b()).unwrap()
            };
            let center = rectangle([0., 0.], [1., 1.]);
            let allowance = rectangle([-0.25, -0.25], [1.25, 1.25]);
            let required = rectangle([0.43, 0.48], [0.57, 0.52]);
            let core = [point(0.45, 0.5), point(0.55, 0.5)];
            let bounds = [point(0.2, 0.3), point(0.8, 0.7)].map(|p| [p.x, p.y]);
            let funded = q.tick(0.2).unwrap();
            let interval = containing_center_cell_span(&center, core, bounds, funded, &policy, &mut b())
                .unwrap().unwrap();
            let (actual, _, translated) = funded_extended_band_placement(
                &required, core, interval, bounds, &center, &allowance, funded,
                policy.width_mm, 0.2, &policy, &mut b(),
            ).unwrap().unwrap();
            let along = |p: p::Point| if axis == Axis::X { p.x } else { p.y };
            assert_eq!(along(actual[1]) - along(actual[0]), funded);
            assert!(along(actual[0]) <= along(core[0]) && along(actual[1]) >= along(core[1]));
            assert!(translated.is_none(), "a length change must not claim a translation origin");
            let path = nominal_boundary(&actual.map(|p| [q.mm(p.x), q.mm(p.y)]), policy.width_mm);
            let (sweep, _) = audit_rows(&[path], &policy, 0., &mut b());
            assert!(required.boolean(&sweep, BooleanOp::Difference, &policy.accuracy, &mut b())
                .unwrap().polygons.regions.is_empty(), "independent actual sweep must cover the required cell");

            // Both endpoints remain inside this allowance, but the bead's
            // full radius cannot fit. Centerline-only admission would accept it.
            let too_narrow = rectangle([0., 0.4], [1., 0.6]);
            assert!(funded_extended_band_placement(
                &required, core, interval, bounds, &center, &too_narrow, funded,
                policy.width_mm, 0.2, &policy, &mut b(),
            ).unwrap().is_none());
        }
    }

    #[test]
    fn extended_center_interval_preserves_holes_ownership_and_length_limits() {
        let policy = FillPolicy {
            width_mm: 0.42, nozzle_diameter_mm: 0.4, arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.07, phase_mm: 0., overlap_check_step_mm: 0.01,
            axis: Axis::X, tool: 0, accuracy: AccuracyPolicy::default(),
        };
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let ring = |lo: [f64; 2], hi: [f64; 2]| p::Ring {
            points: [[lo[0], lo[1]], [hi[0], lo[1]], hi, [lo[0], hi[1]]]
                .map(|v| q.point(v).unwrap()).to_vec(),
        };
        let outer = ring([0., 0.], [1., 1.]);
        let center = PolygonSet::from_rings(vec![outer.clone()], &policy.accuracy, &mut b()).unwrap();
        let core = [[0.45, 0.5], [0.55, 0.5]].map(|v| q.point(v).unwrap());
        let bounds = [[20_000, 30_000], [80_000, 70_000]];
        assert!(containing_center_cell_span(&center, core, bounds, q.tick(0.2).unwrap(), &policy, &mut b())
            .unwrap().is_some());
        assert!(containing_center_cell_span(&center, core, bounds, q.tick(0.8).unwrap(), &policy, &mut b())
            .unwrap().is_none(), "funded length cannot borrow a neighbouring cell's interval");
        let clipped_ownership = [[48_000, 30_000], [52_000, 70_000]];
        assert!(containing_center_cell_span(&center, core, clipped_ownership, q.tick(0.02).unwrap(), &policy, &mut b())
            .unwrap().is_none(), "the original core chord must stay inside its ownership partition");
        let mut hole = ring([0.48, 0.4], [0.52, 0.6]);
        hole.points.reverse();
        let holed = PolygonSet::from_rings(vec![outer, hole], &policy.accuracy, &mut b()).unwrap();
        assert!(containing_center_cell_span(&holed, core, bounds, q.tick(0.2).unwrap(), &policy, &mut b())
            .unwrap().is_none(), "separate intervals on either side of a hole cannot be joined");
        let mut cancelled = b();
        cancelled.cancel();
        assert_eq!(containing_center_cell_span(&center, core, bounds, q.tick(0.2).unwrap(), &policy, &mut cancelled)
            .unwrap_err().code, "cancelled");
    }
}
