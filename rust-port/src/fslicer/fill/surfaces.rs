use super::*;
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellPolicy {
    pub top_thickness_mm: f64,
    pub bottom_thickness_mm: f64,
    pub accuracy: AccuracyPolicy,
}
#[derive(Debug, Serialize)]
pub struct SurfaceDomains {
    pub slab: p::LayerSlab,
    pub source_sha256: String,
    pub section_sha256: String,
    pub wall_input_sha256: String,
    pub top: PolygonSet,
    pub bottom: PolygonSet,
    pub internal_solid: PolygonSet,
    pub sparse: PolygonSet,
    /// Geometric birth/underside remains visible even where top wins the
    /// disjoint fill purpose, and even when zero bottom shell was requested.
    /// This is not actual-deposition foundation qualification.
    pub exposed_bottom: PolygonSet,
}
// Identical replayed polygons are already an exact inclusion proof. Charge
// their comparison and retain the full integer predicate for proper subsets.
fn purpose_subset(inner: &PolygonSet, outer: &PolygonSet, b: &mut WorkBudget) -> p::Result<bool> {
    let count = inner.rings().chain(outer.rings()).try_fold(0u64, |n, r| {
        n.checked_add(r.points.len() as u64)
            .ok_or_else(|| p::error("resource_budget", "Purpose comparison overflow"))
    })?;
    b.charge(0, count)?;
    if inner == outer {
        Ok(true)
    } else {
        super::domain::subset(inner, outer, b)
    }
}
impl SurfaceDomains {
    /// Exact nominal polygon inclusion in a replayed exposure partition. The
    /// caller of this internal seam must derive this value from the complete
    /// source stack, not deserialize a claimed classification. Source sampling
    /// uncertainty remains attached; this is not through-slab occupancy, bead
    /// coverage, foundation or physical surface qualification.
    pub(crate) fn require_fill_target(
        &self,
        target: &PolygonSet,
        kind: FillKind,
        solid_interior: bool,
        adjacent_source: [Option<&PolygonSet>; 2],
        accuracy: &AccuracyPolicy,
        b: &mut WorkBudget,
    ) -> p::Result<()> {
        b.temporary(|b| {
            target.validate(accuracy, b)?;
            if matches!(kind, FillKind::InternalSolid) {
                // Zero requested shell thickness suppresses a surface-purpose
                // domain in classify_surfaces. It must not turn a geometrically
                // exposed face into an internal-role claim. The same exact
                // section samples must contain the target on BOTH sides.
                for adjacent in adjacent_source {
                    let Some(adjacent) = adjacent else {
                        return Err(p::error("purpose_surface_mismatch", "An internal target reaches a source-stack end."));
                    };
                    adjacent.validate(accuracy, b)?;
                    if !purpose_subset(target, adjacent, b)? {
                        return Err(p::error("purpose_surface_mismatch", "An internal target is exposed in an adjacent source section."));
                    }
                }
            }
            let combined;
            let allowed = match kind {
                FillKind::Top => &self.top,
                FillKind::Bottom => &self.bottom,
                FillKind::Sparse { .. } if !solid_interior => &self.sparse,
                FillKind::Sparse { .. } => return Err(p::error(
                    "purpose_policy", "Sparse purpose conflicts with the declared solid interior policy.")),
                FillKind::InternalSolid if solid_interior => {
                    // A solid interior declaration changes deposition density,
                    // never exposure: top/bottom domains are still excluded.
                    if purpose_subset(target, &self.internal_solid, b)? {
                        &self.internal_solid
                    } else if purpose_subset(target, &self.sparse, b)? {
                        &self.sparse
                    } else {
                        combined = self.internal_solid.boolean(&self.sparse,
                            BooleanOp::Union, accuracy, b)?;
                        &combined.polygons
                    }
                }
                FillKind::InternalSolid => &self.internal_solid,
            };
            allowed.validate(accuracy, b)?;
            if target.regions.is_empty() || !purpose_subset(target, allowed, b)? {
                return Err(p::error("purpose_surface_mismatch", format!(
                    "Requested {kind:?} target at slab {} is not contained in its complete source-stack exposure domain.", self.slab.index)));
            }
            Ok(((), 0))
        })
    }
}
#[derive(Debug, Serialize)]
pub struct SurfaceLayers {
    pub implementation_sha256: String,
    pub layers: Vec<SurfaceDomains>,
    pub policy: ShellPolicy,
    pub quantized_top_thickness_mm: f64,
    pub quantized_bottom_thickness_mm: f64,
    pub topology: Vec<StageTopology>,
    /// Inward rounding of an actual proper operand-edge crossing. Accepted
    /// source/residual vertices never move; the final partition audit remains strict.
    pub intersection_rounding: Vec<SurfaceIntersectionRounding>,
    /// Whole slabs intersecting the requested shell thickness are selected;
    /// the final selected slab can make the realized thickness larger. Exposure
    /// uses FS04 section-plane samples, not verified occupancy through a slab.
    pub thickness_rule: &'static str,
}
#[derive(Debug, Serialize)]
pub struct SurfaceIntersectionRounding {
    pub slab: u32,
    pub stage: &'static str,
    pub before: p::Point,
    pub after: p::Point,
    pub mask_edge: [p::Point; 2],
    pub residual_edge: [p::Point; 2],
    pub added_error_bound_mm: f64,
    /// Set only when no unique inward rounding existed: the whole raw
    /// intersection was eroded by this distance (mm) until it was an exact
    /// subset of both operands. `before`/`after` then name the first raw
    /// vertex outside an operand and the edges are that vertex repeated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tolerated_erosion_mm: Option<f64>,
}

fn edges(poly: &PolygonSet) -> impl Iterator<Item = [p::Point; 2]> + '_ {
    poly.rings().flat_map(|r| {
        r.points
            .iter()
            .copied()
            .zip(r.points.iter().copied().cycle().skip(1))
            .take(r.points.len())
            .map(|(a, z)| [a, z])
    })
}
fn cross(a: p::Point, z: p::Point, c: p::Point) -> i128 {
    (z.x as i128 - a.x as i128) * (c.y as i128 - a.y as i128)
        - (z.y as i128 - a.y as i128) * (c.x as i128 - a.x as i128)
}
fn closed_point(poly: &PolygonSet, point: p::Point, b: &mut WorkBudget) -> p::Result<bool> {
    let count = poly.rings().try_fold(0u64, |n, r| {
        n.checked_add(r.points.len() as u64)
            .ok_or_else(|| p::error("resource_budget", "Surface point work overflow"))
    })?;
    b.charge(
        0,
        count
            .checked_mul(2)
            .ok_or_else(|| p::error("resource_budget", "Surface point work overflow"))?,
    )?;
    Ok(poly.contains_point(point)
        || edges(poly).any(|[a, z]| {
            cross(a, z, point) == 0
                && (a.x.min(z.x)..=a.x.max(z.x)).contains(&point.x)
                && (a.y.min(z.y)..=a.y.max(z.y)).contains(&point.y)
        }))
}
// Proper crossings only: all inputs have already passed the <=1e9 tick policy,
// so these i128 determinants/numerators are exact and bounded. Return positive
// denominator and exact coordinate numerators; never infer a bounding rectangle.
fn crossing([a, z]: [p::Point; 2], [c, d]: [p::Point; 2]) -> Option<(i128, [i128; 2])> {
    let (rx, ry, sx, sy) = (
        z.x as i128 - a.x as i128,
        z.y as i128 - a.y as i128,
        d.x as i128 - c.x as i128,
        d.y as i128 - c.y as i128,
    );
    let (qx, qy) = (c.x as i128 - a.x as i128, c.y as i128 - a.y as i128);
    let (mut den, mut t, mut u) = (rx * sy - ry * sx, qx * sy - qy * sx, qx * ry - qy * rx);
    if den < 0 {
        den = -den;
        t = -t;
        u = -u;
    }
    if den == 0 || t <= 0 || t >= den || u <= 0 || u >= den {
        return None;
    }
    Some((
        den,
        [a.x as i128 * den + rx * t, a.y as i128 * den + ry * t],
    ))
}
fn inward_crossing(
    before: p::Point,
    mask: &PolygonSet,
    residual: &PolygonSet,
    b: &mut WorkBudget,
) -> p::Result<(p::Point, [p::Point; 2], [p::Point; 2])> {
    let refusal = || {
        p::error(
            "surface_intersection_rounding",
            "No unique inward lattice rounding of the actual operand crossing preserves this surface domain",
        )
    };
    for point in mask.rings().chain(residual.rings()).flat_map(|r| &r.points) {
        b.charge(0, 1)?;
        if *point == before {
            return Err(refusal()); // An accepted operand vertex is immutable.
        }
    }
    let mut found = None;
    for mask_edge in edges(mask) {
        for residual_edge in edges(residual) {
            b.charge(0, 1)?;
            let Some((den, n)) = crossing(mask_edge, residual_edge) else {
                continue;
            };
            let lo = n.map(|v| v.div_euclid(den));
            let hi = [
                lo[0] + i128::from(n[0].rem_euclid(den) != 0),
                lo[1] + i128::from(n[1].rem_euclid(den) != 0),
            ];
            if !(lo[0]..=hi[0]).contains(&(before.x as i128))
                || !(lo[1]..=hi[1]).contains(&(before.y as i128))
            {
                continue;
            }
            // More than one crossing in this cell has no unambiguous ancestry here.
            if found.is_some() {
                return Err(refusal());
            }
            let mut nearest = None;
            for x in [lo[0], hi[0]] {
                for y in [lo[1], hi[1]] {
                    let point = p::Point {
                        x: x as i64,
                        y: y as i64,
                    };
                    if !closed_point(mask, point, b)? || !closed_point(residual, point, b)? {
                        continue;
                    }
                    let (dx, dy) = (x * den - n[0], y * den - n[1]);
                    let distance = dx
                        .checked_mul(dx)
                        .and_then(|v| dy.checked_mul(dy).and_then(|w| v.checked_add(w)))
                        .ok_or_else(|| {
                            p::error("numeric_overflow", "Surface rounding distance overflow")
                        })?;
                    let candidate = (distance, point);
                    if nearest.is_none_or(|old| candidate < old) {
                        nearest = Some(candidate);
                    }
                }
            }
            let (_, point) = nearest.ok_or_else(refusal)?;
            found = Some((point, mask_edge, residual_edge));
        }
    }
    found.ok_or_else(refusal)
}
// Integer Boolean intersection may round a NEW crossing outside an operand.
// Correct only those attributed crossing vertices into their exact rational
// floor/ceil cell. No accepted contour moves, no repeated clipping/search, no
// lost component, and no area threshold. Whole edges/holes and the final role
// partition are independently checked after this bounded construction.
fn residual_intersection(
    mask: &PolygonSet,
    residual: &PolygonSet,
    stage: &'static str,
    slab: u32,
    a: &AccuracyPolicy,
    topology: &mut Vec<StageTopology>,
    rounding: &mut Vec<SurfaceIntersectionRounding>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    let mut result = boolean(
        mask,
        residual,
        BooleanOp::Intersection,
        stage,
        a,
        topology,
        b,
    )?;
    if result.regions.is_empty() {
        return Ok(result);
    }
    if purpose_subset(&result, mask, b)? && purpose_subset(&result, residual, b)? {
        return Ok(result);
    }
    let raw = copy_polygon(&result, b)?;
    let mark = rounding.len();
    match inward_rounded_intersection(result, mask, residual, stage, slab, a, rounding, b) {
        Ok(result) => Ok(result),
        // The inward rounding itself refused, or moving its vertices broke
        // strict polygon validity: both fall back to the tolerated erosion.
        Err(refusal)
            if matches!(
                refusal.code.as_str(),
                "surface_intersection_rounding"
                    | "touching_contours"
                    | "self_intersecting_contour"
                    | "contour_orientation"
                    | "collapsed_edge"
                    | "collapsed_contour"
            ) =>
        {
            rounding.truncate(mark);
            eroded_intersection(
                &raw, mask, residual, stage, slab, a, topology, rounding, refusal, b,
            )
        }
        Err(e) => Err(e),
    }
}
/// Erosion distances (ticks of the 1e-5 mm quantum at the default policy are
/// multiplied by the policy quantum) tried in order, capped at the donors'
/// 0.012 mm resolution.
const EROSION_STEPS_TICKS: [i64; 5] = [2, 8, 32, 128, 1200];
/// Tolerated rounding of a surface intersection (I5): when the raw integer
/// intersection has a vertex outside an operand that no unique inward lattice
/// rounding can repair, erode the raw intersection by the smallest step of
/// `EROSION_STEPS_TICKS` (never beyond 0.012 mm) that makes it an exact subset
/// of both operands. The erosion distance is folded into the error bound and
/// recorded (first outside vertex, stage, slab, erosion); the pinned offset's
/// own topology report is retained. Anything not repaired within 0.012 mm is
/// the original refusal.
#[allow(clippy::too_many_arguments)]
fn eroded_intersection(
    raw: &PolygonSet,
    mask: &PolygonSet,
    residual: &PolygonSet,
    stage: &'static str,
    slab: u32,
    a: &AccuracyPolicy,
    topology: &mut Vec<StageTopology>,
    rounding: &mut Vec<SurfaceIntersectionRounding>,
    refusal: p::PlanarError,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    let mut outside = None;
    for point in raw.rings().flat_map(|r| &r.points) {
        if !closed_point(mask, *point, b)? || !closed_point(residual, *point, b)? {
            outside = Some(*point);
            break;
        }
    }
    let witness = outside.unwrap_or_else(|| {
        raw.rings()
            .flat_map(|r| &r.points)
            .next()
            .copied()
            .unwrap_or(p::Point { x: 0, y: 0 })
    });
    let cap = (p::DONOR_RESOLUTION_MM / a.quantum_mm).floor() as i64;
    let mut tried = Vec::new();
    for ticks in EROSION_STEPS_TICKS.map(|t| t.min(cap)) {
        if tried.last() == Some(&ticks) {
            continue;
        }
        tried.push(ticks);
        let distance = ticks as f64 * a.quantum_mm;
        let op = match raw.offset(-distance, p::OffsetJoin::Miter { limit: 2. }, a, b) {
            Ok(op) => op,
            Err(e) if e.code == "numeric_uncertainty" => break,
            Err(e) => return Err(e),
        };
        let mut eroded = op.polygons;
        if !eroded.regions.is_empty()
            && !(purpose_subset(&eroded, mask, b)? && purpose_subset(&eroded, residual, b)?)
        {
            continue;
        }
        let bound = (eroded.boundary_error_bound_mm + distance).next_up();
        if bound > a.max_boundary_error_mm {
            break;
        }
        eroded.boundary_error_bound_mm = bound;
        grow(topology, b)?;
        topology.push(StageTopology {
            stage: format!("{stage}_tolerated_erosion"),
            topology: op.generated_topology,
        });
        grow(rounding, b)?;
        rounding.push(SurfaceIntersectionRounding {
            slab,
            stage,
            before: witness,
            after: witness,
            mask_edge: [witness; 2],
            residual_edge: [witness; 2],
            added_error_bound_mm: distance.next_up(),
            tolerated_erosion_mm: Some(distance),
        });
        return Ok(eroded);
    }
    Err(p::error(
        "surface_intersection_rounding",
        format!(
            "{} Tolerated erosion by {:?} ticks (cap 0.012 mm) did not yield an exact subset of both operands within the {} mm error allowance; first outside vertex {witness:?}, slab {slab}, stage {stage}.",
            refusal.message, tried, a.max_boundary_error_mm
        ),
    ))
}
#[allow(clippy::too_many_arguments)]
fn inward_rounded_intersection(
    mut result: PolygonSet,
    mask: &PolygonSet,
    residual: &PolygonSet,
    stage: &'static str,
    slab: u32,
    a: &AccuracyPolicy,
    rounding: &mut Vec<SurfaceIntersectionRounding>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    let mut displacement = 0f64;
    for region in &mut result.regions {
        for ring in std::iter::once(&mut region.outer).chain(region.holes.iter_mut()) {
            for point in &mut ring.points {
                if closed_point(mask, *point, b)? && closed_point(residual, *point, b)? {
                    continue;
                }
                let before = *point;
                let (after, mask_edge, residual_edge) = inward_crossing(before, mask, residual, b)?;
                let (dx, dy) = (after.x - before.x, after.y - before.y);
                // Both points belong to one exact floor/ceil cell. Axis-only
                // displacement is one tick; two ticks bound any diagonal.
                if dx.unsigned_abs() > 1 || dy.unsigned_abs() > 1 {
                    return Err(p::error(
                        "surface_intersection_rounding",
                        "Crossing left its exact rounding cell",
                    ));
                }
                let added_error_bound_mm =
                    (a.quantum_mm * if dx == 0 || dy == 0 { 1. } else { 2. }).next_up();
                displacement = displacement.max(added_error_bound_mm);
                grow(rounding, b)?;
                rounding.push(SurfaceIntersectionRounding {
                    slab,
                    stage,
                    before,
                    after,
                    mask_edge,
                    residual_edge,
                    added_error_bound_mm,
                    tolerated_erosion_mm: None,
                });
                *point = after;
            }
        }
    }
    result.boundary_error_bound_mm = (result.boundary_error_bound_mm + displacement).next_up();
    result.validate(a, b)?;
    if !purpose_subset(&result, mask, b)? || !purpose_subset(&result, residual, b)? {
        return Err(p::error(
            "surface_intersection_rounding",
            "Rounded complete surface domain is not an exact subset of both original operands",
        ));
    }
    Ok(result)
}
fn ceiling_ticks(mm: f64, a: &AccuracyPolicy) -> p::Result<i64> {
    let ticks = (mm / a.quantum_mm).ceil();
    if !mm.is_finite() || mm < 0. || !ticks.is_finite() || ticks > a.max_coordinate_ticks as f64 {
        return Err(p::error(
            "shell_thickness",
            "Finite nonnegative resolved shell thickness required.",
        ));
    }
    let ticks = ticks as i64;
    if (Quantizer::new(a)?.mm(ticks) - mm).abs() > a.max_boundary_error_mm {
        return Err(p::error(
            "numeric_uncertainty",
            "Shell-thickness ceiling exceeds the allowed numerical error.",
        ));
    }
    Ok(ticks)
}
/// Exposures are source-minus-adjacent-section, intersected through every
/// intervening section. This cannot project a roof through empty material or
/// treat sparse pin tips as a supported plane. Foundation is a separate stage.
pub fn classify_surfaces(
    inputs: &[LayerInput<'_>],
    policy: &ShellPolicy,
    b: &mut WorkBudget,
) -> p::Result<SurfaceLayers> {
    classify_surfaces_inner(inputs, policy, false, b)
}

/// Admit an explicitly source-authorized final-layer snap. The ordinary
/// classifier remains strict without a frozen source. Reproduce the complete
/// FS04 object stack, including its exact profile and section policy, before
/// accepting any nonexact source-top witness; a recorded delta is not proof.
pub fn classify_surfaces_with_source_snap(
    inputs: &[LayerInput<'_>],
    policy: &ShellPolicy,
    plan: &m::FrozenPlan,
    section_policy: p::SectionPolicy,
    b: &mut WorkBudget,
) -> p::Result<SurfaceLayers> {
    m::validation_reads::with_budget(
        plan.request().declaration().resources.max_input_bytes,
        b,
        |b| {
            m::validation_reads::source_stage(plan, b, || {
                plan.verify().map_err(|e| p::error(&e.code, e.message))
            })?;
            m::validation_reads::without_source_reads(|| {
                classify_surfaces_source_snap_verified(inputs, policy, plan, section_policy, b)
            })
        },
    )
}

// Public callers pay one complete FS04 replay. Its allocations die before
// classification, while input/work/time remain charged to the caller budget.
fn classify_surfaces_source_snap_verified(
    inputs: &[LayerInput<'_>],
    policy: &ShellPolicy,
    plan: &m::FrozenPlan,
    section_policy: p::SectionPolicy,
    b: &mut WorkBudget,
) -> p::Result<SurfaceLayers> {
    m::validation_reads::require_zero_read_guard()?;
    let source_snap = b.temporary(|b| {
        let actual =
            p::section_plan_source_policy_verified(plan, &policy.accuracy, section_policy, b)?;
        Ok((source_snap_admission(inputs, policy, &actual, b)?, 0))
    })?;
    classify_surfaces_inner(inputs, policy, source_snap, b)
}

/// Compose and purpose replay already own this operation's verified FS04
/// result. Reuse its immutable authority without re-reading any source or
/// regenerating a second plan. A public SectionedPlan cannot enter this seam.
pub(crate) fn classify_surfaces_from_source(
    inputs: &[LayerInput<'_>],
    policy: &ShellPolicy,
    source: &p::SourceSections,
    b: &mut WorkBudget,
) -> p::Result<SurfaceLayers> {
    let source_snap = source_snap_admission(inputs, policy, source, b)?;
    classify_surfaces_inner(inputs, policy, source_snap, b)
}

fn source_snap_admission(
    inputs: &[LayerInput<'_>],
    policy: &ShellPolicy,
    source: &p::SourceSections,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    let actual = source.sections();
    if policy.accuracy != actual.accuracy {
        return Err(p::error(
            "shell_source_policy",
            "Surface accuracy differs from its verified FS04 product.",
        ));
    }
    let first = inputs.first().ok_or_else(|| {
        p::error(
            "shell_layers",
            "A complete nonempty object layer stack is required.",
        )
    })?;
    b.charge(0, actual.objects.len() as u64)?;
    let object = actual
        .objects
        .iter()
        .find(|object| {
            object
                .first()
                .is_some_and(|s| s.object.id == first.section.object.id)
        })
        .ok_or_else(|| {
            p::error(
                "shell_source_extent",
                "Object is absent from the verified FS04 source.",
            )
        })?;
    if object.len() != inputs.len() {
        return Err(p::error(
            "shell_source_extent",
            "Surface input omits part of the complete source-bound object stack.",
        ));
    }
    for (input, expected) in inputs.iter().zip(object) {
        b.charge(0, 1)?;
        // Internal callers borrow the exact immutable source section. Public
        // replay also admits separately owned identical sections, using the
        // reviewed bounded encoder rather than two 128x JSON trees.
        let equal = std::ptr::eq(input.section, expected)
            || b.temporary(|b| {
                let a = m::canonical_hash_bounded(input.section, b)?;
                let z = m::canonical_hash_bounded(expected, b)?;
                Ok((a == z, 0))
            })?;
        if !equal {
            return Err(p::error(
                "shell_source_extent",
                format!(
                    "Object {} layer {} differs from the complete source-bound FS04 section.",
                    expected.object.id, expected.slab.index
                ),
            ));
        }
    }
    // Kept distinct from equality: identical sections alone do not authorize
    // a displaced top when either producer action or frozen policy disallows it.
    Ok(
        actual.final_layer_action == Some(p::FinalLayerAction::SnappedToBoundary)
            && actual
                .layer_policy
                .as_ref()
                .is_some_and(|policy| policy.references.snap_within_accuracy),
    )
}

fn classify_surfaces_inner(
    inputs: &[LayerInput<'_>],
    policy: &ShellPolicy,
    source_snap: bool,
    b: &mut WorkBudget,
) -> p::Result<SurfaceLayers> {
    b.temporary(|b| {
        if inputs.is_empty() { return Err(p::error("shell_layers","A complete nonempty object layer stack is required.")); }
        let a=&policy.accuracy;
        let top_ticks=ceiling_ticks(policy.top_thickness_mm,a)?;
        let bottom_ticks=ceiling_ticks(policy.bottom_thickness_mm,a)?;
        let q=Quantizer::new(a)?;
        let last=&inputs.last().unwrap().section.slab;
        if inputs[0].section.slab.index != 0 || !last.source_top_mm.is_some_and(|z|
            q.tick(z).is_ok_and(|tick|tick == last.top || source_snap))
            || inputs[..inputs.len()-1].iter().any(|i| i.section.slab.source_top_mm.is_some()) {
            return Err(p::error("shell_extent", "A complete stack starts at index zero and ends at its explicit retained source-top witness; an arbitrary cropped stack is not a top/bottom surface."));
        }
        for (i,input) in inputs.iter().enumerate() {
            check_input(*input,a,b)?;
            if input.section.object != inputs[0].section.object || (i>0 &&
                (input.section.slab.bottom != inputs[i-1].section.slab.top
                 || input.section.slab.index != inputs[i-1].section.slab.index.checked_add(1).ok_or_else(|| p::error("shell_layers","Layer index overflow"))?)) {
                return Err(p::error("shell_layers","One unchanged object and contiguous actual slabs are required; a gap is not accumulated material."));
            }
        }
        let n=inputs.len();
        reserve::<PolygonSet>(n.checked_mul(4).ok_or_else(||p::error("resource_budget","Shell count overflow"))?,b)?;
        let mut topology=Vec::new();
        let mut intersection_rounding=Vec::new();
        let mut exposed_top=Vec::with_capacity(n); let mut exposed_bottom=Vec::with_capacity(n);
        let mut top_shell=Vec::with_capacity(n); let mut bottom_shell=Vec::with_capacity(n);
        let void=empty(a);
        for i in 0..n {
            let domain=&inputs[i].section.polygons;
            let above=inputs.get(i+1).map(|s|&s.section.polygons).unwrap_or(&void);
            let below=if i>0 { &inputs[i-1].section.polygons }else{&void};
            exposed_top.push(if top_ticks==0 {empty(a)} else {boolean(domain,above,BooleanOp::Difference,"top_exposure",a,&mut topology,b)?});
            exposed_bottom.push(boolean(domain,below,BooleanOp::Difference,"bottom_exposure",a,&mut topology,b)?);
            top_shell.push(empty(a)); bottom_shell.push(empty(a));
        }
        for seed in 0..n {
            let mut current=copy_polygon(&exposed_top[seed],b)?;
            for i in (0..=seed).rev() {
                b.charge(0,1)?;
                if inputs[seed].section.slab.top-inputs[i].section.slab.top>=top_ticks || current.regions.is_empty() {break;}
                if i<seed {current=boolean(&current,&inputs[i].section.polygons,BooleanOp::Intersection,"top_material_column",a,&mut topology,b)?;}
                top_shell[i]=boolean(&top_shell[i],&current,BooleanOp::Union,"top_shell",a,&mut topology,b)?;
            }
            let mut current=copy_polygon(&exposed_bottom[seed],b)?;
            for i in seed..n {
                b.charge(0,1)?;
                if inputs[i].section.slab.bottom-inputs[seed].section.slab.bottom>=bottom_ticks || current.regions.is_empty() {break;}
                if i>seed {current=boolean(&current,&inputs[i].section.polygons,BooleanOp::Intersection,"bottom_material_column",a,&mut topology,b)?;}
                bottom_shell[i]=boolean(&bottom_shell[i],&current,BooleanOp::Union,"bottom_shell",a,&mut topology,b)?;
            }
        }
        reserve::<SurfaceDomains>(n,b)?;
        let mut layers=Vec::with_capacity(n);
        for i in 0..n {
            let residual=&inputs[i].walls.residual_interior;
            let slab=inputs[i].section.slab.index;
            let top=residual_intersection(&exposed_top[i],residual,"top_residual",slab,a,&mut topology,&mut intersection_rounding,b)?;
            let exposed_bottom=residual_intersection(&exposed_bottom[i],residual,"bottom_residual",slab,a,&mut topology,&mut intersection_rounding,b)?;
            let bottom=if bottom_ticks == 0 { empty(a) } else { copy_polygon(&exposed_bottom,b)? };
            // Top wins a shared role domain; no duplicate volume on thin plates.
            let bottom=boolean(&bottom,&top,BooleanOp::Difference,"bottom_disjoint",a,&mut topology,b)?;
            let surfaces=boolean(&top,&bottom,BooleanOp::Union,"surface_roles",a,&mut topology,b)?;
            let shell=boolean(&top_shell[i],&bottom_shell[i],BooleanOp::Union,"physical_shell",a,&mut topology,b)?;
            let shell=residual_intersection(&shell,residual,"shell_residual",slab,a,&mut topology,&mut intersection_rounding,b)?;
            let internal_solid=boolean(&shell,&surfaces,BooleanOp::Difference,"internal_solid_disjoint",a,&mut topology,b)?;
            let sparse=boolean(residual,&shell,BooleanOp::Difference,"sparse_residual",a,&mut topology,b)?;
            partition::audit(residual, [&top, &bottom, &internal_solid, &sparse], a, &mut topology, b)?;
            b.charge(inputs[i].section.object.geometry.artifact.sha256.len() as u64,1)?;
            layers.push(SurfaceDomains {slab:inputs[i].section.slab.clone(),source_sha256:inputs[i].section.object.geometry.artifact.sha256.clone(),
                section_sha256:hash(inputs[i].section,b)?,wall_input_sha256:hash(inputs[i].walls,b)?,
                top,bottom,internal_solid,sparse,exposed_bottom});
        }
        b.charge(64,1)?;
        let implementation_sha256=implementation_identity();
        let mut bytes=(layers.capacity()*std::mem::size_of::<SurfaceDomains>()) as u64;
        bytes=bytes.checked_add(implementation_sha256.capacity() as u64).ok_or_else(||p::error("resource_budget","Shell output overflow"))?;
        for l in &layers { bytes=bytes.checked_add(l.source_sha256.capacity() as u64).ok_or_else(||p::error("resource_budget","Shell output overflow"))?;
            bytes=bytes.checked_add(l.section_sha256.capacity() as u64).and_then(|v|v.checked_add(l.wall_input_sha256.capacity() as u64)).ok_or_else(||p::error("resource_budget","Shell identity overflow"))?;
            for poly in [&l.top,&l.bottom,&l.internal_solid,&l.sparse,&l.exposed_bottom] {bytes=bytes.checked_add(poly.retained_bytes()?).ok_or_else(||p::error("resource_budget","Shell output overflow"))?;} }
        bytes=bytes.checked_add(stages_bytes(&topology)?).ok_or_else(||p::error("resource_budget","Shell output overflow"))?;
        bytes=bytes.checked_add((intersection_rounding.capacity() as u64).checked_mul(std::mem::size_of::<SurfaceIntersectionRounding>() as u64).ok_or_else(||p::error("resource_budget","Surface rounding record overflow"))?).ok_or_else(||p::error("resource_budget","Surface rounding record overflow"))?;
        Ok((SurfaceLayers {implementation_sha256,layers,policy:policy.clone(),topology,intersection_rounding,
            quantized_top_thickness_mm:Quantizer::new(a)?.mm(top_ticks),
            quantized_bottom_thickness_mm:Quantizer::new(a)?.mm(bottom_ticks),
            thickness_rule:"whole contiguous slabs intersecting physical shell thickness; exposure derives from FS04 section-plane samples, not volumetric occupancy between planes; no fixed layer counts or support inference"},bytes))
    })
}

#[cfg(test)]
mod intersection_tests {
    use super::*;
    const RESIDUAL: &str = r#"{"regions":[{"outer":{"points":[{"x":10928000,"y":10176000},{"x":10949000,"y":10176000},{"x":10948817,"y":10176001},{"x":10944746,"y":10176435},{"x":10940837,"y":10177652},{"x":10937238,"y":10179603},{"x":10934086,"y":10182216},{"x":10931501,"y":10185390},{"x":10929581,"y":10189006},{"x":10928399,"y":10192926},{"x":10928000,"y":10197000}]},"holes":[]},{"outer":{"points":[{"x":10928000,"y":10603000},{"x":10928001,"y":10603183},{"x":10928435,"y":10607254},{"x":10929652,"y":10611163},{"x":10931603,"y":10614762},{"x":10934216,"y":10617914},{"x":10937390,"y":10620499},{"x":10941006,"y":10622419},{"x":10944926,"y":10623601},{"x":10949000,"y":10624000},{"x":10928000,"y":10624000}]},"holes":[]},{"outer":{"points":[{"x":10970000,"y":10218000},{"x":11558000,"y":10218000},{"x":11558000,"y":10582000},{"x":10970000,"y":10582000}]},"holes":[]},{"outer":{"points":[{"x":11579000,"y":10176000},{"x":11600000,"y":10176000},{"x":11600000,"y":10197000},{"x":11599999,"y":10196817},{"x":11599565,"y":10192746},{"x":11598348,"y":10188837},{"x":11596397,"y":10185238},{"x":11593784,"y":10182086},{"x":11590610,"y":10179501},{"x":11586994,"y":10177581},{"x":11583074,"y":10176399}]},"holes":[]},{"outer":{"points":[{"x":11579000,"y":10624000},{"x":11579183,"y":10623999},{"x":11583254,"y":10623565},{"x":11587163,"y":10622348},{"x":11590762,"y":10620397},{"x":11593914,"y":10617784},{"x":11596499,"y":10614610},{"x":11598419,"y":10610994},{"x":11599601,"y":10607074},{"x":11600000,"y":10603000},{"x":11600000,"y":10624000}]},"holes":[]}],"quantum_mm":1e-05,"boundary_error_bound_mm":0.0010812122202441192}"#;
    const EXPOSURE: &str = r#"{"regions":[{"outer":{"points":[{"x":10940000,"y":10176000},{"x":11600000,"y":10176000},{"x":11600000,"y":10624000},{"x":10940000,"y":10624000}]},"holes":[]}],"quantum_mm":1e-05,"boundary_error_bound_mm":2.707107110878377e-05}"#;
    const OBSERVED_BOTTOM: &str = r#"{"regions":[{"outer":{"points":[{"x":10940000,"y":10176000},{"x":10949000,"y":10176000},{"x":10948817,"y":10176001},{"x":10944746,"y":10176435},{"x":10940837,"y":10177652},{"x":10940000,"y":10178105}]},"holes":[]},{"outer":{"points":[{"x":10940000,"y":10621884},{"x":10941006,"y":10622419},{"x":10944926,"y":10623601},{"x":10949000,"y":10624000},{"x":10940000,"y":10624000}]},"holes":[]},{"outer":{"points":[{"x":10970000,"y":10218000},{"x":11558000,"y":10218000},{"x":11558000,"y":10582000},{"x":10970000,"y":10582000}]},"holes":[]},{"outer":{"points":[{"x":11579000,"y":10176000},{"x":11600000,"y":10176000},{"x":11600000,"y":10197000},{"x":11599999,"y":10196817},{"x":11599565,"y":10192746},{"x":11598348,"y":10188837},{"x":11596397,"y":10185238},{"x":11593784,"y":10182086},{"x":11590610,"y":10179501},{"x":11586994,"y":10177581},{"x":11583074,"y":10176399}]},"holes":[]},{"outer":{"points":[{"x":11579000,"y":10624000},{"x":11579183,"y":10623999},{"x":11583254,"y":10623565},{"x":11587163,"y":10622348},{"x":11590762,"y":10620397},{"x":11593914,"y":10617784},{"x":11596499,"y":10614610},{"x":11598419,"y":10610994},{"x":11599601,"y":10607074},{"x":11600000,"y":10603000},{"x":11600000,"y":10624000}]},"holes":[]}],"quantum_mm":1e-05,"boundary_error_bound_mm":0.0011012122202441192}"#;
    const BELOW: &str = r#"{"regions":[{"outer":{"points":[{"x":10928000,"y":10176000},{"x":10940000,"y":10176000},{"x":10940000,"y":10624000},{"x":10928000,"y":10624000}]},"holes":[]}],"quantum_mm":1e-05,"boundary_error_bound_mm":7.0710711087837695e-06}"#;

    fn data() -> (PolygonSet, PolygonSet) {
        (
            serde_json::from_str(EXPOSURE).unwrap(),
            serde_json::from_str(RESIDUAL).unwrap(),
        )
    }
    fn budget() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 512 * 1024 * 1024,
            wall_time_seconds: 60,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        })
        .unwrap()
    }
    #[test]
    fn observed_stepped_five_component_partition_rounds_only_the_outside_crossing_inward() {
        let a = AccuracyPolicy::default();
        let (mask, residual) = data();
        assert_eq!(residual.regions.len(), 5);
        let original_residual = serde_json::to_vec(&residual).unwrap();
        let original_mask = serde_json::to_vec(&mask).unwrap();
        let mut work = budget();
        let raw = mask
            .boolean(&residual, BooleanOp::Intersection, &a, &mut work)
            .unwrap()
            .polygons;
        let observed: PolygonSet = serde_json::from_str(OBSERVED_BOTTOM).unwrap();
        assert_eq!(
            raw, observed,
            "Paired regression must reproduce the actually observed backend output"
        );
        let upper = p::Point {
            x: 10940000,
            y: 10621884,
        };
        let repaired = p::Point {
            x: 10940000,
            y: 10621885,
        };
        let lower = p::Point {
            x: 10940000,
            y: 10178105,
        };
        let edge = [
            p::Point {
                x: 10937390,
                y: 10620499,
            },
            p::Point {
                x: 10941006,
                y: 10622419,
            },
        ];
        assert_eq!(cross(edge[0], edge[1], upper), -3040);
        assert_eq!(cross(edge[0], edge[1], repaired), 576);
        assert!(!purpose_subset(&raw, &residual, &mut work).unwrap());
        // Reproduce the old producer's real excess, never an accepted epsilon.
        let old_internal = residual
            .boolean(&raw, BooleanOp::Difference, &a, &mut work)
            .unwrap()
            .polygons;
        let void = empty(&a);
        assert_eq!(
            partition::audit(
                &residual,
                [&void, &raw, &old_internal, &void],
                &a,
                &mut Vec::new(),
                &mut work
            )
            .unwrap_err()
            .code,
            "surface_partition_excess"
        );
        let mut topology = Vec::new();
        let mut rounding = Vec::new();
        let bottom = residual_intersection(
            &mask,
            &residual,
            "bottom_residual",
            38,
            &a,
            &mut topology,
            &mut rounding,
            &mut work,
        )
        .unwrap();
        assert_eq!(rounding.len(), 1);
        let change = &rounding[0];
        assert_eq!(change.slab, 38);
        assert_eq!(change.stage, "bottom_residual");
        assert_eq!((change.before, change.after), (upper, repaired));
        assert_eq!(change.residual_edge, edge);
        assert!(change.added_error_bound_mm >= a.quantum_mm);
        assert!(bottom.boundary_error_bound_mm > raw.boundary_error_bound_mm);
        assert!(bottom.boundary_error_bound_mm <= a.max_boundary_error_mm);
        let mut expected = observed;
        for r in &mut expected.regions {
            for p in &mut r.outer.points {
                if *p == upper {
                    *p = repaired;
                }
            }
        }
        assert_eq!(
            bottom.regions, expected.regions,
            "No other generated point/component changes"
        );
        assert!(
            bottom.rings().any(|r| r.points.contains(&lower)),
            "Already inward lower crossing remains unchanged"
        );
        assert!(purpose_subset(&bottom, &mask, &mut work).unwrap());
        assert!(purpose_subset(&bottom, &residual, &mut work).unwrap());
        let internal = residual
            .boolean(&bottom, BooleanOp::Difference, &a, &mut work)
            .unwrap()
            .polygons;
        assert!(purpose_subset(&internal, &residual, &mut work).unwrap());
        partition::audit(
            &residual,
            [&void, &bottom, &internal, &void],
            &a,
            &mut Vec::new(),
            &mut work,
        )
        .unwrap();
        // Inward numerical rounding is not permission to qualify exposed
        // complement slivers as internal. The separate strict purpose gate
        // must still withhold that recipe (ordinary compose retains its paths).
        let below: PolygonSet = serde_json::from_str(BELOW).unwrap();
        assert!(!purpose_subset(&internal, &below, &mut work).unwrap());
        assert_eq!(serde_json::to_vec(&residual).unwrap(), original_residual);
        assert_eq!(serde_json::to_vec(&mask).unwrap(), original_mask);
    }
    #[test]
    fn intersection_rounding_refuses_unattributed_points_and_exhausted_original_accuracy() {
        let (mask, residual) = data();
        let before = p::Point {
            x: 10939900,
            y: 10621884,
        };
        assert_eq!(
            inward_crossing(before, &mask, &residual, &mut budget())
                .unwrap_err()
                .code,
            "surface_intersection_rounding"
        );
        assert_eq!(
            inward_crossing(
                residual.regions[1].outer.points[7],
                &mask,
                &residual,
                &mut budget()
            )
            .unwrap_err()
            .code,
            "surface_intersection_rounding",
            "Original operand vertices cannot be reclassified as new crossings"
        );
        let raw: PolygonSet = serde_json::from_str(OBSERVED_BOTTOM).unwrap();
        let a = AccuracyPolicy {
            max_boundary_error_mm: raw.boundary_error_bound_mm,
            ..AccuracyPolicy::default()
        };
        // Raw intersection fits this tighter ceiling; the additional one-tick
        // construction must be charged and refused, never reset or waived.
        assert!(
            mask.boolean(&residual, BooleanOp::Intersection, &a, &mut budget())
                .is_ok()
        );
        assert_eq!(
            residual_intersection(
                &mask,
                &residual,
                "bottom_residual",
                38,
                &a,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut budget()
            )
            .unwrap_err()
            .code,
            "numeric_uncertainty"
        );
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            residual_intersection(
                &mask,
                &residual,
                "bottom_residual",
                38,
                &AccuracyPolicy::default(),
                &mut Vec::new(),
                &mut Vec::new(),
                &mut cancelled
            )
            .unwrap_err()
            .code,
            "cancelled"
        );
    }

    fn from_points(rings: &[&[(i64, i64)]]) -> PolygonSet {
        PolygonSet::from_rings(
            rings
                .iter()
                .map(|r| p::Ring {
                    points: r.iter().map(|&(x, y)| p::Point { x, y }).collect(),
                })
                .collect(),
            &AccuracyPolicy::default(),
            &mut budget(),
        )
        .unwrap()
    }
    /// A mask edge (0,0)->(100000,1) and a residual edge (100000,0)->(60000,1)
    /// cross at (71428.57, 0.714) at an angle of ~3.5e-5 rad: no corner of that
    /// rounding cell lies in both operands, so no unique inward rounding
    /// exists. The raw intersection is eroded by 2 ticks (far below 0.012 mm),
    /// losing only the sub-tick-wide wedge tip, the erosion is recorded with
    /// its first outside vertex, and the result is an exact subset of both.
    #[test]
    fn an_unroundable_crossing_is_tolerated_by_a_recorded_erosion_within_0_012_mm() {
        let a = AccuracyPolicy::default();
        let mask = from_points(&[&[(0, 0), (100_000, 1), (100_000, 1000), (0, 1000)]]);
        let residual = from_points(&[&[
            (0, -1000),
            (100_000, -1000),
            (100_000, 0),
            (60_000, 1),
            (0, 1000),
        ]]);
        let mut work = budget();
        let raw = mask
            .boolean(&residual, BooleanOp::Intersection, &a, &mut work)
            .unwrap()
            .polygons;
        let outside: Vec<p::Point> = raw
            .rings()
            .flat_map(|r| r.points.iter().copied())
            .filter(|&q| {
                !closed_point(&mask, q, &mut work).unwrap()
                    || !closed_point(&residual, q, &mut work).unwrap()
            })
            .collect();
        assert_eq!(outside.len(), 1, "{raw:?}");
        assert_eq!(
            inward_crossing(outside[0], &mask, &residual, &mut work)
                .unwrap_err()
                .code,
            "surface_intersection_rounding",
            "the strict rounding has no admissible corner"
        );
        let mut topology = Vec::new();
        let mut rounding = Vec::new();
        let result = residual_intersection(
            &mask,
            &residual,
            "bottom_residual",
            7,
            &a,
            &mut topology,
            &mut rounding,
            &mut work,
        )
        .unwrap();
        assert!(purpose_subset(&result, &mask, &mut work).unwrap());
        assert!(purpose_subset(&result, &residual, &mut work).unwrap());
        // The bulk survives: at most the thin wedge beyond x = 60000 and a
        // two-tick rim are lost.
        assert_eq!(result.regions.len(), 1);
        let (kept, whole) = (result.area_mm2(&a).unwrap(), raw.area_mm2(&a).unwrap());
        assert!(kept < whole && kept > 0.95 * whole, "{kept} {whole}");
        assert_eq!(rounding.len(), 1);
        let record = &rounding[0];
        assert_eq!(record.tolerated_erosion_mm, Some(2. * a.quantum_mm));
        assert_eq!(record.before, outside[0]);
        assert_eq!((record.slab, record.stage), (7, "bottom_residual"));
        assert!(record.tolerated_erosion_mm.unwrap() <= p::DONOR_RESOLUTION_MM);
        assert!(
            topology
                .iter()
                .any(|t| t.stage == "bottom_residual_tolerated_erosion")
        );
        // Serialized strict records keep their former shape.
        let strict = SurfaceIntersectionRounding {
            slab: 0,
            stage: "top_residual",
            before: outside[0],
            after: outside[0],
            mask_edge: [outside[0]; 2],
            residual_edge: [outside[0]; 2],
            added_error_bound_mm: 1e-5,
            tolerated_erosion_mm: None,
        };
        assert!(
            !serde_json::to_string(&strict)
                .unwrap()
                .contains("tolerated_erosion_mm")
        );
    }
    /// The erosion is the smallest step that makes an exact subset; a raw
    /// domain sticking one tick out of both operands keeps its bulk, loses a
    /// two-tick rim, and carries the erosion in its error bound.
    #[test]
    fn tolerated_erosion_keeps_the_bulk_and_folds_its_distance_into_the_bound() {
        let a = AccuracyPolicy::default();
        let operand = from_points(&[&[(0, 0), (1000, 0), (1000, 1000), (0, 1000)]]);
        let raw = from_points(&[&[(0, 0), (1001, 0), (1001, 1000), (0, 1000)]]);
        let mut work = budget();
        let mut topology = Vec::new();
        let mut rounding = Vec::new();
        let eroded = eroded_intersection(
            &raw,
            &operand,
            &operand,
            "shell_residual",
            3,
            &a,
            &mut topology,
            &mut rounding,
            p::error("surface_intersection_rounding", "test refusal"),
            &mut work,
        )
        .unwrap();
        assert!(purpose_subset(&eroded, &operand, &mut work).unwrap());
        let area = eroded.area_mm2(&a).unwrap();
        let expected = (997. * 996.) * a.quantum_mm * a.quantum_mm;
        assert!((area - expected).abs() < 1e-12, "{area} {expected}");
        assert_eq!(rounding[0].tolerated_erosion_mm, Some(2. * a.quantum_mm));
        assert_eq!(rounding[0].before, p::Point { x: 1001, y: 0 });
        assert!(eroded.boundary_error_bound_mm >= raw.boundary_error_bound_mm + 2. * a.quantum_mm);
    }
}
