//! Exact nominal allowance admission. Bounds construct candidates only; every
//! admission uses the actual polygon, including all holes and disconnected parts.
//! Propagated positional uncertainty remains on the generated domains. These
//! integer predicates do not qualify physical boundary placement.
use super::*;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CenterRule {
    DirectTargetInset,
    /// Local extensions of a directly inset rectangular contour. The actual
    /// contour gains four tip/shoulder detours; positive adjustments retain
    /// the explicitly named base rule's core. The actual expanded envelope
    /// and added contour length require separate signed material accounting.
    /// This is construction metadata, never coverage or allocation admission.
    BackedRectangleCorners {
        base: Box<CenterRule>,
        target_bounds_ticks: [[i64; 2]; 2],
        tip_inset_ticks: i64,
        corners: [RectangleCorner; 4],
    },
    /// All directly inset rectangular components are extended together.
    /// Their original order and exact corner geometry are replayed from source.
    BackedRectangleComponents {
        base: Box<CenterRule>,
        tip_inset_ticks: i64,
        components: Vec<RectangleComponent>,
    },
    /// A box candidate from actual allowance extrema and exposed axis-aligned
    /// target sides. It is never an admission proof: every edge is rechecked.
    AllowanceBounds {
        bounds_ticks: [[i64; 2]; 2],
        radius_mm: f64,
    },
    /// A source-target inset that gives up overlap reach when the admitted
    /// allowance fallback cannot fit a later solid ownership miter.
    /// Exact capsule admission still decides whether its retained contour
    /// fits the actual allowance; the full target remains unchanged.
    TargetInset {
        inset_mm: f64,
    },
    AllowanceInset {
        inset_mm: f64,
    },
}

/// Actual integer geometry of one emitted corner, in contour traversal order.
/// Retaining both source and base vertices makes the unchanged row core and
/// the deliberately added contour material independently reconstructible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RectangleCorner {
    pub target_corner_ticks: [i64; 2],
    pub base_corner_ticks: [i64; 2],
    pub incoming_shoulder_ticks: [i64; 2],
    pub tip_ticks: [i64; 2],
    pub outgoing_shoulder_ticks: [i64; 2],
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RectangleComponent {
    pub target_bounds_ticks: [[i64; 2]; 2],
    pub corners: [RectangleCorner; 4],
}
impl CenterRule {
    pub(super) fn base_for_corner_accounting(&self) -> Option<&CenterRule> {
        match self {
            Self::BackedRectangleCorners { base, .. }
            | Self::BackedRectangleComponents { base, .. } => Some(base.as_ref()),
            _ => None,
        }
    }
    /// Heap storage only: boxed bases and any retained component metadata.
    /// Callers reserve this before cloning and retain it with the accounting.
    pub(super) fn retained_bytes(&self) -> p::Result<u64> {
        let mut bytes = 0u64;
        let mut rule = self;
        loop {
            let (base, extra) = match rule {
                Self::BackedRectangleCorners { base, .. } => (base, 0),
                Self::BackedRectangleComponents {
                    base, components, ..
                } => {
                    let extra = components
                        .capacity()
                        .checked_mul(std::mem::size_of::<RectangleComponent>())
                        .ok_or_else(|| {
                            p::error("resource_budget", "Corner component capacity overflow")
                        })?;
                    (base, extra)
                }
                _ => break,
            };
            bytes = bytes
                .checked_add(std::mem::size_of::<Self>() as u64)
                .and_then(|v| v.checked_add(extra as u64))
                .ok_or_else(|| p::error("resource_budget", "Corner rule capacity overflow"))?;
            rule = base;
        }
        Ok(bytes)
    }
}

fn edges(p: &PolygonSet) -> impl Iterator<Item = (p::Point, p::Point)> + '_ {
    p.rings().flat_map(|r| {
        r.points
            .iter()
            .copied()
            .zip(r.points.iter().copied().cycle().skip(1))
            .take(r.points.len())
    })
}
fn cross(a: p::Point, z: p::Point, c: p::Point) -> i128 {
    (z.x as i128 - a.x as i128) * (c.y as i128 - a.y as i128)
        - (z.y as i128 - a.y as i128) * (c.x as i128 - a.x as i128)
}
fn on(p: p::Point, a: p::Point, z: p::Point) -> bool {
    cross(a, z, p) == 0
        && (a.x.min(z.x)..=a.x.max(z.x)).contains(&p.x)
        && (a.y.min(z.y)..=a.y.max(z.y)).contains(&p.y)
}
fn proper_cross(a: p::Point, z: p::Point, c: p::Point, d: p::Point) -> bool {
    let (x, y, u, v) = (
        cross(a, z, c),
        cross(a, z, d),
        cross(c, d, a),
        cross(c, d, z),
    );
    x != 0 && y != 0 && u != 0 && v != 0 && x.signum() != y.signum() && u.signum() != v.signum()
}
/// Exact half-grid midpoint classification: -1 outside, 0 boundary, 1 inside.
fn ring_location(r: &p::Ring, x: i128, y: i128) -> i8 {
    let mut winding = 0i32;
    for (a, z) in r.points.iter().zip(r.points.iter().cycle().skip(1)) {
        let (ax, ay, zx, zy) = (
            2 * a.x as i128,
            2 * a.y as i128,
            2 * z.x as i128,
            2 * z.y as i128,
        );
        let side = (zx - ax) * (y - ay) - (zy - ay) * (x - ax);
        if side == 0
            && (ax.min(zx)..=ax.max(zx)).contains(&x)
            && (ay.min(zy)..=ay.max(zy)).contains(&y)
        {
            return 0;
        }
        if ay <= y && zy > y && side > 0 {
            winding += 1;
        }
        if ay > y && zy <= y && side < 0 {
            winding -= 1;
        }
    }
    if winding == 0 { -1 } else { 1 }
}
fn location(p: &PolygonSet, a: p::Point, z: p::Point) -> i8 {
    let (x, y) = (a.x as i128 + z.x as i128, a.y as i128 + z.y as i128);
    let mut boundary = false;
    for r in &p.regions {
        match ring_location(&r.outer, x, y) {
            -1 => continue,
            0 => {
                boundary = true;
                continue;
            }
            _ => {}
        }
        let mut outside = false;
        for h in &r.holes {
            match ring_location(h, x, y) {
                1 => {
                    outside = true;
                    break;
                }
                0 => {
                    outside = true;
                    boundary = true;
                }
                _ => {}
            }
        }
        if !outside {
            return 1;
        }
    }
    if boundary { 0 } else { -1 }
}
/// No output polygon is synthesized for a yes/no subset decision. Every inner
/// edge is split at exact boundary vertices, with proper crossings refused;
/// opposite coincident winding and enclosed excluded holes are also checked.
pub(super) fn subset(
    inner: &PolygonSet,
    outer: &PolygonSet,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    subset_impl(inner, outer, b, None)
}

#[derive(Debug, Clone, Copy)]
pub(super) enum SubsetRefusal {
    ProperCross([p::Point; 2], [p::Point; 2]),
    ReverseSharedEdge([p::Point; 2], [p::Point; 2]),
    InnerIntervalOutside([p::Point; 2]),
    OuterIntervalInside([p::Point; 2]),
}

#[cfg(test)]
pub(super) fn subset_with_refusal(
    inner: &PolygonSet,
    outer: &PolygonSet,
    b: &mut WorkBudget,
) -> p::Result<(bool, Option<SubsetRefusal>)> {
    let mut refusal = None;
    let result = subset_impl(inner, outer, b, Some(&mut refusal))?;
    Ok((result, refusal))
}

fn subset_impl(
    inner: &PolygonSet,
    outer: &PolygonSet,
    b: &mut WorkBudget,
    mut refusal: Option<&mut Option<SubsetRefusal>>,
) -> p::Result<bool> {
    let inner_n: usize = inner.rings().map(|r| r.points.len()).sum();
    let outer_n: usize = outer.rings().map(|r| r.points.len()).sum();
    for (a, z) in edges(inner) {
        let mut cuts = Vec::new();
        grow(&mut cuts, b)?;
        cuts.push(a);
        grow(&mut cuts, b)?;
        cuts.push(z);
        for (c, d) in edges(outer) {
            b.charge(0, 1)?;
            if proper_cross(a, z, c, d) {
                if let Some(slot) = refusal.as_deref_mut() {
                    *slot = Some(SubsetRefusal::ProperCross([a, z], [c, d]));
                }
                return Ok(false);
            }
            if cross(a, z, c) == 0 && cross(a, z, d) == 0 {
                let axis = if a.x != z.x { 0 } else { 1 };
                let v = |p: p::Point| if axis == 0 { p.x } else { p.y };
                if v(a).min(v(z)).max(v(c).min(v(d))) < v(a).max(v(z)).min(v(c).max(v(d)))
                    && (v(z) as i128 - v(a) as i128) * (v(d) as i128 - v(c) as i128) < 0
                {
                    if let Some(slot) = refusal.as_deref_mut() {
                        *slot = Some(SubsetRefusal::ReverseSharedEdge([a, z], [c, d]));
                    }
                    return Ok(false);
                }
            }
            for point in [c, d] {
                if on(point, a, z) {
                    grow(&mut cuts, b)?;
                    cuts.push(point);
                }
            }
        }
        b.charge(
            0,
            (cuts.len() as u64).saturating_mul(cuts.len().max(1).ilog2() as u64 + 1),
        )?;
        cuts.sort_unstable_by_key(|p| (p.x, p.y));
        cuts.dedup();
        for pair in cuts.windows(2) {
            b.charge(0, outer_n as u64)?;
            if location(outer, pair[0], pair[1]) < 0 {
                if let Some(slot) = refusal.as_deref_mut() {
                    *slot = Some(SubsetRefusal::InnerIntervalOutside([pair[0], pair[1]]));
                }
                return Ok(false);
            }
        }
    }
    // A bounded void can be enclosed by point-touching OUTER rings, without
    // being represented as a hole. Every outer boundary has exterior on one
    // side, so no open piece of it may lie strictly inside a true subset.
    // Split at inner vertices: a whole-edge midpoint can sit on the boundary
    // even when another portion of the same edge intrudes into the inner set.
    for (a, z) in edges(outer) {
        let intrudes = b.temporary(|b| {
            let mut cuts = Vec::new();
            grow(&mut cuts, b)?;
            cuts.push(a);
            grow(&mut cuts, b)?;
            cuts.push(z);
            for point in inner.rings().flat_map(|ring| &ring.points) {
                b.charge(0, 1)?;
                if on(*point, a, z) {
                    grow(&mut cuts, b)?;
                    cuts.push(*point);
                }
            }
            b.charge(
                0,
                (cuts.len() as u64).saturating_mul(cuts.len().max(1).ilog2() as u64 + 1),
            )?;
            cuts.sort_unstable_by_key(|p| (p.x, p.y));
            cuts.dedup();
            for pair in cuts.windows(2) {
                b.charge(0, inner_n as u64)?;
                if location(inner, pair[0], pair[1]) > 0 {
                    return Ok((Some([pair[0], pair[1]]), 0));
                }
            }
            Ok((None, 0))
        })?;
        if let Some(edge) = intrudes {
            if let Some(slot) = refusal.as_deref_mut() {
                *slot = Some(SubsetRefusal::OuterIntervalInside(edge));
            }
            return Ok(false);
        }
    }
    Ok(true)
}

/// Candidate overlap is clipped to actual existing walls and the unchanged
/// source. Its nominal reach alone is never the final overlap certificate.
pub(super) fn overlap_allowance(
    target: &PolygonSet,
    input: LayerInput<'_>,
    reach: f64,
    policy: &FillPolicy,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    overlap_allowance_with_junctions(target, input, reach, policy, None, records, b)
}

pub(super) fn overlap_allowance_with_junctions(
    target: &PolygonSet,
    input: LayerInput<'_>,
    reach: f64,
    policy: &FillPolicy,
    backing: Option<&JunctionBacking<'_>>,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    let a = &policy.accuracy;
    let grown = if reach == 0. {
        copy_polygon(target, b)?
    } else {
        record(
            target.offset(reach, p::OffsetJoin::Miter { limit: 2. }, a, b)?,
            "wall_overlap_allowance",
            records,
            b,
        )?
    };
    let backed = boolean(
        target,
        &input.walls.coverage,
        BooleanOp::Union,
        "target_or_existing_walls",
        a,
        records,
        b,
    )?;
    let backed = if let Some(junction) = backing {
        if junction.generation.junction_paths.is_empty()
            || junction.generation.junction_paths.len()
                != junction.generation.junction_certificates.len()
            || junction.generation.object_id != input.section.object.id
            || junction.generation.source_sha256 != input.section.object.geometry.artifact.sha256
            || junction.generation.layer_index != input.section.slab.index
            || junction.coverage.regions.is_empty()
        {
            return Err(p::error(
                "fill_junction_backing",
                "Junction backing does not bind this actual source section",
            ));
        }
        boolean(
            &backed,
            junction.coverage,
            BooleanOp::Union,
            "target_walls_and_verified_junctions",
            a,
            records,
            b,
        )?
    } else {
        backed
    };
    let allowed = boolean(
        &grown,
        &backed,
        BooleanOp::Intersection,
        if backing.is_some() {
            "overlap_only_existing_walls_and_junctions"
        } else {
            "overlap_only_existing_walls"
        },
        a,
        records,
        b,
    )?;
    boolean(
        &allowed,
        &input.section.polygons,
        BooleanOp::Intersection,
        "allowance_inside_source",
        a,
        records,
        b,
    )
}

/// Necessary work for the actual finer boundary samples, index construction
/// and the adaptive cells already visited by the coarse pass. This is a lower
/// bound, not a promise that additional tree visits/cells or time will fit.
/// An optional refinement that cannot even pay this work retains the coarse
/// failure; no finer geometric step or overlap tolerance is invented here.
fn refinement_work_admitted(
    beyond: &PolygonSet,
    target: &PolygonSet,
    step: f64,
    coarse_cells: u64,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    b.checkpoint()?;
    let count_edges = |p: &PolygonSet| {
        p.rings()
            .try_fold(0u64, |n, ring| n.checked_add(ring.points.len() as u64))
    };
    let Some((target_edges, beyond_edges)) = count_edges(target).zip(count_edges(beyond)) else {
        return Ok(false);
    };
    // The checker builds the target index twice and excess index once. Each
    // construction charges n for storage setup and at least n for its root.
    // Every adaptive cell charges 1 + at least one excess-index node + all
    // excess vertices for containment, even if it is immediately discarded.
    let required = target_edges
        .checked_mul(4)
        .and_then(|n| n.checked_add(beyond_edges.checked_mul(2)?))
        .and_then(|n| n.checked_add(coarse_cells.checked_mul(beyond_edges.checked_add(2)?)?))
        .and_then(|n| n.checked_add(1)); // adaptive stack setup
    let Some(mut required) = required else {
        return Ok(false);
    };
    let available = b.backend_allowance().0;
    if required
        .checked_add(beyond_edges)
        .is_none_or(|n| n > available)
    {
        return Ok(false);
    }
    b.charge(0, beyond_edges)?; // the admission scan itself is actual spent work
    let available = b.backend_allowance().0;
    for (a, z) in edges(beyond) {
        b.checkpoint()?;
        // Match measure_edges' actual coordinates/count, including its
        // existing ten-million-samples-per-edge implementation limit.
        let a = [
            a.x as f64 * beyond.quantum_mm,
            a.y as f64 * beyond.quantum_mm,
        ];
        let z = [
            z.x as f64 * beyond.quantum_mm,
            z.y as f64 * beyond.quantum_mm,
        ];
        let count = ((a[0] - z[0]).hypot(a[1] - z[1]) / step).ceil().max(1.);
        if !count.is_finite() || count > 10_000_000. {
            return Ok(false);
        }
        // n is charged before sampling; n+1 samples each visit at least the
        // source index root. Extra BVH work still belongs to the real checker.
        let Some(next) = (count as u64)
            .checked_mul(2)
            .and_then(|n| n.checked_add(1))
            .and_then(|n| required.checked_add(n))
        else {
            return Ok(false);
        };
        required = next;
        if required > available {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Recheck an inconclusive coarse overlap measurement with the SAME whole-
/// region checker and unchanged error/limit. The step is derived from actual
/// remaining distance headroom, never subtracted wholesale from the policy.
/// At most one refinement is attempted, on the original metered WorkBudget.
pub(super) fn measure_overlap(
    beyond: &PolygonSet,
    target: &PolygonSet,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<walls::RegionMeasure> {
    let error = beyond
        .boundary_error_bound_mm
        .max(target.boundary_error_bound_mm);
    // RegionMeasure owns no heap storage. Release each checker's completed
    // distance indexes before a refinement, retaining all spent work/time.
    let measure = |step: f64, b: &mut WorkBudget| {
        b.temporary(|b| {
            let result =
                walls::measure_fill_excess(beyond, target, step, error, policy.wall_overlap_mm, b)
                    .map_err(failure)?;
            Ok((result, 0))
        })
    };
    let measured = measure(policy.overlap_check_step_mm, b)?;
    if measured.maximum_distance_upper_bound_mm <= policy.wall_overlap_mm {
        return Ok(measured);
    }
    // measure_fill_excess adds actual cell radius, four ticks of evaluation
    // roundoff, and this propagated error. Its boundary term is step/2.
    let headroom = (((policy.wall_overlap_mm - measured.maximum_observed_distance_mm).next_down()
        - error)
        .next_down()
        - (4. * policy.accuracy.quantum_mm).next_up())
    .next_down();
    if !headroom.is_finite()
        || headroom < policy.accuracy.quantum_mm
        || headroom >= policy.overlap_check_step_mm
    {
        return Ok(measured);
    }
    if !refinement_work_admitted(beyond, target, headroom, measured.cells, b)? {
        return Ok(measured);
    }
    measure(headroom, b)
}

fn corner_contour(
    base: &PolygonSet,
    target_bounds: [[i64; 2]; 2],
    tip_inset: i64,
    a: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<Option<(PolygonSet, [RectangleCorner; 4])>> {
    let Some([lo, hi]) = super::solid::rectangular_bounds(base, b)? else {
        return Ok(None);
    };
    let [source_lo, source_hi] = target_bounds;
    let q = Quantizer::new(a)?;
    for [x, y] in target_bounds {
        q.check_point(p::Point { x, y })?;
    }
    let inset = lo[0] - source_lo[0];
    if inset <= tip_inset
        || tip_inset < 0
        || lo[1] - source_lo[1] != inset
        || source_hi[0] - hi[0] != inset
        || source_hi[1] - hi[1] != inset
    {
        return Ok(None);
    }
    let extension = inset - tip_inset;
    // Take the longest local shoulder that leaves at least half of EVERY
    // original edge between its two corner detours. A longer shoulder avoids
    // acute tips without enlarging the row core or adding contour vertices.
    let shoulder = (hi[0] - lo[0]).min(hi[1] - lo[1]) / 4;
    // Tip interior angle = pi/2 - 2*atan(extension/(shoulder+extension)).
    // Miter2 needs angle >=pi/3, equivalently a >= (1+sqrt(3))*extension.
    // Square that positive inequality in integers; no angle tolerance or
    // backend bevel is allowed to silently change the specified tip.
    let (a_ticks, d_ticks) = (shoulder as i128, extension as i128);
    if a_ticks * a_ticks - 2 * a_ticks * d_ticks - 2 * d_ticks * d_ticks < 0 {
        return Ok(None);
    }
    let corners = [
        [lo[0], lo[1]],
        [hi[0], lo[1]],
        [hi[0], hi[1]],
        [lo[0], hi[1]],
    ];
    let source = [
        [source_lo[0], source_lo[1]],
        [source_hi[0], source_lo[1]],
        [source_hi[0], source_hi[1]],
        [source_lo[0], source_hi[1]],
    ];
    b.charge(0, 4)?;
    let geometry = std::array::from_fn(|i| {
        let here = corners[i];
        let before = corners[(i + 3) % 4];
        let after = corners[(i + 1) % 4];
        let u = [
            (here[0] - before[0]).signum(),
            (here[1] - before[1]).signum(),
        ];
        let v = [(after[0] - here[0]).signum(), (after[1] - here[1]).signum()];
        let inward = [-u[1] - v[1], u[0] + v[0]];
        RectangleCorner {
            target_corner_ticks: source[i],
            base_corner_ticks: here,
            incoming_shoulder_ticks: [here[0] - u[0] * shoulder, here[1] - u[1] * shoulder],
            tip_ticks: [
                source[i][0] + inward[0] * tip_inset,
                source[i][1] + inward[1] * tip_inset,
            ],
            outgoing_shoulder_ticks: [here[0] + v[0] * shoulder, here[1] + v[1] * shoulder],
        }
    });
    reserve::<p::Point>(12, b)?;
    let mut points = Vec::with_capacity(12);
    for corner in &geometry {
        points.extend(
            [
                corner.incoming_shoulder_ticks,
                corner.tip_ticks,
                corner.outgoing_shoulder_ticks,
            ]
            .map(|[x, y]| p::Point { x, y }),
        );
    }
    reserve::<p::Ring>(1, b)?;
    let mut result = PolygonSet::from_rings(vec![p::Ring { points }], a, b)?;
    // Integer vertices are deliberate new paths, not a moved source or a
    // numerical correction. Preserve the complete inherited center bound.
    result.boundary_error_bound_mm = base.boundary_error_bound_mm;
    if !subset(base, &result, b)? {
        return Ok(None);
    }
    Ok(Some((result, geometry)))
}

/// Build every separate rectangular corner from its unique original target
/// component. A partial set is never a candidate for whole-center admission.
fn corner_components(
    center: &PolygonSet,
    target: &PolygonSet,
    inset_ticks: i64,
    tip_inset_ticks: i64,
    a: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<Option<(PolygonSet, Vec<RectangleComponent>)>> {
    // At zero inset, tips on vertex-touching source rectangles can contact.
    // The multi-ring constructor must decline before normalization can error.
    if center.regions.len() < 2 || tip_inset_ticks <= 0 {
        return Ok(None);
    }
    reserve::<p::Ring>(center.regions.len(), b)?;
    reserve::<RectangleComponent>(center.regions.len(), b)?;
    let mut rings = Vec::with_capacity(center.regions.len());
    let mut components = Vec::with_capacity(center.regions.len());
    for index in 0..center.regions.len() {
        b.charge(0, 1)?;
        let region = center.select_region(index, a, b)?;
        let Some([lo, hi]) = super::solid::rectangular_bounds(&region, b)? else {
            return Ok(None);
        };
        let expected = [
            [lo[0] - inset_ticks, lo[1] - inset_ticks],
            [hi[0] + inset_ticks, hi[1] + inset_ticks],
        ];
        let mut matches = 0;
        for target_index in 0..target.regions.len() {
            b.charge(0, 1)?;
            let source = target.select_region(target_index, a, b)?;
            if super::solid::rectangular_bounds(&source, b)? == Some(expected) {
                matches += 1;
            }
        }
        if matches != 1 {
            return Ok(None);
        }
        let Some((candidate, corners)) = corner_contour(&region, expected, tip_inset_ticks, a, b)?
        else {
            return Ok(None);
        };
        if candidate.regions.len() != 1 || !candidate.regions[0].holes.is_empty() {
            return Ok(None);
        }
        rings.push(candidate.regions.into_iter().next().unwrap().outer);
        components.push(RectangleComponent {
            target_bounds_ticks: expected,
            corners,
        });
    }
    let mut candidate = PolygonSet::from_rings(rings, a, b)?;
    candidate.boundary_error_bound_mm = center.boundary_error_bound_mm;
    if candidate.regions.len() != center.regions.len() || !subset(center, &candidate, b)? {
        return Ok(None);
    }
    Ok(Some((candidate, components)))
}

/// The round bead and the miter ownership envelope are different geometries.
/// Check the ACTUAL offset too; miter2 alone does not imply wall admission.
/// No topology-changing offset or contact normalization can qualify a tip.
fn corner_envelope_admitted(
    center: &PolygonSet,
    allowance: &PolygonSet,
    spacing: f64,
    a: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    b.temporary(|b| {
        let offset = center.offset(spacing / 2., p::OffsetJoin::Miter { limit: 2. }, a, b)?;
        let topology = &offset.generated_topology;
        let unchanged = !center.regions.is_empty()
            && offset.input_components == center.regions.len()
            && offset.output_components == center.regions.len()
            && offset.input_holes == 0
            && offset.output_holes == 0
            && offset.vanished_input_components.is_empty()
            && offset.split_input_components.is_empty()
            && offset.filled_input_holes.is_empty()
            && offset.polygons.generated_hole_contacts.is_empty()
            && topology.split_contacts.is_empty()
            && topology.vertex_on_segment_contacts.is_empty()
            && topology.zero_area_cycles.is_empty()
            && topology.recomposed_walks.is_empty()
            && topology.snapped_contacts.is_empty()
            && topology.orientation_corrections.is_empty()
            && topology.exact_hole_contact_walks.is_empty()
            && topology.candidate_attempts.is_empty();
        Ok((unchanged && subset(&offset.polygons, allowance, b)?, 0))
    })
}

/// Cover a backed right-angle corner without expanding the funded row core.
/// For inner radius R, 2*t*t <= R*R proves the source corner lies in the disk
/// centered t ticks inward on each axis. R reserves the unchanged complete
/// sweep-error ceiling, not a guessed geometric margin. Every complete disk
/// and connecting leg still faces exact admission in the actual allowance.
pub(super) fn backed_rectangle_corners(
    center: &PolygonSet,
    rule: &CenterRule,
    target: &PolygonSet,
    input: LayerInput<'_>,
    inset: f64,
    policy: &FillPolicy,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<Option<(PolygonSet, CenterRule, PolygonSet)>> {
    backed_rectangle_corners_with_junctions(
        center, rule, target, input, inset, policy, None, records, b,
    )
}

pub(super) fn backed_rectangle_corners_with_junctions(
    center: &PolygonSet,
    rule: &CenterRule,
    target: &PolygonSet,
    input: LayerInput<'_>,
    inset: f64,
    policy: &FillPolicy,
    backing: Option<&JunctionBacking<'_>>,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<Option<(PolygonSet, CenterRule, PolygonSet)>> {
    // With actual source-replayed J0 backing, rebuild from the original target
    // once. The old simple/AllowanceBounds centre can be uniformly inset yet
    // still carry a different offset error or miss its four corner tips.
    let backed_allowance = if let Some(junction) = backing {
        Some(overlap_allowance_with_junctions(
            target, input, policy.wall_overlap_mm, policy, Some(junction), records, b,
        )?)
    } else {
        None
    };
    let direct_rule = CenterRule::DirectTargetInset;
    let rebuilt_center = if let Some(allowance) = backed_allowance.as_ref() {
        let candidate = domain(
            target, allowance, inset, &direct_rule, 0., &policy.accuracy, records, b,
        )?;
        if !admits(&candidate, allowance, policy.width_mm / 2., &policy.accuracy, b)? {
            return Ok(None);
        }
        Some(candidate)
    } else {
        None
    };
    let (center, rule) = if let Some(rebuilt) = rebuilt_center.as_ref() {
        (rebuilt, &direct_rule)
    } else {
        (center, rule)
    };
    if !matches!(rule, CenterRule::DirectTargetInset) {
        return Ok(None);
    }
    if center.regions.is_empty() {
        return Ok(None);
    }
    let q = Quantizer::new(&policy.accuracy)?;
    let delta = q.tick(inset)?;
    let single_bounds = if center.regions.len() == 1 {
        let Some([lo, hi]) = super::solid::rectangular_bounds(center, b)? else {
            return Ok(None);
        };
        let expected = [
            [lo[0] - delta, lo[1] - delta],
            [hi[0] + delta, hi[1] + delta],
        ];
        let mut matches = false;
        for index in 0..target.regions.len() {
            let region = target.select_region(index, &policy.accuracy, b)?;
            if super::solid::rectangular_bounds(&region, b)? == Some(expected) {
                matches = true;
                break;
            }
        }
        if !matches {
            return Ok(None);
        }
        Some(expected)
    } else {
        None
    };
    let radius = policy.width_mm / 2.;
    let inner = (radius - policy.accuracy.max_boundary_error_mm).next_down();
    if inner <= 0. {
        return Ok(None);
    }
    let mut inner_ticks = q.tick(inner)?;
    if q.mm(inner_ticks).next_up() > inner {
        inner_ticks -= 1;
    }
    let mut low = 0i64;
    let mut high = inner_ticks;
    while low < high {
        b.charge(0, 1)?;
        let mid = low + (high - low + 1) / 2;
        if 2 * (mid as i128) * (mid as i128) <= (inner_ticks as i128) * (inner_ticks as i128) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let (candidate, single_corners, components) = if let Some(expected) = single_bounds {
        let Some((candidate, corners)) =
            corner_contour(center, expected, low, &policy.accuracy, b)?
        else {
            return Ok(None);
        };
        (candidate, Some(corners), Vec::new())
    } else {
        let Some((candidate, components)) =
            corner_components(center, target, delta, low, &policy.accuracy, b)?
        else {
            return Ok(None);
        };
        (candidate, None, components)
    };
    let allowance = if let Some(allowance) = backed_allowance {
        allowance
    } else {
        overlap_allowance(target, input, policy.wall_overlap_mm, policy, records, b)?
    };
    if !admits(&candidate, &allowance, radius, &policy.accuracy, b)? {
        return Ok(None);
    }
    let height = q.mm(input.section.slab.top - input.section.slab.bottom);
    let spacing = policy.width_mm - height * (1. - std::f64::consts::PI / 4.);
    if !corner_envelope_admitted(&candidate, &allowance, spacing, &policy.accuracy, b)? {
        return Ok(None);
    }
    reserve::<CenterRule>(1, b)?;
    let rule = if let (Some(expected), Some(corners)) = (single_bounds, single_corners) {
        CenterRule::BackedRectangleCorners {
            base: Box::new(CenterRule::DirectTargetInset),
            target_bounds_ticks: expected,
            tip_inset_ticks: low,
            corners,
        }
    } else {
        CenterRule::BackedRectangleComponents {
            base: Box::new(CenterRule::DirectTargetInset),
            tip_inset_ticks: low,
            components,
        }
    };
    Ok(Some((candidate, rule, allowance)))
}
fn checked_product(a: i128, z: i128) -> p::Result<i128> {
    a.checked_mul(z).ok_or_else(|| {
        p::error(
            "numeric_overflow",
            "Exact fill-allowance distance exceeds i128.",
        )
    })
}
fn point_clear(point: p::Point, a: p::Point, z: p::Point, r2: i128) -> p::Result<bool> {
    let (dx, dy) = (z.x as i128 - a.x as i128, z.y as i128 - a.y as i128);
    let (px, py) = (point.x as i128 - a.x as i128, point.y as i128 - a.y as i128);
    let length2 = dx * dx + dy * dy;
    let dot = px * dx + py * dy;
    if dot <= 0 {
        return Ok(px * px + py * py >= r2);
    }
    if dot >= length2 {
        return Ok((px - dx) * (px - dx) + (py - dy) * (py - dy) >= r2);
    }
    let det = dx * py - dy * px;
    Ok(checked_product(det, det)? >= checked_product(r2, length2)?)
}
/// Convert a positive nominal radius outward on the same integer grid used
/// by both contour and single-span admission. Physical placement uncertainty
/// is not replaced by this exact nominal distance check.
fn outward_radius_ticks(radius: f64, a: &AccuracyPolicy) -> p::Result<i64> {
    if !radius.is_finite() || radius <= 0. {
        return Err(p::error(
            "fill_allowance",
            "Capsule radius must be finite and positive",
        ));
    }
    let q = Quantizer::new(a)?;
    let mut r = q.tick(radius)?;
    if q.mm(r) < radius {
        r = r
            .checked_add(1)
            .ok_or_else(|| p::error("numeric_overflow", "Bead radius overflow"))?;
    }
    Ok(r)
}

/// Shared capsule/boundary distances. Contour admission supplies subset();
/// single-span admission supplies endpoint membership. With positive radius,
/// every centerline exit, including a boundary-vertex touch, fails this check.
fn capsule_boundary_clear(
    [c, d]: [p::Point; 2],
    allowance: &PolygonSet,
    r: i64,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    let r2 = checked_product(r as i128, r as i128)?;
    for (x, y) in edges(allowance) {
        b.charge(0, 1)?;
        if c.x.min(d.x) as i128 - x.x.max(y.x) as i128 >= r as i128
            || x.x.min(y.x) as i128 - c.x.max(d.x) as i128 >= r as i128
            || c.y.min(d.y) as i128 - x.y.max(y.y) as i128 >= r as i128
            || x.y.min(y.y) as i128 - c.y.max(d.y) as i128 >= r as i128
        {
            continue;
        }
        if proper_cross(c, d, x, y)
            || !point_clear(c, x, y, r2)?
            || !point_clear(d, x, y, r2)?
            || !point_clear(x, c, d, r2)?
            || !point_clear(y, c, d, r2)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Check the entire actual span and endpoint disks in the already validated
/// fill allowance. No temporary PolygonSet, offset or sweep is synthesized.
/// Source/topology validation remains the existing fill intake responsibility;
/// this geometric predicate supplies no new qualification or trusted flag.
pub(super) fn admits_span(
    span: [p::Point; 2],
    allowance: &PolygonSet,
    radius_mm: f64,
    accuracy: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    b.checkpoint()?;
    let q = Quantizer::new(accuracy)?;
    let r = outward_radius_ticks(radius_mm, accuracy)?;
    for point in span {
        q.check_point(point)?;
    }
    if allowance.quantum_mm != accuracy.quantum_mm
        || !allowance.boundary_error_bound_mm.is_finite()
        || allowance.boundary_error_bound_mm < 0.
        || allowance.boundary_error_bound_mm > accuracy.max_boundary_error_mm
    {
        return Err(p::error(
            "numeric_uncertainty",
            "Span allowance units/error disagree with policy",
        ));
    }
    for ring in allowance.rings() {
        if ring.points.len() < 3 {
            return Err(p::error(
                "collapsed_contour",
                "Span allowance needs complete actual rings",
            ));
        }
        // Charge both endpoint winding scans here. Coordinate/ring checks
        // are borrowed and bounded; the existing polygon validation is not
        // reimplemented or bypassed through a fabricated two-point polygon.
        b.charge(
            0,
            (ring.points.len() as u64)
                .checked_mul(3)
                .ok_or_else(|| p::error("resource_budget", "Span admission work overflow"))?,
        )?;
        for (point, next) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            q.check_point(*point)?;
            if point == next {
                return Err(p::error(
                    "collapsed_edge",
                    "Span allowance has a zero-length edge",
                ));
            }
        }
    }
    if location(allowance, span[0], span[0]) != 1 || location(allowance, span[1], span[1]) != 1 {
        return Ok(false);
    }
    capsule_boundary_clear(span, allowance, r, b)
}

/// All round segment sweeps of this center boundary lie in the allowance.
/// Exact tangency is valid nominally; inherited numerical uncertainty is not
/// deleted or called physical clearance. Bounding boxes only skip distant pairs.
pub(super) fn admits(
    center: &PolygonSet,
    allowance: &PolygonSet,
    radius: f64,
    a: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    let r = outward_radius_ticks(radius, a)?;
    if !subset(center, allowance, b)? {
        return Ok(false);
    }
    for span in edges(center) {
        if !capsule_boundary_clear([span.0, span.1], allowance, r, b)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn domain(
    target: &PolygonSet,
    allowance: &PolygonSet,
    inset: f64,
    rule: &CenterRule,
    adjustment: f64,
    a: &AccuracyPolicy,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    if let CenterRule::BackedRectangleCorners {
        base,
        target_bounds_ticks,
        tip_inset_ticks,
        corners,
    } = rule
    {
        if !matches!(base.as_ref(), CenterRule::DirectTargetInset) {
            return Err(p::error(
                "fill_corner_source",
                "Corner construction requires its actual direct-inset base",
            ));
        }
        let result = domain(target, allowance, inset, base, adjustment, a, records, b)?;
        if adjustment != 0. {
            return Ok(result);
        }
        let (result, actual) =
            corner_contour(&result, *target_bounds_ticks, *tip_inset_ticks, a, b)?.ok_or_else(
                || {
                    p::error(
                        "fill_corner_source",
                        "Corner construction no longer matches its source inset",
                    )
                },
            )?;
        if actual != *corners {
            return Err(p::error(
                "fill_corner_source",
                "Corner metadata differs from its actual source construction",
            ));
        }
        return Ok(result);
    }
    if let CenterRule::BackedRectangleComponents {
        base,
        tip_inset_ticks,
        components,
    } = rule
    {
        if !matches!(base.as_ref(), CenterRule::DirectTargetInset) || components.len() < 2 {
            return Err(p::error(
                "fill_corner_source",
                "Corner components require their actual direct-inset base",
            ));
        }
        let result = domain(target, allowance, inset, base, adjustment, a, records, b)?;
        if adjustment != 0. {
            return Ok(result);
        }
        let delta = Quantizer::new(a)?.tick(inset)?;
        let (result, actual) = corner_components(&result, target, delta, *tip_inset_ticks, a, b)?
            .ok_or_else(|| {
                p::error(
                    "fill_corner_source",
                    "Corner components no longer match their source inset",
                )
            })?;
        if actual.as_slice() != components.as_slice() {
            return Err(p::error(
                "fill_corner_source",
                "Corner component metadata differs from actual source construction",
            ));
        }
        return Ok(result);
    }
    let (source, delta) = match rule {
        CenterRule::AllowanceInset { inset_mm } => (allowance, inset_mm + adjustment),
        CenterRule::TargetInset { inset_mm } => (target, inset_mm + adjustment),
        _ => (target, inset + adjustment),
    };
    let mut result = record(
        source.offset(-delta, p::OffsetJoin::Miter { limit: 2. }, a, b)?,
        "solid_offset_domain",
        records,
        b,
    )?;
    if let CenterRule::AllowanceBounds {
        bounds_ticks,
        radius_mm,
    } = rule
    {
        let q = Quantizer::new(a)?;
        let requested = radius_mm + adjustment;
        let mut padding = q.tick(requested)?;
        if q.mm(padding) < requested {
            padding += 1;
        }
        let [lo, hi] = *bounds_ticks;
        let (lo, hi) = (
            [lo[0] + padding, lo[1] + padding],
            [hi[0] - padding, hi[1] - padding],
        );
        if lo[0] >= hi[0] || lo[1] >= hi[1] {
            return Ok(empty(a));
        }
        reserve::<p::Ring>(1, b)?;
        reserve::<p::Point>(4, b)?;
        let mut clip = PolygonSet::from_rings(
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
        clip.boundary_error_bound_mm =
            allowance.boundary_error_bound_mm + (q.mm(padding) - requested).abs();
        result = boolean(
            &result,
            &clip,
            BooleanOp::Intersection,
            "center_actual_allowance_bounds",
            a,
            records,
            b,
        )?;
    }
    Ok(result)
}

pub(super) fn general_center(
    target: &PolygonSet,
    allowance: &PolygonSet,
    inset: f64,
    guard: f64,
    policy: &FillPolicy,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<(PolygonSet, CenterRule)> {
    let radius = policy.width_mm / 2.;
    let a = &policy.accuracy;
    let direct = domain(
        target,
        allowance,
        inset,
        &CenterRule::DirectTargetInset,
        0.,
        a,
        records,
        b,
    )?;
    if admits(&direct, allowance, radius, a, b)? {
        return Ok((direct, CenterRule::DirectTargetInset));
    }
    let (mut lo, mut hi) = ([i64::MAX; 2], [i64::MIN; 2]);
    for ring in allowance.rings() {
        for point in &ring.points {
            b.charge(0, 1)?;
            lo[0] = lo[0].min(point.x);
            lo[1] = lo[1].min(point.y);
            hi[0] = hi[0].max(point.x);
            hi[1] = hi[1].max(point.y);
        }
    }
    // Wall-backed wings may extend the allowance bbox beyond an unbacked
    // middle edge (a step between Top and Sparse). A box-only inset then leaks
    // through that middle edge and needlessly falls back to a second miter
    // amplification. Tighten only to an ACTUAL allowance edge lying on the
    // corresponding target extreme; all candidates still face exact admission.
    let (mut target_lo, mut target_hi) = ([i64::MAX; 2], [i64::MIN; 2]);
    for ring in target.rings() {
        for p in &ring.points {
            b.charge(0, 1)?;
            target_lo[0] = target_lo[0].min(p.x);
            target_lo[1] = target_lo[1].min(p.y);
            target_hi[0] = target_hi[0].max(p.x);
            target_hi[1] = target_hi[1].max(p.y);
        }
    }
    for (a, z) in edges(allowance) {
        b.charge(0, 1)?;
        for axis in 0..2 {
            let (a, z) = if axis == 0 {
                ([a.x, a.y], [z.x, z.y])
            } else {
                ([a.y, a.x], [z.y, z.x])
            };
            if a[0] == z[0] && a[1] != z[1] {
                if a[0] == target_lo[axis] {
                    lo[axis] = lo[axis].max(a[0]);
                }
                if a[0] == target_hi[axis] {
                    hi[axis] = hi[axis].min(a[0]);
                }
            }
        }
    }
    if !allowance.regions.is_empty() {
        let rule = CenterRule::AllowanceBounds {
            bounds_ticks: [lo, hi],
            radius_mm: radius,
        };
        let clipped = domain(target, allowance, inset, &rule, 0., a, records, b)?;
        if admits(&clipped, allowance, radius, a, b)? {
            return Ok((clipped, rule));
        }
    }
    let rule = CenterRule::AllowanceInset {
        inset_mm: radius + guard,
    };
    let fallback = domain(target, allowance, inset, &rule, 0., a, records, b)?;
    // Offset normalization cannot silently create an unsafe candidate either.
    if !admits(&fallback, allowance, radius, a, b)? {
        return Err(p::error(
            "fill_allowance",
            "Conservative center failed actual nominal allowance admission.",
        ));
    }
    Ok((fallback, rule))
}

/// Only the ordinary general-solid caller expands this center into a miter-2
/// ownership envelope. Connected-end reconstructs an actual-width center for
/// clipping and must retain `general_center`'s original choice byte-for-byte.
pub(super) fn general_center_for_solid(
    target: &PolygonSet,
    allowance: &PolygonSet,
    inset: f64,
    guard: f64,
    policy: &FillPolicy,
    records: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<(PolygonSet, CenterRule)> {
    let (fallback, rule) = general_center(target, allowance, inset, guard, policy, records, b)?;
    if !matches!(rule, CenterRule::AllowanceInset { .. })
        || 2. * fallback.boundary_error_bound_mm + 2. * policy.accuracy.quantum_mm
            <= policy.accuracy.max_boundary_error_mm
    {
        return Ok((fallback, rule));
    }
    // The old admitted allowance center cannot survive the mandatory second
    // miter. Try one inset of the original target, retaining exact admission
    // against the unchanged allowance and all final source quality gates.
    let target_rule = CenterRule::TargetInset {
        inset_mm: policy.width_mm / 2. + guard,
    };
    let target_center = domain(
        target, allowance, inset, &target_rule, 0., &policy.accuracy, records, b,
    )?;
    if !target_center.regions.is_empty()
        && admits(
            &target_center, allowance, policy.width_mm / 2., &policy.accuracy, b,
        )?
    {
        return Ok((target_center, target_rule));
    }
    Ok((fallback, rule))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{evidence, fill, native_foundation as f};
    #[allow(dead_code)]
    mod bridge_fixture {
        include!("../../../tests/fixtures/fslicer_bridge.rs");
    }
    fn budget() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 16 * 1024 * 1024,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1024,
        })
        .unwrap()
    }
    fn rect(x: i64, y: i64, w: i64, h: i64) -> p::Ring {
        p::Ring {
            points: vec![
                p::Point { x, y },
                p::Point { x: x + w, y },
                p::Point { x: x + w, y: y + h },
                p::Point { x, y: y + h },
            ],
        }
    }
    fn poly(rings: Vec<p::Ring>) -> PolygonSet {
        PolygonSet::from_rings(rings, &AccuracyPolicy::default(), &mut budget()).unwrap()
    }

    #[test]
    fn actual_roof_junction_backing_enables_direct_inset_corner_tips() {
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
        let policy = FillPolicy {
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
        let target = bridge_fixture::polygon([100.42, 100.42], [103., 105.58]);
        let input = LayerInput { section, walls: &walls };
        let used_overlap = (policy.wall_overlap_mm - accuracy.max_boundary_error_mm
            - policy.overlap_check_step_mm)
            .max(0.);
        let allowance = overlap_allowance(
            &target,
            input,
            used_overlap,
            &policy,
            &mut vec![],
            &mut bridge_fixture::budget(),
        )
        .unwrap();
        let guard = allowance.boundary_error_bound_mm + accuracy.quantum_mm;
        let inset = policy.width_mm / 2. + guard - used_overlap;
        let rule = CenterRule::AllowanceInset {
            inset_mm: policy.width_mm / 2. + guard,
        };
        let center = domain(
            &target,
            &allowance,
            inset,
            &rule,
            0.,
            &accuracy,
            &mut vec![],
            &mut bridge_fixture::budget(),
        )
        .unwrap();
        assert!(backed_rectangle_corners(
            &center,
            &rule,
            &target,
            input,
            inset,
            &policy,
            &mut vec![],
            &mut bridge_fixture::budget(),
        )
        .unwrap()
        .is_none());
        let unbacked_direct = domain(
            &target,
            &allowance,
            inset,
            &CenterRule::DirectTargetInset,
            0.,
            &accuracy,
            &mut vec![],
            &mut bridge_fixture::budget(),
        )
        .unwrap();
        assert!(backed_rectangle_corners(
            &unbacked_direct,
            &CenterRule::DirectTargetInset,
            &target,
            input,
            inset,
            &policy,
            &mut vec![],
            &mut bridge_fixture::budget(),
        )
        .unwrap()
        .is_none(), "the internal edge lacks wall-only backing");
        let backing = generation.junction_backing().unwrap();
        let trial_allowance = overlap_allowance_with_junctions(
            &target,
            input,
            used_overlap,
            &policy,
            Some(&backing),
            &mut vec![],
            &mut bridge_fixture::budget(),
        )
        .unwrap();
        let trial_guard = trial_allowance.boundary_error_bound_mm + accuracy.quantum_mm;
        let trial_inset = policy.width_mm / 2. + trial_guard - used_overlap;
        let (backed_center, backed_rule, backed_allowance) =
            backed_rectangle_corners_with_junctions(
                &center,
                &rule,
                &target,
                input,
                trial_inset,
                &policy,
                Some(&backing),
                &mut vec![],
                &mut bridge_fixture::budget(),
            )
            .unwrap()
            .expect("actual source junction and wall back all four roof corners");
        assert!(matches!(backed_rule, CenterRule::BackedRectangleCorners { .. }));
        assert!(admits(
            &backed_center,
            &backed_allowance,
            policy.width_mm / 2.,
            &accuracy,
            &mut bridge_fixture::budget(),
        )
        .unwrap());
        generation.source_sha256 = "stale-source".into();
        let stale = generation.junction_backing().unwrap();
        assert_eq!(
            overlap_allowance_with_junctions(
                &target,
                input,
                policy.wall_overlap_mm,
                &policy,
                Some(&stale),
                &mut vec![],
                &mut bridge_fixture::budget(),
            )
            .unwrap_err()
            .code,
            "fill_junction_backing"
        );
    }
    #[test]
    fn refinement_admission_keeps_the_per_edge_sample_guard_and_cancellation() {
        let target = poly(vec![rect(0, 0, 100_000, 100_000)]);
        let mut beyond = poly(vec![rect(-6_500, 0, 6_500, 100_000)]);
        beyond.boundary_error_bound_mm = 0.003;
        let coarse =
            walls::measure_fill_excess(&beyond, &target, 0.01, 0.003, 0.07, &mut budget())
                .unwrap();
        assert!(coarse.maximum_observed_distance_mm < 0.07);
        assert!(
            refinement_work_admitted(&beyond, &target, 0.001, coarse.cells, &mut budget())
                .unwrap()
        );
        // The mandatory per-edge sample guard is the existing checker limit,
        // checked before any enormous point loop; it is not a geometric cap
        // and it does not depend on a byte or work allowance.
        let long = poly(vec![rect(-6_500, 0, 6_500, 10_000_001)]);
        assert!(
            !refinement_work_admitted(&long, &target, target.quantum_mm, 0, &mut budget())
                .unwrap()
        );
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            refinement_work_admitted(&beyond, &target, 0.001, coarse.cells, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
    #[test]
    fn translated_span_checks_whole_capsule_holes_and_exact_tangency() {
        let a = AccuracyPolicy::default();
        let mut hole = rect(400_000, 400_000, 200_000, 200_000);
        hole.points.reverse();
        let allowed = poly(vec![rect(0, 0, 1_000_000, 1_000_000), hole]);
        let original = [
            p::Point {
                x: 100_000,
                y: 380_000,
            },
            p::Point {
                x: 350_000,
                y: 380_000,
            },
        ];
        let translated = original.map(|p| p::Point {
            x: p.x + 100_000,
            y: p.y,
        });
        assert_eq!(
            original[1].x - original[0].x,
            translated[1].x - translated[0].x
        );
        let before = serde_json::to_vec(&allowed).unwrap();
        assert!(admits_span(original, &allowed, 0.2, &a, &mut budget()).unwrap());
        // The translated end passes under the hole, with its complete disk
        // tangent to the hole edge. A one-tick upward intrusion is refused.
        assert!(admits_span(translated, &allowed, 0.2, &a, &mut budget()).unwrap());
        let raised = translated.map(|p| p::Point { x: p.x, y: p.y + 1 });
        assert!(!admits_span(raised, &allowed, 0.2, &a, &mut budget()).unwrap());
        let across = [
            p::Point {
                x: 200_000,
                y: 500_000,
            },
            p::Point {
                x: 800_000,
                y: 500_000,
            },
        ];
        assert_eq!(location(&allowed, across[0], across[0]), 1);
        assert_eq!(location(&allowed, across[1], across[1]), 1);
        assert!(!admits_span(across, &allowed, 0.2, &a, &mut budget()).unwrap());
        let in_hole = [p::Point {
            x: 450_000,
            y: 450_000,
        }; 2];
        assert!(!admits_span(in_hole, &allowed, 0.2, &a, &mut budget()).unwrap());
        let tangent = [
            p::Point {
                x: 20_000,
                y: 100_000,
            },
            p::Point {
                x: 20_000,
                y: 300_000,
            },
        ];
        assert!(admits_span(tangent, &allowed, 0.2, &a, &mut budget()).unwrap());
        // Positive radii below one grid tick still round outward; neither
        // endpoint may be exactly on an actual allowance boundary.
        let boundary = [p::Point { x: 0, y: 100_000 }, p::Point { x: 0, y: 300_000 }];
        assert!(!admits_span(boundary, &allowed, a.quantum_mm / 4., &a, &mut budget()).unwrap());
        assert_eq!(serde_json::to_vec(&allowed).unwrap(), before);
        let center = poly(vec![rect(20_000, 20_000, 200_000, 200_000)]);
        for (u, v) in edges(&center) {
            assert!(admits_span([u, v], &allowed, 0.2, &a, &mut budget()).unwrap());
        }
        assert!(admits(&center, &allowed, 0.2, &a, &mut budget()).unwrap());
    }

    #[test]
    fn span_refuses_vertex_exit_thin_hole_disconnected_gap_and_unknown_inputs() {
        let a = AccuracyPolicy::default();
        let notched = poly(vec![p::Ring {
            points: vec![
                p::Point { x: 0, y: 0 },
                p::Point { x: 1_000_000, y: 0 },
                p::Point {
                    x: 1_000_000,
                    y: 1_000_000,
                },
                p::Point {
                    x: 600_000,
                    y: 1_000_000,
                },
                p::Point {
                    x: 500_000,
                    y: 500_000,
                },
                p::Point {
                    x: 400_000,
                    y: 1_000_000,
                },
                p::Point { x: 0, y: 1_000_000 },
            ],
        }]);
        let span = [
            p::Point {
                x: 200_000,
                y: 500_000,
            },
            p::Point {
                x: 800_000,
                y: 500_000,
            },
        ];
        // Endpoints inside; every boundary crossing is at the exact notch
        // vertex, which proper_cross alone intentionally excludes.
        assert!(edges(&notched).all(|(u, v)| !proper_cross(span[0], span[1], u, v)));
        assert!(!admits_span(span, &notched, 0.1, &a, &mut budget()).unwrap());
        let mut slit = rect(499_999, 400_000, 2, 200_000);
        slit.points.reverse();
        let thin = poly(vec![rect(0, 0, 1_000_000, 1_000_000), slit]);
        assert!(!admits_span(span, &thin, 0.1, &a, &mut budget()).unwrap());
        let islands = poly(vec![
            rect(0, 0, 400_000, 1_000_000),
            rect(600_000, 0, 400_000, 1_000_000),
        ]);
        assert!(!admits_span(span, &islands, 0.1, &a, &mut budget()).unwrap());
        let allowed = poly(vec![rect(0, 0, 1_000_000, 1_000_000)]);
        for radius in [f64::NAN, f64::INFINITY, 0., -0.1] {
            assert_eq!(
                admits_span(span, &allowed, radius, &a, &mut budget())
                    .unwrap_err()
                    .code,
                "fill_allowance"
            );
        }
        let mut unknown = allowed.clone();
        unknown.boundary_error_bound_mm = f64::NAN;
        assert_eq!(
            admits_span(span, &unknown, 0.1, &a, &mut budget())
                .unwrap_err()
                .code,
            "numeric_uncertainty"
        );
        unknown = allowed.clone();
        unknown.quantum_mm *= 2.;
        assert_eq!(
            admits_span(span, &unknown, 0.1, &a, &mut budget())
                .unwrap_err()
                .code,
            "numeric_uncertainty"
        );
        unknown = allowed.clone();
        unknown.regions[0].outer.points.clear();
        assert_eq!(
            admits_span(span, &unknown, 0.1, &a, &mut budget())
                .unwrap_err()
                .code,
            "collapsed_contour"
        );
        let outside_range = [
            p::Point {
                x: a.max_coordinate_ticks + 1,
                y: 0,
            },
            span[1],
        ];
        assert_eq!(
            admits_span(outside_range, &allowed, 0.1, &a, &mut budget())
                .unwrap_err()
                .code,
            "coordinate_range"
        );
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            admits_span(span, &allowed, 0.1, &a, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }

    #[test]
    fn overlap_refinement_certifies_actual_headroom_and_keeps_real_violations() {
        let a = AccuracyPolicy::default();
        let policy = FillPolicy {
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.07,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: a,
        };
        let target = poly(vec![rect(0, 0, 100_000, 100_000)]);
        let mut beyond = poly(vec![rect(-6_500, 0, 6_500, 100_000)]);
        beyond.boundary_error_bound_mm = 0.003;
        let before = serde_json::to_vec(&(&target, &beyond, &policy)).unwrap();
        let coarse =
            walls::measure_fill_excess(&beyond, &target, 0.01, 0.003, 0.07, &mut budget()).unwrap();
        assert!(coarse.maximum_observed_distance_mm < 0.07);
        assert!(coarse.maximum_distance_upper_bound_mm > 0.07);
        let measured = measure_overlap(&beyond, &target, &policy, &mut budget()).unwrap();
        assert!(measured.maximum_distance_upper_bound_mm <= 0.07);
        assert!(measured.maximum_distance_upper_bound_mm >= 0.065 + 0.003);
        assert_eq!(
            serde_json::to_vec(&(&target, &beyond, &policy)).unwrap(),
            before
        );
        let mut violation = poly(vec![rect(-7_500, 0, 7_500, 100_000)]);
        violation.boundary_error_bound_mm = 0.003;
        let coarse =
            walls::measure_fill_excess(&violation, &target, 0.01, 0.003, 0.07, &mut budget())
                .unwrap();
        let refused = measure_overlap(&violation, &target, &policy, &mut budget()).unwrap();
        assert!(refused.maximum_observed_distance_mm > 0.07);
        assert_eq!(
            serde_json::to_vec(&refused).unwrap(),
            serde_json::to_vec(&coarse).unwrap()
        );
        // No positive headroom after the ACTUAL uncertainty: finer samples
        // cannot prove this case, so preserve the original failed bound.
        beyond.boundary_error_bound_mm = 0.005;
        let coarse =
            walls::measure_fill_excess(&beyond, &target, 0.01, 0.005, 0.07, &mut budget()).unwrap();
        let refused = measure_overlap(&beyond, &target, &policy, &mut budget()).unwrap();
        assert_eq!(
            serde_json::to_vec(&refused).unwrap(),
            serde_json::to_vec(&coarse).unwrap()
        );
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            measure_overlap(&beyond, &target, &policy, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
    #[test]
    fn backed_corner_replay_keeps_actual_center_base_core_and_every_tip() {
        let a = AccuracyPolicy::default();
        let target = poly(vec![rect(0, 0, 116_000, 316_000)]);
        let allowance = poly(vec![rect(-7_000, -7_000, 130_000, 330_000)]);
        let inset = 0.15731;
        let base = domain(
            &target,
            &allowance,
            inset,
            &CenterRule::DirectTargetInset,
            0.,
            &a,
            &mut vec![],
            &mut budget(),
        )
        .unwrap();
        let (candidate, corners) = corner_contour(
            &base,
            [[0, 0], [116_000, 316_000]],
            14_494,
            &a,
            &mut budget(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(candidate.regions.len(), 1);
        assert_eq!(candidate.regions[0].outer.points.len(), 12);
        assert!(subset(&base, &candidate, &mut budget()).unwrap());
        assert_eq!(
            candidate.boundary_error_bound_mm,
            base.boundary_error_bound_mm
        );
        let spacing = 0.42 - 0.16 * (1. - std::f64::consts::PI / 4.);
        assert!(admits(&candidate, &allowance, 0.21, &a, &mut budget()).unwrap());
        assert!(
            corner_envelope_admitted(&candidate, &allowance, spacing, &a, &mut budget()).unwrap()
        );
        for tip in &corners {
            let [tx, ty] = tip.target_corner_ticks;
            let [cx, cy] = tip.tip_ticks;
            let dx = (cx - tx) as i128;
            let dy = (cy - ty) as i128;
            assert!(dx * dx + dy * dy <= 20_499_i128.pow(2));
            assert!(
                candidate.regions[0]
                    .outer
                    .points
                    .contains(&p::Point { x: cx, y: cy })
            );
        }
        let rule = CenterRule::BackedRectangleCorners {
            base: Box::new(CenterRule::DirectTargetInset),
            target_bounds_ticks: [[0, 0], [116_000, 316_000]],
            tip_inset_ticks: 14_494,
            corners,
        };
        assert_eq!(
            rule.retained_bytes().unwrap(),
            std::mem::size_of::<CenterRule>() as u64
        );
        assert!(matches!(
            rule.base_for_corner_accounting(),
            Some(CenterRule::DirectTargetInset)
        ));
        assert_eq!(
            domain(
                &target,
                &allowance,
                inset,
                &rule,
                0.,
                &a,
                &mut vec![],
                &mut budget()
            )
            .unwrap(),
            candidate
        );
        let core = domain(
            &target,
            &allowance,
            inset,
            &rule,
            spacing / 2.,
            &a,
            &mut vec![],
            &mut budget(),
        )
        .unwrap();
        let base_core = domain(
            &target,
            &allowance,
            inset,
            &CenterRule::DirectTargetInset,
            spacing / 2.,
            &a,
            &mut vec![],
            &mut budget(),
        )
        .unwrap();
        assert_eq!(core, base_core);
        assert!(subset(&core, &candidate, &mut budget()).unwrap());
        let mut stale = rule.clone();
        if let CenterRule::BackedRectangleCorners { corners, .. } = &mut stale {
            corners[0].tip_ticks[0] += 1;
        }
        assert_eq!(
            domain(
                &target,
                &allowance,
                inset,
                &stale,
                0.,
                &a,
                &mut vec![],
                &mut budget()
            )
            .unwrap_err()
            .code,
            "fill_corner_source"
        );
        let mut wrong_base = rule;
        if let CenterRule::BackedRectangleCorners { base, .. } = &mut wrong_base {
            *base = Box::new(CenterRule::AllowanceInset { inset_mm: inset });
        }
        assert_eq!(
            domain(
                &target,
                &allowance,
                inset,
                &wrong_base,
                spacing / 2.,
                &a,
                &mut vec![],
                &mut budget()
            )
            .unwrap_err()
            .code,
            "fill_corner_source"
        );
    }
    #[test]
    fn two_source_sized_rectangles_keep_both_backed_corners_and_exact_replay() {
        let a = AccuracyPolicy::default();
        let left = rect(10_042_000, 10_042_000, 316_000, 516_000);
        let right = rect(11_242_000, 10_042_000, 316_000, 516_000);
        let target = poly(vec![left, right]);
        let allowance = poly(vec![
            rect(10_035_000, 10_035_000, 330_000, 530_000),
            rect(11_235_000, 10_035_000, 330_000, 530_000),
        ]);
        let inset = 0.15731;
        let base = domain(
            &target,
            &allowance,
            inset,
            &CenterRule::DirectTargetInset,
            0.,
            &a,
            &mut vec![],
            &mut budget(),
        )
        .unwrap();
        assert_eq!(base.regions.len(), 2);
        let (candidate, components) =
            corner_components(&base, &target, 15_731, 14_494, &a, &mut budget())
                .unwrap()
                .expect("both source rectangles admit the same bounded construction");
        assert_eq!(candidate.regions.len(), 2);
        assert_eq!(components.len(), 2);
        assert!(components.iter().all(|c| c.corners.len() == 4));
        assert!(subset(&base, &candidate, &mut budget()).unwrap());
        assert!(admits(&candidate, &allowance, 0.21, &a, &mut budget()).unwrap());
        let spacing = 0.42 - 0.16 * (1. - std::f64::consts::PI / 4.);
        assert!(
            corner_envelope_admitted(&candidate, &allowance, spacing, &a, &mut budget()).unwrap()
        );
        let rule = CenterRule::BackedRectangleComponents {
            base: Box::new(CenterRule::DirectTargetInset),
            tip_inset_ticks: 14_494,
            components,
        };
        assert!(matches!(
            rule.base_for_corner_accounting(),
            Some(CenterRule::DirectTargetInset)
        ));
        assert_eq!(
            domain(&target, &allowance, inset, &rule, 0., &a, &mut vec![], &mut budget())
                .unwrap(),
            candidate
        );
        let core = domain(
            &target,
            &allowance,
            inset,
            &rule,
            spacing / 2.,
            &a,
            &mut vec![],
            &mut budget(),
        )
        .unwrap();
        let base_core = domain(
            &target,
            &allowance,
            inset,
            &CenterRule::DirectTargetInset,
            spacing / 2.,
            &a,
            &mut vec![],
            &mut budget(),
        )
        .unwrap();
        assert_eq!(core, base_core, "extra corners cannot expand the funded row core");
        let mut forged = rule.clone();
        if let CenterRule::BackedRectangleComponents { components, .. } = &mut forged {
            components[1].corners[0].tip_ticks[0] += 1;
        }
        assert_eq!(
            domain(&target, &allowance, inset, &forged, 0., &a, &mut vec![], &mut budget())
                .unwrap_err()
                .code,
            "fill_corner_source"
        );
    }
    #[test]
    fn two_rectangle_corners_refuse_missing_backing_and_a_real_overlap_slit() {
        let a = AccuracyPolicy::default();
        let target = poly(vec![
            rect(10_042_000, 10_042_000, 316_000, 516_000),
            rect(11_242_000, 10_042_000, 316_000, 516_000),
        ]);
        let allowance = poly(vec![
            rect(10_035_000, 10_035_000, 330_000, 530_000),
            rect(11_235_000, 10_035_000, 330_000, 530_000),
        ]);
        let base = domain(
            &target,
            &allowance,
            0.15731,
            &CenterRule::DirectTargetInset,
            0.,
            &a,
            &mut vec![],
            &mut budget(),
        )
        .unwrap();
        let (candidate, _) =
            corner_components(&base, &target, 15_731, 14_494, &a, &mut budget())
                .unwrap()
                .unwrap();
        let missing_right_backing = poly(vec![
            rect(10_035_000, 10_035_000, 330_000, 530_000),
            rect(11_242_000, 10_042_000, 316_000, 516_000),
        ]);
        assert!(!admits(&candidate, &missing_right_backing, 0.21, &a, &mut budget()).unwrap());
        let mut slit = rect(10_035_500, 10_056_000, 100, 1_000);
        slit.points.reverse();
        let with_slit = poly(vec![
            rect(10_035_000, 10_035_000, 330_000, 530_000),
            rect(11_235_000, 10_035_000, 330_000, 530_000),
            slit,
        ]);
        assert!(subset(&target, &with_slit, &mut budget()).unwrap());
        assert!(!admits(&candidate, &with_slit, 0.21, &a, &mut budget()).unwrap());
        let missing_component = poly(vec![rect(10_042_000, 10_042_000, 316_000, 516_000)]);
        assert!(
            corner_components(&base, &missing_component, 15_731, 14_494, &a, &mut budget())
                .unwrap()
                .is_none()
        );
        // Zero-tip construction must decline before two source corners can
        // contact at a vertex and make from_rings report a construction error.
        let mut corner_touching = target.clone();
        for point in &mut corner_touching.regions[1].outer.points {
            point.x -= 884_000;
            point.y += 516_000;
        }
        assert!(corner_components(&base, &corner_touching, 15_731, 0, &a, &mut budget())
            .unwrap()
            .is_none());

        // Use the actual producer entry with a complete two-rectangle source.
        // Remove only the right generated wall coverage to model the absent
        // backing; the candidate must fall back to the original base.
        let section = p::LayerSection {
            implementation: p::implementation_identity(),
            object: m::ManufacturingObject {
                id: "two-backed-rectangles".into(),
                instance_id: "two-backed-rectangles-instance".into(),
                role: m::ObjectRole::FinishedModel,
                geometry: m::Geometry {
                    artifact: crate::evidence::Artifact {
                        path: "analytic-two-backed-rectangles".into(),
                        sha256: crate::evidence::digest_bytes(b"analytic-two-backed-rectangles"),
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
                section: 8_000,
                top: 16_000,
                requested_bottom_mm: 0.,
                requested_top_mm: 0.16,
                final_sliver: false,
                source_top_mm: None,
                top_quantization_delta_mm: 0.,
            },
            // The real generated 0.42 mm wall band occupies the 0.30 mm
            // inset around both target rectangles; its corner discs cover
            // the candidate's small outward tip reach.
            polygons: poly(vec![
                rect(10_012_000, 10_012_000, 376_000, 576_000),
                rect(11_212_000, 10_012_000, 376_000, 576_000),
            ]),
            segments: vec![],
            inherited_features: vec![],
            numerical_error_bound_mm: Quantizer::new(&a).unwrap().rounding_bound_mm(),
            source_tessellation_error_mm: Some(0.),
            half_open_rule: "analytic missing-backing adverse",
        };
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
            accuracy: a.clone(),
        };
        let mut walls = walls::generate_layer_walls(
            &section,
            &d::FeatureSet::default(),
            &wall_policy,
            &mut budget(),
        )
        .unwrap();
        let policy = FillPolicy {
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.07,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: a.clone(),
        };
        let complete = backed_rectangle_corners(
            &base,
            &CenterRule::DirectTargetInset,
            &target,
            LayerInput {
                section: &section,
                walls: &walls,
            },
            0.15731,
            &policy,
            &mut vec![],
            &mut budget(),
        )
        .unwrap()
        .expect("complete generated wall backing admits both source corners");
        assert_eq!(complete.0.regions.len(), 2);
        assert!(matches!(
            complete.1,
            CenterRule::BackedRectangleComponents { .. }
        ));
        walls.coverage = walls
            .coverage
            .boolean(
                &poly(vec![rect(10_012_000, 10_012_000, 376_000, 576_000)]),
                BooleanOp::Intersection,
                &a,
                &mut budget(),
            )
            .unwrap()
            .polygons;
        assert!(backed_rectangle_corners(
            &base,
            &CenterRule::DirectTargetInset,
            &target,
            LayerInput {
                section: &section,
                walls: &walls,
            },
            0.15731,
            &policy,
            &mut vec![],
            &mut budget(),
        )
        .unwrap()
        .is_none());
    }
    #[test]
    fn corner_tips_refuse_unbacked_or_insufficient_allowance_acute_miters_and_topology_changes() {
        let a = AccuracyPolicy::default();
        let base = poly(vec![rect(15_731, 15_731, 84_538, 284_538)]);
        let (candidate, _) = corner_contour(
            &base,
            [[0, 0], [116_000, 316_000]],
            14_494,
            &a,
            &mut budget(),
        )
        .unwrap()
        .unwrap();
        let unbacked = poly(vec![rect(0, 0, 116_000, 316_000)]);
        let narrow = poly(vec![rect(-6_000, -6_000, 128_000, 328_000)]);
        assert!(!admits(&candidate, &unbacked, 0.21, &a, &mut budget()).unwrap());
        assert!(!admits(&candidate, &narrow, 0.21, &a, &mut budget()).unwrap());
        // Quarter-edge shoulders on this small rectangle cannot satisfy the
        // exact >=60 degree condition. Do not let the offset bevel it silently.
        let small = poly(vec![rect(15_731, 15_731, 8_000, 8_000)]);
        assert!(
            corner_contour(
                &small,
                [[0, 0], [39_462, 39_462]],
                14_494,
                &a,
                &mut budget()
            )
            .unwrap()
            .is_none()
        );
        // Capsule admission alone does not permit a miter envelope beyond
        // the same allowance: increase only the diagnostic ownership spacing.
        let allowed = poly(vec![rect(-7_000, -7_000, 130_000, 330_000)]);
        assert!(admits(&candidate, &allowed, 0.21, &a, &mut budget()).unwrap());
        assert!(!corner_envelope_admitted(&candidate, &allowed, 0.5, &a, &mut budget()).unwrap());
        let roomy = poly(vec![rect(-100_000, -100_000, 500_000, 500_000)]);
        let pair = poly(vec![
            rect(0, 0, 50_000, 50_000),
            rect(60_000, 0, 50_000, 50_000),
        ]);
        assert!(
            corner_contour(&pair, [[0, 0], [110_000, 50_000]], 100, &a, &mut budget())
                .unwrap()
                .is_none()
        );
        let merged = pair
            .offset(0.2, p::OffsetJoin::Miter { limit: 2. }, &a, &mut budget())
            .unwrap();
        assert_eq!(merged.output_components, 1);
        assert!(!corner_envelope_admitted(&pair, &roomy, 0.4, &a, &mut budget()).unwrap());
        let mut hole = rect(40_000, 40_000, 20_000, 20_000);
        hole.points.reverse();
        let holed = poly(vec![rect(0, 0, 100_000, 100_000), hole]);
        assert!(
            corner_contour(&holed, [[0, 0], [100_000, 100_000]], 100, &a, &mut budget())
                .unwrap()
                .is_none()
        );
        let filled = holed
            .offset(0.2, p::OffsetJoin::Miter { limit: 2. }, &a, &mut budget())
            .unwrap();
        assert_eq!(filled.output_holes, 0);
        assert!(!corner_envelope_admitted(&holed, &roomy, 0.4, &a, &mut budget()).unwrap());
    }
    #[test]
    fn exact_admission_checks_entire_edges_and_holes_not_only_bounds_or_vertices() {
        let a = AccuracyPolicy::default();
        let mut hole = rect(400_000, 400_000, 200_000, 200_000);
        hole.points.reverse();
        let allowed = poly(vec![rect(0, 0, 1_000_000, 1_000_000), hole]);
        let enclosing = poly(vec![rect(100_000, 100_000, 800_000, 800_000)]);
        assert!(!subset(&enclosing, &allowed, &mut budget()).unwrap());
        let crossing = poly(vec![rect(100_000, 480_000, 800_000, 40_000)]);
        assert!(!admits(&crossing, &allowed, 0.2, &a, &mut budget()).unwrap());
        let clear = poly(vec![rect(20_000, 20_000, 200_000, 200_000)]);
        assert!(admits(&clear, &allowed, 0.2, &a, &mut budget()).unwrap());
        let too_close = poly(vec![rect(19_999, 20_000, 200_000, 200_000)]);
        assert!(!admits(&too_close, &allowed, 0.2, &a, &mut budget()).unwrap());
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            admits(&clear, &allowed, 0.2, &a, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
    #[test]
    fn exact_subset_rejects_void_enclosed_by_point_touching_outer_regions() {
        // Two closed L-shaped solids enclose the square (2,6) x (2,6).
        // Their union has no hole ring: only the two shared corner vertices.
        // The inner polygon surrounds (4,4), although each of its edges lies
        // inside an L shape or meets their common vertex without crossing.
        let ring = |points: &[(i64, i64)]| p::Ring {
            points: points
                .iter()
                .map(|&(x, y)| p::Point {
                    x: x * 100_000,
                    y: y * 100_000,
                })
                .collect(),
        };
        let a = ring(&[(0, 0), (6, 0), (6, 2), (2, 2), (2, 6), (0, 6)]);
        let z = ring(&[(6, 2), (8, 2), (8, 8), (2, 8), (2, 6), (6, 6)]);
        let outer = poly(vec![a.clone(), z]);
        assert_eq!(outer.regions.len(), 2);
        assert!(outer.regions.iter().all(|r| r.holes.is_empty()));
        let inner = poly(vec![ring(&[
            (2, 6),
            (1, 5),
            (1, 1),
            (5, 1),
            (6, 2),
            (7, 3),
            (7, 7),
            (3, 7),
        ])]);
        assert!(!subset(&inner, &outer, &mut budget()).unwrap());
        assert!(subset(&outer, &outer, &mut budget()).unwrap());
        assert!(subset(&poly(vec![a]), &outer, &mut budget()).unwrap());
        assert!(
            subset(
                &poly(vec![rect(0, 0, 600_000, 100_000)]),
                &outer,
                &mut budget(),
            )
            .unwrap()
        );
        // The void itself cannot gain material through its four tangent corners.
        assert!(
            !subset(
                &poly(vec![rect(200_000, 200_000, 400_000, 400_000)]),
                &outer,
                &mut budget(),
            )
            .unwrap()
        );
    }
    #[test]
    fn exact_subset_boundary_scan_keeps_work_debit_and_retires_each_edge() {
        let outer = poly(vec![rect(0, 0, 1_000_000, 1_000_000)]);
        let inner = poly(vec![rect(300_000, 300_000, 400_000, 400_000)]);
        let octagon = poly(vec![p::Ring {
            points: [
                (0, 2),
                (2, 0),
                (8, 0),
                (10, 2),
                (10, 8),
                (8, 10),
                (2, 10),
                (0, 8),
            ]
            .into_iter()
            .map(|(x, y)| p::Point {
                x: x * 100_000,
                y: y * 100_000,
            })
            .collect(),
        }]);
        assert_eq!(octagon.rings().map(|r| r.points.len()).sum::<usize>(), 8);
        let resources = m::ResourceBudget {
            memory_bytes: 16 * 1024 * 1024,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1024,
        };
        let mut square_budget = WorkBudget::with_work_limit(&resources, 100_000).unwrap();
        assert!(subset(&inner, &outer, &mut square_budget).unwrap());
        let mut octagon_budget = WorkBudget::with_work_limit(&resources, 100_000).unwrap();
        assert!(subset(&inner, &octagon, &mut octagon_budget).unwrap());
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            subset(&inner, &outer, &mut cancelled).unwrap_err().code,
            "cancelled"
        );
    }
    #[test]
    fn exact_subset_keeps_tangent_island_and_rejects_filled_hole_and_reverse_shared_edge() {
        let mut hole = rect(200_000, 200_000, 600_000, 600_000);
        hole.points.reverse();
        let allowed = poly(vec![rect(0, 0, 1_000_000, 1_000_000), hole]);
        assert!(subset(&allowed, &allowed, &mut budget()).unwrap());
        assert!(
            !subset(
                &poly(vec![rect(200_000, 200_000, 600_000, 600_000)]),
                &allowed,
                &mut budget()
            )
            .unwrap()
        );
        assert!(
            subset(
                &poly(vec![rect(0, 0, 200_000, 200_000)]),
                &allowed,
                &mut budget()
            )
            .unwrap()
        );
        let crossing = poly(vec![rect(100_000, 100_000, 200_000, 200_000)]);
        assert!(!subset(&crossing, &allowed, &mut budget()).unwrap());
    }
    #[test]
    fn constrained_general_center_keeps_wall_reach_only_on_allowed_sides() {
        let a = AccuracyPolicy::default();
        let target = poly(vec![rect(0, 0, 1_000_000, 800_000)]);
        let allowed = poly(vec![rect(-7_000, -7_000, 1_007_000, 814_000)]);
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
        let (center, rule) = general_center(
            &target,
            &allowed,
            0.13,
            0.,
            &policy,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        assert!(matches!(rule, CenterRule::AllowanceBounds { .. }));
        assert_eq!(
            center.rings().flat_map(|r| &r.points).map(|p| p.x).max(),
            Some(980_000)
        );
        assert_eq!(
            center.rings().flat_map(|r| &r.points).map(|p| p.x).min(),
            Some(13_000)
        );
        assert!(admits(&center, &allowed, 0.2, &a, &mut budget()).unwrap());
        let loss = 0.2 * (1. - std::f64::consts::PI / 4.);
        let spacing = 0.4 - loss;
        let core = domain(
            &target,
            &allowed,
            0.13,
            &rule,
            spacing / 2.,
            &a,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        let envelope = domain(
            &target,
            &allowed,
            0.13,
            &rule,
            -spacing / 2.,
            &a,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        assert!(subset(&core, &center, &mut budget()).unwrap());
        assert!(subset(&envelope, &allowed, &mut budget()).unwrap());
    }
    #[test]
    fn target_inset_only_replaces_a_fallback_with_no_numeric_headroom() {
        let a = AccuracyPolicy::default();
        let mut hole = rect(400_000, 300_000, 200_000, 200_000);
        hole.points.reverse();
        // The narrow disconnected source island is never silently deleted:
        // this candidate can erase its centre, while the caller's complete
        // target and final unfilled/quality checks remain authoritative.
        let mut target = poly(vec![
            rect(0, 0, 1_000_000, 800_000),
            hole,
            rect(1_200_000, 0, 30_000, 30_000),
        ]);
        // These are measured-scale inherited bounds from separate source and
        // overlap constructions. The same exact rings isolate the error
        // propagation from geometric admission; the caller's original target
        // still retains its narrow island and hole.
        let low_bound_target = target.clone();
        let low_bound_allowance = target.clone();
        target.boundary_error_bound_mm = 0.0011512122201268793;
        let mut allowance = target.clone();
        allowance.boundary_error_bound_mm = 0.0023048488802537586;
        let policy = FillPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.07,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: a.clone(),
        };
        let ordinary = domain(
            &target,
            &allowance,
            0.13,
            &CenterRule::DirectTargetInset,
            0.,
            &a,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        assert!(!admits(&ordinary, &allowance, 0.2, &a, &mut budget()).unwrap());
        let (original_center, original_rule) = general_center_for_solid(
            &low_bound_target,
            &low_bound_allowance,
            0.13,
            0.,
            &policy,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        assert!(matches!(original_rule, CenterRule::AllowanceInset { .. }));
        // The connected-end caller retains the old high-bound fallback: it
        // never expands this narrow centre into an ownership envelope.
        let (narrow_center, narrow_rule) = general_center(
            &target,
            &allowance,
            0.13,
            0.,
            &policy,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        assert!(matches!(narrow_rule, CenterRule::AllowanceInset { .. }));
        let (center, rule) = general_center_for_solid(
            &target,
            &allowance,
            0.13,
            0.,
            &policy,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        assert!(matches!(rule, CenterRule::TargetInset { inset_mm } if inset_mm == 0.2));
        assert!(admits(&center, &allowance, 0.2, &a, &mut budget()).unwrap());
        assert_eq!(target.regions.len(), 2);
        assert_eq!(center.regions.len(), 1);
        let legacy = domain(
            &target,
            &allowance,
            0.13,
            &CenterRule::AllowanceInset { inset_mm: 0.2 },
            0.,
            &a,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        assert_eq!(narrow_center, legacy);
        assert!(admits(&legacy, &allowance, 0.2, &a, &mut budget()).unwrap());
        assert!(2. * legacy.boundary_error_bound_mm + 2. * a.quantum_mm > a.max_boundary_error_mm);
        let loss = 0.2 * (1. - std::f64::consts::PI / 4.);
        let envelope_radius = (0.4 - loss) / 2.;
        original_center
            .offset(
                envelope_radius,
                p::OffsetJoin::Miter { limit: 2. },
                &a,
                &mut budget(),
            )
            .unwrap();
        let error = legacy
            .offset(
                envelope_radius,
                p::OffsetJoin::Miter { limit: 2. },
                &a,
                &mut budget(),
            )
            .unwrap_err();
        assert_eq!(error.code, "numeric_uncertainty");
        center
            .offset(
                envelope_radius,
                p::OffsetJoin::Miter { limit: 2. },
                &a,
                &mut budget(),
            )
            .unwrap();
        let replay = domain(
            &target,
            &allowance,
            0.13,
            &rule,
            0.,
            &a,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        assert_eq!(center, replay);
        let core = domain(
            &target,
            &allowance,
            0.13,
            &rule,
            (0.4 - loss) / 2.,
            &a,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        assert!(subset(&core, &center, &mut budget()).unwrap());
    }

    #[test]
    fn backed_wings_do_not_hide_an_exposed_middle_role_edge() {
        let a = AccuracyPolicy::default();
        let target = poly(vec![rect(0, 0, 1_000_000, 800_000)]);
        // Actual allowed edge is x=10 in the middle. Only the top/bottom wall
        // wings reach x=10.07; a bbox-only limit would leak through the middle.
        let allowed = poly(vec![p::Ring {
            points: vec![
                p::Point {
                    x: -7_000,
                    y: -7_000,
                },
                p::Point {
                    x: 1_007_000,
                    y: -7_000,
                },
                p::Point {
                    x: 1_007_000,
                    y: 10_000,
                },
                p::Point {
                    x: 1_000_000,
                    y: 10_000,
                },
                p::Point {
                    x: 1_000_000,
                    y: 790_000,
                },
                p::Point {
                    x: 1_007_000,
                    y: 790_000,
                },
                p::Point {
                    x: 1_007_000,
                    y: 807_000,
                },
                p::Point {
                    x: -7_000,
                    y: 807_000,
                },
            ],
        }]);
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
        let (center, rule) = general_center(
            &target,
            &allowed,
            0.13,
            0.,
            &policy,
            &mut Vec::new(),
            &mut budget(),
        )
        .unwrap();
        let CenterRule::AllowanceBounds { bounds_ticks, .. } = rule else {
            panic!("single-offset candidate should retain numerical headroom")
        };
        assert_eq!(bounds_ticks[1][0], 1_000_000);
        assert_eq!(
            center.rings().flat_map(|r| &r.points).map(|p| p.x).max(),
            Some(980_000)
        );
        assert!(admits(&center, &allowed, 0.2, &a, &mut budget()).unwrap());
        let bad = poly(vec![rect(13_000, 13_000, 974_000, 774_000)]);
        assert!(!admits(&bad, &allowed, 0.2, &a, &mut budget()).unwrap());
    }
}
