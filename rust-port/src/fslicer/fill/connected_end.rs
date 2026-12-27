//! Source-derived connector construction. A plan has no authority until the
//! complete ordered paths and their original source are swept and audited.
use super::*;

// One-run diagnostic only. It changes no candidate or admission decision.
fn trace(stage: &str, pocket: usize, value: f64) {
    if std::env::var_os("FSLICER_CONNECTED_END_TRACE").is_some() {
        eprintln!("connected_end stage={stage} pocket={pocket} value={value:.9}");
    }
}

#[derive(Clone)]
pub(in crate::fslicer::fill) struct Connector {
    pub span: [p::Point; 2],
    pub width_mm: f64,
    pub funded_area_mm2: f64,
    pub core_region_index: usize,
    pub outside_core: bool,
    pub pocket_index: usize,
}

#[derive(Clone)]
pub(in crate::fslicer::fill) struct Donor {
    pub path_index: usize,
    pub original_cell_sha256: String,
    pub original_area_mm2: f64,
    pub transferred_area_mm2: f64,
    pub replacement_width_mm: f64,
}

#[derive(Clone)]
pub(in crate::fslicer::fill) struct Plan {
    pub connectors: Vec<Connector>,
    pub donors: Vec<Donor>,
    pub original_path_count: usize,
    pub original_target_sha256: String,
    pub original_coverage_sha256: String,
    pub original_allowance_sha256: String,
    pub original_arc_tolerance_mm: f64,
}

fn capsule_flow(width_mm: f64, height_mm: f64) -> f64 {
    width_mm - height_mm * (1. - std::f64::consts::PI / 4.)
}

fn path_length(path: &d::NativePath) -> f64 {
    path.points
        .windows(2)
        .map(|pair| (pair[1].0[0] - pair[0].0[0]).hypot(pair[1].0[1] - pair[0].0[1]))
        .sum()
}

fn bounds(pocket: &PolygonSet, b: &mut WorkBudget) -> p::Result<[[i64; 2]; 2]> {
    let mut lo = [i64::MAX; 2];
    let mut hi = [i64::MIN; 2];
    for ring in pocket.rings() {
        for point in &ring.points {
            b.charge(0, 1)?;
            lo[0] = lo[0].min(point.x);
            lo[1] = lo[1].min(point.y);
            hi[0] = hi[0].max(point.x);
            hi[1] = hi[1].max(point.y);
        }
    }
    Ok([lo, hi])
}

fn distance_to_edge_mm(point: p::Point, a: p::Point, z: p::Point, q: &Quantizer) -> f64 {
    vertex_distance(point_mm(point, q), point_mm(a, q), point_mm(z, q))
}

/// Candidate selection only: the nominal bead radius is an inexpensive way to
/// skip shallow boundary scallops. It never certifies a missing-domain gate.
fn has_deep_vertex(
    pocket: &PolygonSet,
    source: &PolygonSet,
    nominal_radius_mm: f64,
    q: &Quantizer,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    for ring in pocket.rings() {
        for &point in &ring.points {
            let mut nearest = f64::INFINITY;
            for ring in source.rings() {
                for (&a, &z) in ring
                    .points
                    .iter()
                    .zip(ring.points.iter().cycle().skip(1))
                {
                    b.charge(0, 1)?;
                    nearest = nearest.min(distance_to_edge_mm(point, a, z, q));
                }
            }
            if nearest > nominal_radius_mm {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn row_endpoint(path: &d::NativePath, end: usize, q: &Quantizer) -> p::Result<p::Point> {
    q.point([path.points[end].0[0], path.points[end].0[1]])
}

fn opposite_end(
    a: p::Point,
    z: p::Point,
    pocket_box: [[i64; 2]; 2],
    axis: Axis,
    radius_ticks: i64,
) -> bool {
    let (u, v) = if axis == Axis::X { (0, 1) } else { (1, 0) };
    let aa = [a.x, a.y];
    let zz = [z.x, z.y];
    let near = |p: [i64; 2]| {
        p[u] >= pocket_box[0][u].saturating_sub(radius_ticks.saturating_mul(8))
            && p[u] <= pocket_box[1][u].saturating_add(radius_ticks.saturating_mul(8))
            && p[v] >= pocket_box[0][v].saturating_sub(radius_ticks.saturating_mul(2))
            && p[v] <= pocket_box[1][v].saturating_add(radius_ticks.saturating_mul(2))
    };
    near(aa) && near(zz)
}

fn candidate(
    pocket: &PolygonSet,
    carrier: [p::Point; 2],
    width_mm: f64,
    height_mm: f64,
    center: &PolygonSet,
    allowance: &PolygonSet,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<Option<([p::Point; 2], f64)>> {
    let Some((span, area)) =
        minimum_covering_subspan(pocket, carrier, width_mm, height_mm, policy, b)?
    else {
        trace("candidate_no_covering_subspan", usize::MAX, width_mm);
        return Ok(None);
    };
    if !endpoints_in_open_center(span, center, b)? {
        trace("candidate_outside_center", usize::MAX, width_mm);
        return Ok(None);
    }
    if !domain::admits_span(span, allowance, width_mm / 2., &policy.accuracy, b)? {
        trace("candidate_outside_allowance", usize::MAX, width_mm);
        return Ok(None);
    }
    Ok(Some((span, area)))
}

fn better_candidate(
    current: &mut Option<([p::Point; 2], f64)>,
    proposed: Option<([p::Point; 2], f64)>,
) {
    if let Some(value) = proposed {
        let key = |v: &([p::Point; 2], f64)| (v.1, v.0[0].x, v.0[0].y, v.0[1].x, v.0[1].y);
        if current.as_ref().is_none_or(|old| key(&value) < key(old)) {
            *current = Some(value);
        }
    }
}

fn same_phase_carrier(
    a: p::Point,
    other: p::Point,
    end: usize,
    pocket_box: [[i64; 2]; 2],
    policy: &FillPolicy,
    q: &Quantizer,
) -> Option<[p::Point; 2]> {
    let (u, v) = if policy.axis == Axis::X { (0, 1) } else { (1, 0) };
    let aa = [a.x, a.y];
    // Match minimum_covering_subspan's reserved planning radius. Constructing
    // a carrier with the larger final-check radius can stop one or two ticks
    // before the subspan's required covering endpoint.
    let radius = (policy.width_mm / 2. - policy.accuracy.max_boundary_error_mm).next_down()
        - policy.accuracy.quantum_mm;
    if !radius.is_finite() || radius <= 0. {
        return None;
    }
    let far_v = q.mm((aa[v] - pocket_box[0][v])
        .abs()
        .max((aa[v] - pocket_box[1][v]).abs()));
    if far_v >= radius {
        return None;
    }
    let reach_mm = (radius * radius - far_v * far_v).sqrt();
    let reach_ticks = (reach_mm / policy.accuracy.quantum_mm).floor() as i64 - 1;
    if reach_ticks <= 0 {
        return None;
    }
    let mut extension = aa;
    extension[u] = if end == 0 {
        pocket_box[0][u].saturating_add(reach_ticks)
    } else {
        pocket_box[1][u].saturating_sub(reach_ticks)
    };
    let extension = p::Point { x: extension[0], y: extension[1] };
    (extension != other).then_some([extension, other])
}

/// Search only actual nearby row ends. A same-phase extension is derived from
/// the pocket extreme and bead radius, rather than a captured fixture point.
fn core_connector(
    pocket: &PolygonSet,
    result: &FillResult,
    core: &PolygonSet,
    center: &PolygonSet,
    allowance: &PolygonSet,
    height_mm: f64,
    b: &mut WorkBudget,
) -> p::Result<Option<([p::Point; 2], f64, usize)>> {
    let policy = &result.policy;
    let q = Quantizer::new(&policy.accuracy)?;
    let pocket_box = bounds(pocket, b)?;
    let core_box = bounds(core, b)?;
    let core_pitch = core_box[1][if policy.axis == Axis::X { 1 } else { 0 }]
        - core_box[0][if policy.axis == Axis::X { 1 } else { 0 }]
        + 1;
    let radius_ticks = q.tick(policy.width_mm / 2.)?.abs();
    let (u, v) = if policy.axis == Axis::X {
        (0, 1)
    } else {
        (1, 0)
    };
    let accounting = result.general_solid.as_ref().ok_or_else(|| {
        p::error(
            "solid_material_allocation",
            "Connected ends require funded rows",
        )
    })?;
    let mut best: Option<([p::Point; 2], f64, usize)> = None;
    for i in result.boundary_path_count..result.paths.len() {
        b.charge(0, 1)?;
        let Some(owner) = accounting.allocations[i].ownership.as_ref() else {
            continue;
        };
        let path = &result.paths[i];
        if path.points.len() != 2 {
            continue;
        }
        for end in 0..2 {
            let a = row_endpoint(path, end, &q)?;
            let aa = [a.x, a.y];
            if aa[u] < pocket_box[0][u].saturating_sub(radius_ticks.saturating_mul(8))
                || aa[u] > pocket_box[1][u].saturating_add(radius_ticks.saturating_mul(8))
                || aa[v] < pocket_box[0][v].saturating_sub(radius_ticks.saturating_mul(3))
                || aa[v] > pocket_box[1][v].saturating_add(radius_ticks.saturating_mul(3))
            {
                continue;
            }
            let mut local: Option<([p::Point; 2], f64)> = None;
            // A row's funded span may stop short of its own clipped chord.
            // Build a carrier through the nearest missing extreme, preserving
            // a full bead radius to the far side of that extreme.
            let other = row_endpoint(path, 1 - end, &q)?;
            if let Some(carrier) = same_phase_carrier(a, other, end, pocket_box, policy, &q) {
                better_candidate(&mut local, candidate(pocket,
                    carrier, policy.width_mm, height_mm,
                    center, allowance, policy, b)?);
            }
            for j in result.boundary_path_count..result.paths.len() {
                b.charge(0, 1)?;
                if i == j {
                    continue;
                }
                let Some(peer) = accounting.allocations[j].ownership.as_ref() else {
                    continue;
                };
                if peer.core_region_index != owner.core_region_index
                    || !(owner.band_bounds_ticks[1][v] == peer.band_bounds_ticks[0][v]
                        || peer.band_bounds_ticks[1][v] == owner.band_bounds_ticks[0][v])
                    || result.paths[j].points.len() != 2
                {
                    continue;
                }
                for peer_end in 0..2 {
                    let z = row_endpoint(&result.paths[j], peer_end, &q)?;
                    if !opposite_end(a, z, pocket_box, policy.axis, radius_ticks) {
                        continue;
                    }
                    better_candidate(
                        &mut local,
                        candidate(
                            pocket,
                            [a, z],
                            policy.width_mm,
                            height_mm,
                            center,
                            allowance,
                            policy,
                            b,
                        )?,
                    );
                }
                // At an aperture split, the neighbouring row may continue
                // through the pocket while both of its endcaps are distant.
                // Its side anchor comes from the exact core chord at the
                // shared ownership-band edge, not a sampled fixture x.
                let edge = if owner.band_bounds_ticks[1][v] == peer.band_bounds_ticks[0][v] {
                    owner.band_bounds_ticks[1][v]
                } else {
                    owner.band_bounds_ticks[0][v]
                };
                let side_chords = clip::rows(core, policy.axis, core_pitch, edge, b)?;
                let peer_ends = [
                    row_endpoint(&result.paths[j], 0, &q)?,
                    row_endpoint(&result.paths[j], 1, &q)?,
                ];
                let peer_lo =
                    [peer_ends[0].x, peer_ends[0].y][u].min([peer_ends[1].x, peer_ends[1].y][u]);
                let peer_hi =
                    [peer_ends[0].x, peer_ends[0].y][u].max([peer_ends[1].x, peer_ends[1].y][u]);
                for chord in side_chords.spans {
                    for tip in chord {
                        let coord = [tip.x, tip.y][u];
                        let mut z = [a.x, a.y];
                        z[u] = coord.clamp(peer_lo, peer_hi);
                        z[v] = [peer_ends[0].x, peer_ends[0].y][v];
                        let z = p::Point { x: z[0], y: z[1] };
                        if !opposite_end(a, z, pocket_box, policy.axis, radius_ticks) {
                            continue;
                        }
                        better_candidate(
                            &mut local,
                            candidate(
                                pocket,
                                [a, z],
                                policy.width_mm,
                                height_mm,
                                center,
                                allowance,
                                policy,
                                b,
                            )?,
                        );
                    }
                }
            }
            if let Some((span, area)) = local {
                let key = |c: &([p::Point; 2], f64, usize)| (c.1, c.2);
                let proposed = (span, area, owner.core_region_index);
                if best.as_ref().is_none_or(|old| key(&proposed) < key(old)) {
                    best = Some(proposed);
                }
            }
        }
    }
    Ok(best)
}

/// An acute pocket is outside the nominal row core. Rebuild the same source
/// inset at the *actual* bead width, then consider only spans clipped from
/// that center. No nominal-center exception or allowance widening is used.
fn acute_connector(
    pocket: &PolygonSet,
    policy: &FillPolicy,
    allowance: &PolygonSet,
    center_for_width: &PolygonSet,
    height_mm: f64,
    b: &mut WorkBudget,
) -> p::Result<Option<([p::Point; 2], f64)>> {
    let q = Quantizer::new(&policy.accuracy)?;
    let bb = bounds(pocket, b)?;
    let (u, v) = if policy.axis == Axis::X {
        (0, 1)
    } else {
        (1, 0)
    };
    let radius = q
        .tick((height_mm / 2. - policy.accuracy.max_boundary_error_mm).next_down())?
        .abs();
    let mut best = None;
    let mut center_lo = i64::MAX;
    let mut center_hi = i64::MIN;
    for ring in center_for_width.rings() {
        for pt in &ring.points {
            b.charge(0, 1)?;
            let xy = [pt.x, pt.y];
            center_lo = center_lo.min(xy[v]);
            center_hi = center_hi.max(xy[v]);
        }
    }
    if center_hi <= center_lo {
        return Ok(None);
    }
    let pitch = center_hi - center_lo + 1;
    // Every pocket vertex must lie within one effective bead radius of the
    // phase. Sample only that necessary interval, including both extremes.
    // Exact capsule/admission and the full sweep decide acceptance.
    let low = bb[1][v].saturating_sub(radius);
    let high = bb[0][v].saturating_add(radius);
    if low > high {
        return Ok(None);
    }
    for step in 0..=16i64 {
        b.charge(0, 1)?;
        let phase = low + (high - low) * step / 16;
        if phase <= center_lo || phase >= center_hi {
            continue;
        }
        let clipped = clip::rows(center_for_width, policy.axis, pitch, phase, b)?;
        for span in clipped.spans {
            let ends = [[span[0].x, span[0].y], [span[1].x, span[1].y]];
            if ends[1][u] < bb[0][u].saturating_sub(radius)
                || ends[0][u] > bb[1][u].saturating_add(radius)
            {
                continue;
            }
            // The clipped chord's endpoints lie on the centre boundary. The
            // least funded covering subspan may clamp to one of them, where
            // strict open-centre admission must refuse. Move each chord end
            // one grid tick into its own interior before solving; final
            // covering, debit and allowance checks remain unchanged.
            let mut interior = span;
            let lo = [span[0].x, span[0].y][u];
            let hi = [span[1].x, span[1].y][u];
            if hi - lo <= 2 {
                continue;
            }
            if u == 0 {
                interior[0].x += 1;
                interior[1].x -= 1;
            } else {
                interior[0].y += 1;
                interior[1].y -= 1;
            }
            better_candidate(
                &mut best,
                candidate(
                    pocket,
                    interior,
                    height_mm,
                    height_mm,
                    center_for_width,
                    allowance,
                    policy,
                    b,
                )?,
            );
        }
    }
    Ok(best)
}

pub(in crate::fslicer::fill) fn plan(
    result: &FillResult,
    section: &p::LayerSection,
    nominal_center: &PolygonSet,
    allowance: &PolygonSet,
    height_mm: f64,
    b: &mut WorkBudget,
) -> p::Result<Option<Plan>> {
    b.temporary(|b| {
        let Some(accounting) = result.general_solid.as_ref() else {
            trace("no_accounting", usize::MAX, 0.);
            return Ok((None, 0));
        };
        if !accounting.material_allocation_resolved
            || accounting.allocations.len() != result.paths.len()
            || result.paths.len() <= result.boundary_path_count
            || hash(section, b)? != result.section_sha256
            || hash(&result.target, b)? != accounting.target_sha256
            || hash(nominal_center, b)? != accounting.center_domain_sha256
            || hash(allowance, b)? != accounting.allowance_sha256
        {
            trace("source_or_ledger_binding", usize::MAX, 0.);
            return Ok((None, 0));
        }
        let construction = result.sweep_construction.as_ref().ok_or_else(|| {
            p::error("fill_geometry", "Connected ends require the baseline sweep")
        })?;
        let q = Quantizer::new(&result.policy.accuracy)?;
        let loss = height_mm * (1. - std::f64::consts::PI / 4.);
        let spacing = result.policy.width_mm - loss;
        let mut records = Vec::new();
        let core = domain::domain(
            &result.target,
            allowance,
            accounting.center_inset_mm,
            &accounting.center_rule,
            spacing / 2.,
            &result.policy.accuracy,
            &mut records,
            b,
        )?;
        if hash(&core, b)? != accounting.row_core_sha256 {
            trace("core_hash", usize::MAX, 0.);
            return Ok((None, 0));
        }
        let core_edges = core.rings().try_fold(0u64, |n, ring| n.checked_add(ring.points.len() as u64))
            .ok_or_else(|| p::error("resource_budget", "Connected-end core edge count overflow"))?;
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
            trace("no_missing", usize::MAX, 0.);
            return Ok((None, 0));
        }
        let mut actual_width_center: Option<PolygonSet> = None;
        let mut connectors = Vec::new();
        for pocket_index in 0..missing.regions.len() {
            b.charge(0, 1)?;
            let pocket = missing.select_region(pocket_index, &result.policy.accuracy, b)?;
            if !has_deep_vertex(&pocket, &section.polygons, result.policy.width_mm / 2., &q, b)? {
                continue;
            }
            let first = pocket.regions[0].outer.points[0];
            b.charge(0, core_edges)?;
            let inside_core = core.contains_point(first);
            for ring in pocket.rings() {
                for &vertex in &ring.points {
                    b.charge(0, core_edges)?;
                    if core.contains_point(vertex) != inside_core {
                        trace("core_straddle", pocket_index, 0.);
                        return Ok((None, 0));
                    }
                }
            }
            trace(if inside_core { "core_pocket" } else { "acute_pocket" }, pocket_index, 0.);
            let selected = if inside_core {
                core_connector(
                    &pocket,
                    result,
                    &core,
                    nominal_center,
                    allowance,
                    height_mm,
                    b,
                )?
                .map(|(span, area, region)| (span, area, region, false))
            } else {
                if actual_width_center.is_none() {
                    let used_overlap = (result.policy.wall_overlap_mm
                        - result.policy.accuracy.max_boundary_error_mm
                        - result.policy.overlap_check_step_mm)
                        .max(0.);
                    let guard =
                        allowance.boundary_error_bound_mm + result.policy.accuracy.quantum_mm;
                    let inset = height_mm / 2. + guard - used_overlap;
                    let mut narrow_policy = result.policy.clone();
                    narrow_policy.width_mm = height_mm;
                    // Reconstruct the actual-width centre through the same
                    // source rule used for the nominal centre. A backed
                    // contour's row base is direct-inset; its nominal tips
                    // are not an actual-width centre.
                    let base_rule = accounting.center_rule.base_for_corner_accounting()
                        .unwrap_or(&accounting.center_rule);
                    let narrow_center = if matches!(base_rule, CenterRule::AllowanceInset { .. }) {
                        let rule = CenterRule::AllowanceInset {
                            inset_mm: height_mm / 2. + guard,
                        };
                        domain::domain(
                            &result.target, allowance, inset, &rule, 0.,
                            &result.policy.accuracy, &mut records, b,
                        )?
                    } else {
                        domain::general_center(
                            &result.target, allowance, inset, guard, &narrow_policy,
                            &mut records, b,
                        )?.0
                    };
                    actual_width_center = Some(narrow_center);
                }
                acute_connector(
                    &pocket,
                    &result.policy,
                    allowance,
                    actual_width_center.as_ref().unwrap(),
                    height_mm,
                    b,
                )?
                .map(|(span, area)| (span, area, usize::MAX, true))
            };
            let Some((span, funded_area_mm2, region, outside_core)) = selected else {
                trace(if inside_core { "core_candidate_none" } else { "acute_candidate_none" },
                    pocket_index, connectors.len() as f64);
                return Ok((None, 0));
            };
            grow(&mut connectors, b)?;
            connectors.push(Connector {
                span,
                width_mm: if outside_core {
                    height_mm
                } else {
                    result.policy.width_mm
                },
                funded_area_mm2,
                core_region_index: region,
                outside_core,
                pocket_index,
            });
        }
        if connectors.is_empty() {
            trace("no_connectors", usize::MAX, 0.);
            return Ok((None, 0));
        }
        b.charge(
            0,
            (connectors.len() as u64).saturating_mul(connectors.len().max(1).ilog2() as u64 + 1),
        )?;
        connectors.sort_by(|a, z| {
            a.width_mm
                .total_cmp(&z.width_mm)
                .then_with(|| a.pocket_index.cmp(&z.pocket_index))
        });
        let demand: f64 = connectors.iter().map(|c| c.funded_area_mm2).sum();
        if !demand.is_finite() || demand <= 0. {
            trace("bad_demand", usize::MAX, demand);
            return Ok((None, 0));
        }
        let v = if result.policy.axis == Axis::X { 1 } else { 0 };
        let mut slack = Vec::new();
        for i in result.boundary_path_count..result.paths.len() {
            b.charge(0, 1)?;
            let Some(owner) = accounting.allocations[i].ownership.as_ref() else {
                continue;
            };
            let path = &result.paths[i];
            if path.points.len() != 2 || hash(path, b)? != accounting.allocations[i].path_sha256 {
                return Err(p::error(
                    "solid_material_allocation",
                    "Connected-end donor changed",
                ));
            }
            let length = path_length(path);
            let origin_area = path.desired_volume_mm3 / height_mm;
            let epsilon = 64. * f64::EPSILON * owner.area_mm2.abs().max(1.);
            if !length.is_finite() || length <= 0. || (origin_area - owner.area_mm2).abs() > epsilon
            {
                continue;
            }
            let phase = q.tick(path.points[0].0[v])?;
            let m = q.mm((phase - owner.band_bounds_ticks[0][v])
                .abs()
                .max((owner.band_bounds_ticks[1][v] - phase).abs()));
            let minimum_flow = spacing.max(2. * m - loss);
            let available = (origin_area - minimum_flow * length).max(0.);
            if available > epsilon {
                grow(&mut slack, b)?;
                slack.push((available, i));
            }
        }
        b.charge(
            0,
            (slack.len() as u64).saturating_mul(slack.len().max(1).ilog2() as u64 + 1),
        )?;
        slack.sort_by(|a, z| z.0.total_cmp(&a.0).then_with(|| a.1.cmp(&z.1)));
        let mut chosen = 0usize;
        let mut total = 0.;
        while chosen < slack.len() && total < demand {
            total += slack[chosen].0;
            chosen += 1;
        }
        if total < demand || chosen == 0 {
            trace("insufficient_funding", usize::MAX, demand - total);
            return Ok((None, 0));
        }
        let mut donors = Vec::new();
        let mut assigned = 0.;
        for (rank, &(capacity, i)) in slack[..chosen].iter().enumerate() {
            b.charge(0, 1)?;
            let desired = if rank + 1 == chosen {
                demand - assigned
            } else {
                demand * capacity / total
            };
            let old = &result.paths[i];
            let length = path_length(old);
            let width = (old.desired_volume_mm3 / height_mm - desired) / length + loss;
            let actual = length * capsule_flow(width, height_mm);
            let debit = old.desired_volume_mm3 / height_mm - actual;
            let epsilon = 64. * f64::EPSILON * demand.abs().max(1.);
            if !width.is_finite()
                || width < result.policy.width_mm
                || debit < 0.
                || debit > capacity + epsilon
                || (debit - desired).abs() > epsilon
            {
                trace("donor_width_or_debit", i, desired);
                return Ok((None, 0));
            }
            let owner = accounting.allocations[i].ownership.as_ref().unwrap();
            grow(&mut donors, b)?;
            donors.push(Donor {
                path_index: i,
                original_cell_sha256: owner.cell_sha256.clone(),
                original_area_mm2: owner.area_mm2,
                transferred_area_mm2: debit,
                replacement_width_mm: width,
            });
            assigned += debit;
        }
        if (assigned - demand).abs() > 64. * f64::EPSILON * demand.abs().max(1.) {
            trace("assigned_debit_mismatch", usize::MAX, assigned - demand);
            return Ok((None, 0));
        }
        trace("plan_ready", connectors.len(), demand);
        let plan = Plan {
            connectors,
            donors,
            original_path_count: result.paths.len(),
            original_target_sha256: hash(&result.target, b)?,
            original_coverage_sha256: hash(&result.coverage, b)?,
            original_allowance_sha256: hash(allowance, b)?,
            original_arc_tolerance_mm: construction.arc_tolerance_mm,
        };
        let retained = plan.connectors.capacity() * std::mem::size_of::<Connector>()
            + plan.donors.capacity() * std::mem::size_of::<Donor>()
            + plan
                .donors
                .iter()
                .map(|d| d.original_cell_sha256.capacity())
                .sum::<usize>()
            + plan.original_target_sha256.capacity()
            + plan.original_coverage_sha256.capacity()
            + plan.original_allowance_sha256.capacity();
        Ok((Some(plan), retained as u64))
    })
}

fn copy_path(path: &d::NativePath, b: &mut WorkBudget) -> p::Result<d::NativePath> {
    let mut bytes = path.id.capacity()
        + path.object_id.capacity()
        + path.material_id.capacity()
        + path.stratum.id.capacity()
        + path.points.capacity() * std::mem::size_of::<d::PointMm>()
        + path.memberships.capacity() * std::mem::size_of::<Vec<d::FeatureMembership>>();
    for members in &path.memberships {
        bytes += members.capacity() * std::mem::size_of::<d::FeatureMembership>();
        for member in members {
            bytes += member.feature_id.capacity();
        }
    }
    b.charge(bytes as u64, 1)?;
    Ok(path.clone())
}

pub(in crate::fslicer::fill) fn materialize(
    result: &FillResult,
    plan: &Plan,
    input: LayerInput<'_>,
    features: &d::FeatureSet,
    height_mm: f64,
    b: &mut WorkBudget,
) -> p::Result<Vec<d::NativePath>> {
    if result.paths.len() != plan.original_path_count || input.section.object.id != result.object_id
    {
        return Err(p::error("stale_source", "Connected-end source changed"));
    }
    let q = Quantizer::new(&result.policy.accuracy)?;
    reserve::<d::NativePath>(result.paths.len() + plan.connectors.len(), b)?;
    let mut paths = Vec::with_capacity(result.paths.len() + plan.connectors.len());
    for old in &result.paths {
        paths.push(copy_path(old, b)?);
    }
    for donor in &plan.donors {
        let path = &mut paths[donor.path_index];
        path.bead.width_mm = donor.replacement_width_mm;
        let volume = path_length(path)
            * d::bead_area(&path.bead).map_err(|e| p::error(&e.code, e.message))?;
        if !volume.is_finite() || volume <= 0. {
            return Err(p::error(
                "fill_volume_accounting",
                "Nonfinite donor replacement",
            ));
        }
        path.desired_volume_mm3 = volume;
    }
    let template = result
        .paths
        .get(result.boundary_path_count)
        .ok_or_else(|| {
            p::error(
                "solid_material_allocation",
                "Connected-end path template missing",
            )
        })?;
    for connector in &plan.connectors {
        let xy = connector.span.map(|point| point_mm(point, &q));
        let length = (xy[1][0] - xy[0][0]).hypot(xy[1][1] - xy[0][1]);
        let bead = d::DesiredBead {
            width_mm: connector.width_mm,
            height_mm,
            cross_section: d::CrossSection::RoundedRectangle,
        };
        let volume = length * d::bead_area(&bead).map_err(|e| p::error(&e.code, e.message))?;
        let claimed = connector.funded_area_mm2 * height_mm;
        if !volume.is_finite()
            || volume <= 0.
            || (volume - claimed).abs()
                > 64. * f64::EPSILON * volume.abs().max(claimed.abs()).max(1.)
        {
            return Err(p::error(
                "fill_volume_accounting",
                "Connected-end actual length/debit differ",
            ));
        }
        reserve::<d::PointMm>(2, b)?;
        let points = vec![
            d::PointMm([xy[0][0], xy[0][1], q.mm(result.slab.top)]),
            d::PointMm([xy[1][0], xy[1][1], q.mm(result.slab.top)]),
        ];
        let members = memberships(&points, &result.object_id, features, b)?;
        b.charge((result.path_geometry_sha256.len() + 96) as u64, 1)?;
        let id = format!(
            "fill-connected:{}:{}",
            result.path_geometry_sha256, connector.pocket_index
        );
        b.metadata(&(
            &id,
            &template.object_id,
            &template.material_id,
            &template.stratum,
        ))?;
        let mut path = copy_path(template, b)?;
        path.id = id;
        path.points = points;
        path.memberships = members;
        path.bead = bead;
        path.desired_volume_mm3 = volume;
        paths.push(path);
    }
    Ok(paths)
}

fn check_openings(
    result: &FillResult,
    added: &PolygonSet,
    input: LayerInput<'_>,
    features: &d::FeatureSet,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    let q = Quantizer::new(&result.policy.accuracy)?;
    let role = match input.section.object.role {
        m::ObjectRole::FinishedModel => d::ObjectRole::FinishedModel,
        m::ObjectRole::SacrificialPin => d::ObjectRole::SacrificialPin,
    };
    for feature in features
        .features
        .iter()
        .filter(|f| f.object_id == result.object_id)
    {
        b.charge(0, 1)?;
        if !matches!(&feature.rule, d::CoverageRule::Empty { forbidden_roles }
            if forbidden_roles.contains(&role))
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
    Ok(true)
}

/// Publish only after a complete trial sweep and all original material,
/// source, feature and no-new-loss checks. The caller owns the trial paths;
/// every refusal returns before changing the original FillResult.
pub(in crate::fslicer::fill) fn accept(
    result: &mut FillResult,
    plan: Plan,
    paths: Vec<d::NativePath>,
    coverage: PolygonSet,
    construction: SweepConstruction,
    allowance: &PolygonSet,
    input: LayerInput<'_>,
    features: &d::FeatureSet,
    height_mm: f64,
    accepted_overlap: &mut Option<AcceptedOverlap>,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    if paths.len() != plan.original_path_count + plan.connectors.len()
        || result.paths.len() != plan.original_path_count
        || hash(&result.target, b)? != plan.original_target_sha256
        || hash(&result.coverage, b)? != plan.original_coverage_sha256
        || hash(allowance, b)? != plan.original_allowance_sha256
        || construction.arc_tolerance_mm != plan.original_arc_tolerance_mm
        || coverage.boundary_error_bound_mm > construction.sweep_error_limit_mm
        || coverage.boundary_error_bound_mm + construction.post_sweep_allowance_mm
            > result.policy.accuracy.max_boundary_error_mm
    {
        trace("accept_binding_or_sweep_error", usize::MAX, coverage.boundary_error_bound_mm);
        return Ok(false);
    }
    let Some(previous) = result.general_solid.as_ref() else {
        trace("accept_no_accounting", usize::MAX, 0.);
        return Ok(false);
    };
    if !previous.material_allocation_resolved || previous.allocations.len() != result.paths.len() {
        trace("accept_allocation_shape", usize::MAX, 0.);
        return Ok(false);
    }
    let loss = height_mm * (1. - std::f64::consts::PI / 4.);
    let spacing = result.policy.width_mm - loss;
    let q = Quantizer::new(&result.policy.accuracy)?;
    let mut donor_delta = 0.;
    for donor in &plan.donors {
        let old = &result.paths[donor.path_index];
        let new = &paths[donor.path_index];
        let allocation = &previous.allocations[donor.path_index];
        let Some(owner) = allocation.ownership.as_ref() else {
            trace("accept_donor_ownership", donor.path_index, 0.);
            return Ok(false);
        };
        if hash(old, b)? != allocation.path_sha256
            || owner.cell_sha256 != donor.original_cell_sha256
            || owner.area_mm2 != donor.original_area_mm2
            || new.bead.width_mm != donor.replacement_width_mm
            || new.points != old.points
            || new.bead.height_mm != height_mm
            || new.bead.width_mm < result.policy.width_mm
            || new.bead.width_mm > result.policy.width_mm + spacing * (MAX_SPACING_FACTOR - 1.)
        {
            trace("accept_donor_identity_or_width", donor.path_index, new.bead.width_mm);
            return Ok(false);
        }
        let old_area = old.desired_volume_mm3 / height_mm;
        let new_area = new.desired_volume_mm3 / height_mm;
        let scale = owner.area_mm2.abs().max(1.);
        if (old_area - owner.area_mm2).abs() > 64. * f64::EPSILON * scale
            || (new_area + donor.transferred_area_mm2 - owner.area_mm2).abs()
                > 64. * f64::EPSILON * scale
            || (new.desired_volume_mm3
                - path_length(new)
                    * d::bead_area(&new.bead).map_err(|e| p::error(&e.code, e.message))?)
            .abs()
                > 64. * f64::EPSILON * new.desired_volume_mm3.abs().max(1.)
        {
            trace("accept_donor_volume", donor.path_index, new_area + donor.transferred_area_mm2 - owner.area_mm2);
            return Ok(false);
        }
        let transverse = if result.policy.axis == Axis::X { 1 } else { 0 };
        let phase = q.tick(new.points[0].0[transverse])?;
        let m = q.mm((phase - owner.band_bounds_ticks[0][transverse])
            .abs()
            .max((owner.band_bounds_ticks[1][transverse] - phase).abs()));
        if m > new.bead.width_mm / 2. {
            trace("accept_donor_band", donor.path_index, m - new.bead.width_mm / 2.);
            return Ok(false);
        }
        match check_row_construction_containment(new, &coverage, &result.policy, b) {
            Ok(()) => {}
            Err(e)
                if e.code == "fill_construction_containment" || e.code == "numeric_uncertainty" =>
            {
                trace("accept_donor_construction", donor.path_index, 0.);
                return Ok(false);
            }
            Err(e) => return Err(e),
        }
        donor_delta += new.desired_volume_mm3 - old.desired_volume_mm3;
    }
    let mut connector_volume = 0.;
    for (i, connector) in plan.connectors.iter().enumerate() {
        let path = &paths[plan.original_path_count + i];
        let start = point_mm(connector.span[0], &q);
        let end = point_mm(connector.span[1], &q);
        if path.points.len() != 2
            || path.bead.width_mm != connector.width_mm
            || path.bead.height_mm != height_mm
            || [path.points[0].0[0], path.points[0].0[1]] != start
            || [path.points[1].0[0], path.points[1].0[1]] != end
            || path.object_id != result.object_id
            || path.points[0].0[2] != q.mm(result.slab.top)
            || path.points[1].0[2] != q.mm(result.slab.top)
        {
            trace("accept_connector_identity", i, 0.);
            return Ok(false);
        }
        let measured = path_length(path)
            * d::bead_area(&path.bead).map_err(|e| p::error(&e.code, e.message))?;
        let debit = connector.funded_area_mm2 * height_mm;
        if (measured - path.desired_volume_mm3).abs() > 64. * f64::EPSILON * measured.abs().max(1.)
            || (debit - measured).abs() > 64. * f64::EPSILON * measured.abs().max(1.)
        {
            trace("accept_connector_volume", i, debit - measured);
            return Ok(false);
        }
        connector_volume += measured;
    }
    let old_desired = result.volumes.desired_mm3.ok_or_else(|| {
        p::error(
            "fill_volume_accounting",
            "Connected-end base volume missing",
        )
    })?;
    let total_delta = donor_delta + connector_volume;
    let scale = old_desired.abs().max(1.);
    if total_delta.abs() > 256. * f64::EPSILON * scale {
        trace("accept_total_volume", usize::MAX, total_delta);
        return Ok(false);
    }
    // Check the original swept operands directly. Rounding target-minus-fill
    // twice can invent a sliver and refuse a genuinely conserving branch.
    // Every changed capsule contributes its complete construction footprint
    // to the interest set, including old and replacement donor widths.
    let mut boxes = Vec::new();
    for donor in &plan.donors {
        for path in [&result.paths[donor.path_index], &paths[donor.path_index]] {
            grow(&mut boxes, b)?;
            boxes.push(branch_path_bounds(
                path, result.policy.accuracy.max_boundary_error_mm, &q, b,
            )?);
        }
    }
    for path in &paths[plan.original_path_count..] {
        grow(&mut boxes, b)?;
        boxes.push(branch_path_bounds(
            path, result.policy.accuracy.max_boundary_error_mm, &q, b,
        )?);
    }
    let void = empty(&result.policy.accuracy);
    let mut gained = false;
    // exact_face bounds its edge scan by the union *bbox* of all supplied
    // boxes. A scattered cohort would make that the whole plate. One actual
    // changed-footprint box per call preserves the union's all/any logic and
    // keeps unrelated edges outside each local scan. Long donor boxes remain
    // thin; deliberately do not merge them into a full-section envelope.
    for (box_index, box_bounds) in boxes.into_iter().enumerate() {
        b.charge(0, 1)?;
        let local = [box_bounds];
        if exact_face::uncovered_face(
            &result.target, &result.coverage, &void, &coverage, &local, b,
        )?.is_some() {
            trace("accept_exact_new_loss", box_index, 0.);
            return Ok(false);
        }
        if exact_face::uncovered_face(
            &coverage, &coverage, allowance, &result.coverage, &local, b,
        )?.is_some() {
            trace("accept_exact_new_excess", box_index, 0.);
            return Ok(false);
        }
        if !gained {
            gained = exact_face::uncovered_face(
                &result.target, &coverage, &void, &result.coverage, &local, b,
            )?.is_some();
        }
    }
    if !gained {
        trace("accept_exact_no_gain", usize::MAX, 0.);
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
    let measured_overlap = if beyond_target.regions.is_empty() {
        None
    } else {
        let measured = domain::measure_overlap(
            &beyond_target, &result.target, &result.policy, b,
        )?;
        if measured.maximum_distance_upper_bound_mm > result.policy.wall_overlap_mm {
            trace("accept_overlap", usize::MAX, 0.);
            return Ok(false);
        }
        Some(AcceptedOverlap {
            operands_sha256: overlap_operands_hash(
                &coverage, &result.target, &result.policy, &beyond_target, b,
            )?,
            measured,
        })
    };
    let added = coverage
        .boolean(
            &result.coverage,
            BooleanOp::Difference,
            &result.policy.accuracy,
            b,
        )?
        .polygons;
    if !check_openings(result, &added, input, features, b)? {
        trace("accept_protected_opening", usize::MAX, 0.);
        return Ok(false);
    }

    // Reconcile transfers before constructing any persistent allocation.
    reserve::<f64>(plan.donors.len(), b)?;
    let mut remaining = Vec::with_capacity(plan.donors.len());
    for donor in &plan.donors {
        remaining.push(donor.transferred_area_mm2);
    }
    let mut funding = Vec::new();
    for connector in &plan.connectors {
        let mut needed = connector.funded_area_mm2;
        let mut debits = Vec::new();
        for (i, donor) in plan.donors.iter().enumerate() {
            b.charge(0, 1)?;
            if needed <= 0. {
                break;
            }
            let take = needed.min(remaining[i]);
            if take <= 0. {
                continue;
            }
            b.charge(donor.original_cell_sha256.capacity() as u64, 1)?;
            grow(&mut debits, b)?;
            debits.push(GeneralFunding {
                donor_path_index: donor.path_index,
                cell_sha256: donor.original_cell_sha256.clone(),
                area_mm2: take,
            });
            remaining[i] -= take;
            needed -= take;
        }
        if needed.abs() > 64. * f64::EPSILON * connector.funded_area_mm2.abs().max(1.) {
            trace("accept_funding_reconcile", connector.pocket_index, needed);
            return Ok(false);
        }
        grow(&mut funding, b)?;
        funding.push(debits);
    }
    if remaining.iter().any(|r| *r > 64. * f64::EPSILON) {
        trace("accept_unused_debit", usize::MAX, 0.);
        return Ok(false);
    }
    b.charge(previous.retained_bytes()?, 0)?;
    let mut accounting = previous.clone();
    for donor in &plan.donors {
        let allocation = &mut accounting.allocations[donor.path_index];
        allocation.path_sha256 = hash(&paths[donor.path_index], b)?;
        allocation.intended_volume_mm3 = paths[donor.path_index].desired_volume_mm3;
        allocation.ownership.as_mut().unwrap().flow_spacing_mm = donor.replacement_width_mm - loss;
    }
    reserve::<GeneralPathAllocation>(plan.connectors.len(), b)?;
    for (i, (connector, debits)) in plan.connectors.iter().zip(funding).enumerate() {
        let index = plan.original_path_count + i;
        accounting.allocations.push(GeneralPathAllocation {
            path_index: index,
            path_sha256: hash(&paths[index], b)?,
            intended_volume_mm3: paths[index].desired_volume_mm3,
            kind: GeneralPathKind::ConnectedEnd {
                pocket_index: connector.pocket_index,
                outside_core: connector.outside_core,
            },
            ownership: None,
            nominal_footprint_area_mm2: None,
            funding: debits,
        });
    }
    accounting.row_intended_volume_mm3 += donor_delta;
    accounting.connected_end_intended_volume_mm3 += connector_volume;
    accounting.intended_volume_mm3 += total_delta;
    accounting.intended_minus_target_area_height_mm3 =
        accounting.intended_volume_mm3 - accounting.target_area_height_mm3;
    accounting.ownership_volume_difference_mm3 =
        accounting.intended_volume_mm3 - accounting.ownership_envelope_area_mm2 * height_mm;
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
    if accounting.spacing_adjustment_factor > MAX_SPACING_FACTOR {
        trace("accept_spacing_factor", usize::MAX, accounting.spacing_adjustment_factor);
        return Ok(false);
    }
    result.paths = paths;
    result.general_solid = Some(accounting);
    result.volumes.desired_mm3 = Some(old_desired + total_delta);
    result.coverage = coverage;
    result.sweep_construction = Some(construction);
    result.ordering = FillOrdering::BoundaryContoursRowsAndConnectedEnds;
    // Publish the completed measurement only with the accepted paths/sweep.
    *accepted_overlap = measured_overlap;
    Ok(true)
}

fn point_mm(point: p::Point, q: &Quantizer) -> [f64; 2] {
    [q.mm(point.x), q.mm(point.y)]
}

fn vertex_distance(point: [f64; 2], lo: [f64; 2], hi: [f64; 2]) -> f64 {
    let delta = [hi[0] - lo[0], hi[1] - lo[1]];
    let squared = delta[0] * delta[0] + delta[1] * delta[1];
    let t = if squared > 0. {
        (((point[0] - lo[0]) * delta[0] + (point[1] - lo[1]) * delta[1]) / squared).clamp(0., 1.)
    } else {
        0.
    };
    (point[0] - lo[0] - t * delta[0]).hypot(point[1] - lo[1] - t * delta[1])
}

/// Return the least funded quantised subsegment on an already proposed
/// carrier. Every complete pocket lies in the convex hull of its vertices;
/// the capsule is convex, so vertex containment proves ideal containment.
/// Actual normalized sweeps and complete-source checks remain independent.
pub(in crate::fslicer::fill) fn minimum_covering_subspan(
    pocket: &PolygonSet,
    carrier: [p::Point; 2],
    width_mm: f64,
    height_mm: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<Option<([p::Point; 2], f64)>> {
    let q = Quantizer::new(&policy.accuracy)?;
    let flow = width_mm - height_mm * (1. - std::f64::consts::PI / 4.);
    let radius = (width_mm / 2. - policy.accuracy.max_boundary_error_mm).next_down();
    // Reserve one grid quantum while solving the ideal covering interval.
    // Snapping either proposed endpoint inward can otherwise lose a complete
    // captured pocket vertex. The emitted span is still checked below against
    // the unchanged radius and actual material debit.
    let radius_plan = radius - policy.accuracy.quantum_mm;
    if !flow.is_finite() || flow <= 0. || !radius_plan.is_finite() || radius_plan <= 0. {
        return Ok(None);
    }
    let lo = point_mm(carrier[0], &q);
    let hi = point_mm(carrier[1], &q);
    let length = (hi[0] - lo[0]).hypot(hi[1] - lo[1]);
    if !length.is_finite() || length < policy.accuracy.quantum_mm {
        return Ok(None);
    }
    let unit = [(hi[0] - lo[0]) / length, (hi[1] - lo[1]) / length];
    let mut left = f64::NEG_INFINITY;
    let mut right = f64::INFINITY;
    let mut vertices = 0usize;
    for ring in pocket.rings() {
        for vertex in &ring.points {
            b.charge(0, 1)?;
            vertices += 1;
            let v = point_mm(*vertex, &q);
            let delta = [v[0] - lo[0], v[1] - lo[1]];
            let along = delta[0] * unit[0] + delta[1] * unit[1];
            let across = (delta[0] * unit[1] - delta[1] * unit[0]).abs();
            if across >= radius_plan {
                return Ok(None);
            }
            let reach = (radius_plan * radius_plan - across * across).sqrt();
            left = left.max(along - reach);
            right = right.min(along + reach);
        }
    }
    if vertices < 3 || left > length || right < 0. {
        return Ok(None);
    }
    let area = pocket.area_mm2(&policy.accuracy)?;
    if !area.is_finite() || area <= 0. {
        return Ok(None);
    }
    // Two endpoint snaps can shorten a diagonal by at most sqrt(2) grid
    // quanta. The two-tick length reservation dominates that bound; emitted
    // coordinates and volume are still recomputed and must satisfy the debit.
    let material_ticks = (area / flow / policy.accuracy.quantum_mm).ceil();
    if !material_ticks.is_finite()
        || material_ticks < 0.
        || material_ticks > (policy.accuracy.max_coordinate_ticks - 2) as f64
    {
        return Ok(None);
    }
    let cover_length = (left - right).max(0.);
    let wanted = cover_length.max(q.mm(material_ticks as i64 + 2));
    if wanted > length {
        return Ok(None);
    }
    let center = ((left + right) / 2.).clamp(0., length);
    let mut begin = center - wanted / 2.;
    let mut end = center + wanted / 2.;
    if begin < 0. {
        end -= begin;
        begin = 0.;
    }
    if end > length {
        begin -= end - length;
        end = length;
    }
    if begin < 0. || end > length || end <= begin {
        return Ok(None);
    }
    let span = [
        q.point([lo[0] + begin * unit[0], lo[1] + begin * unit[1]])?,
        q.point([lo[0] + end * unit[0], lo[1] + end * unit[1]])?,
    ];
    if span[0] == span[1] {
        return Ok(None);
    }
    let actual = span.map(|point| point_mm(point, &q));
    let actual_length = (actual[1][0] - actual[0][0]).hypot(actual[1][1] - actual[0][1]);
    let funded_area = actual_length * flow;
    if !funded_area.is_finite() || funded_area < area {
        return Ok(None);
    }
    for ring in pocket.rings() {
        for vertex in &ring.points {
            b.charge(0, 1)?;
            if vertex_distance(point_mm(*vertex, &q), actual[0], actual[1]) > radius {
                return Ok(None);
            }
        }
    }
    Ok(Some((span, funded_area)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> FillPolicy {
        FillPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            arc_tolerance_mm: 0.001,
            wall_overlap_mm: 0.085,
            phase_mm: 0.,
            overlap_check_step_mm: 0.01,
            axis: Axis::X,
            tool: 0,
            accuracy: p::AccuracyPolicy::default(),
        }
    }
    fn budget() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 512 * 1024 * 1024,
            wall_time_seconds: 60,
            max_candidates: 4,
            max_input_bytes: 1024 * 1024,
        })
        .unwrap()
    }
    fn pocket(points: &[[f64; 2]], policy: &FillPolicy, b: &mut WorkBudget) -> PolygonSet {
        let q = Quantizer::new(&policy.accuracy).unwrap();
        PolygonSet::from_rings(
            vec![p::Ring {
                points: points.iter().map(|xy| q.point(*xy).unwrap()).collect(),
            }],
            &policy.accuracy,
            b,
        )
        .unwrap()
    }

    #[cfg(threedp_private_regressions)]
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/src/fslicer/fill/connected-end-regressions.rs"));

    #[test]
    fn exhausted_row_funding_refuses_without_mutating_fill_result() {
        let policy = policy();
        let mut b = budget();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let source = pocket(
            &[[0., 0.], [10., 0.], [10., 3.], [3., 3.], [3., 8.], [0., 8.]],
            &policy,
            &mut b,
        );
        let section = p::LayerSection {
            implementation: p::implementation_identity(),
            object: m::ManufacturingObject {
                id: "model".into(), instance_id: "instance".into(),
                role: m::ObjectRole::FinishedModel,
                geometry: m::Geometry {
                    artifact: crate::evidence::Artifact {
                        path: "analytic-exhausted-funding".into(),
                        sha256: crate::evidence::digest_bytes(b"analytic-exhausted-funding"),
                    },
                    units: "mm".into(), source_to_part: m::IDENTITY, part_to_plate: m::IDENTITY,
                },
                material_id: "pla".into(), pin_contacts: vec![],
            },
            slab: p::LayerSlab {
                index: 0, bottom: 0, section: q.tick(0.1).unwrap(),
                top: q.tick(0.2).unwrap(), requested_bottom_mm: 0.,
                requested_top_mm: 0.2, final_sliver: false, source_top_mm: None,
                top_quantization_delta_mm: 0.,
            },
            polygons: source, segments: vec![], inherited_features: vec![],
            numerical_error_bound_mm: 1e-5, source_tessellation_error_mm: Some(0.),
            half_open_rule: "analytic exhausted funding",
        };
        let walls = walls::generate_layer_walls(
            &section, &d::FeatureSet::default(),
            &walls::WallPolicy {
                width_mm: 0.4, nozzle_diameter_mm: 0.4, count: 1,
                spacing_mm: 0.4, order: walls::WallOrder::OuterFirst,
                join: p::OffsetJoin::Miter { limit: 2. }, arc_tolerance_mm: 0.001,
                max_boundary_deviation_mm: 0.1, boundary_sample_step_mm: 0.01,
                tool: 0, accuracy: policy.accuracy.clone(),
            }, &mut b,
        ).unwrap();
        let mut result = fill_region(
            LayerInput { section: &section, walls: &walls },
            &walls.residual_interior, FillKind::Bottom,
            &d::FeatureSet::default(), &policy, &mut b,
        ).unwrap();
        let used_overlap = (policy.wall_overlap_mm - policy.accuracy.max_boundary_error_mm
            - policy.overlap_check_step_mm).max(0.);
        let mut stages = Vec::new();
        let allowance = domain::overlap_allowance(
            &result.target, LayerInput { section: &section, walls: &walls },
            used_overlap, &policy, &mut stages, &mut b,
        ).unwrap();
        let accounting = result.general_solid.as_ref().unwrap();
        assert!(!accounting.allocations.iter().any(|allocation|
            matches!(allocation.kind, GeneralPathKind::ConnectedEnd { .. })));
        let center = domain::domain(
            &result.target, &allowance, accounting.center_inset_mm,
            &accounting.center_rule, 0., &policy.accuracy, &mut stages, &mut b,
        ).unwrap();
        assert_eq!(hash(&center, &mut b).unwrap(), accounting.center_domain_sha256);

        let height = 0.2;
        let loss = height * (1. - std::f64::consts::PI / 4.);
        let spacing = policy.width_mm - loss;
        let core = domain::domain(
            &result.target, &allowance, accounting.center_inset_mm,
            &accounting.center_rule, spacing / 2., &policy.accuracy, &mut stages, &mut b,
        ).unwrap();
        assert_eq!(hash(&core, &mut b).unwrap(), accounting.row_core_sha256);
        let mut total_slack = 0.;
        for i in result.boundary_path_count..result.paths.len() {
            let Some(owner) = accounting.allocations[i].ownership.as_ref() else { continue; };
            let path = &result.paths[i];
            let transverse = if policy.axis == Axis::X { 1 } else { 0 };
            let phase = q.tick(path.points[0].0[transverse]).unwrap();
            let m = q.mm((phase - owner.band_bounds_ticks[0][transverse]).abs()
                .max((owner.band_bounds_ticks[1][transverse] - phase).abs()));
            let minimum_flow = spacing.max(2. * m - loss);
            total_slack += (path.desired_volume_mm3 / height
                - minimum_flow * path_length(path)).max(0.);
        }
        assert!(total_slack > 0., "baseline has a real funded donor pool");
        // Isolate one source-deep, row-end obligation using the real core,
        // centre and allowance. It is test-only missing coverage; it does not
        // claim the old emitted paths actually left this pocket uncovered.
        let mut funded_pocket = None;
        for i in result.boundary_path_count..result.paths.len() {
            if accounting.allocations[i].ownership.is_none() { continue; }
            let path = &result.paths[i];
            if path.points.len() != 2 { continue; }
            for end in 0..2 {
                let a = path.points[end].0;
                let z = path.points[1 - end].0;
                let length = (z[0] - a[0]).hypot(z[1] - a[1]);
                if length < 0.4 { continue; }
                let xy = [a[0] + 0.12 * (z[0] - a[0]) / length,
                    a[1] + 0.12 * (z[1] - a[1]) / length];
                let p = pocket(&[
                    [xy[0] - 0.005, xy[1] - 0.005],
                    [xy[0] + 0.005, xy[1] - 0.005],
                    [xy[0] + 0.005, xy[1] + 0.005],
                    [xy[0] - 0.005, xy[1] + 0.005],
                ], &policy, &mut b);
                if !p.regions[0].outer.points.iter().all(|v| core.contains_point(*v))
                    || !has_deep_vertex(&p, &section.polygons, 0.2, &q, &mut b).unwrap()
                { continue; }
                if let Some((_, area, _)) = core_connector(
                    &p, &result, &core, &center, &allowance, height, &mut b,
                ).unwrap() {
                    if area < total_slack {
                        funded_pocket = Some(p);
                        break;
                    }
                }
            }
            if funded_pocket.is_some() { break; }
        }
        let funded_pocket = funded_pocket.expect("source-derived admitted connector has funding");
        result.coverage = result.target.boolean(
            &funded_pocket, BooleanOp::Difference, &policy.accuracy, &mut b,
        ).unwrap().polygons;
        let isolated = result.target.boolean(
            &result.coverage, BooleanOp::Difference, &policy.accuracy, &mut b,
        ).unwrap().polygons;
        assert_eq!(isolated.regions.len(), 1, "only the constructed pocket is missing");
        assert!(plan(&result, &section, &center, &allowance, height, &mut b)
            .unwrap().is_some(), "same candidate is funded before exhaustion");

        // Adversarially exhaust every row's existing cell debit at the same
        // band/flow floor used by the production donor selector. This is a
        // refusal test, not a successful sliced result or a material waiver.
        let mut rows = 0;
        for i in result.boundary_path_count..result.paths.len() {
            let Some(owner) = result.general_solid.as_mut().unwrap().allocations[i].ownership.as_mut()
            else { continue; };
            rows += 1;
            let transverse = if policy.axis == Axis::X { 1 } else { 0 };
            let phase = q.tick(result.paths[i].points[0].0[transverse]).unwrap();
            let m = q.mm((phase - owner.band_bounds_ticks[0][transverse]).abs()
                .max((owner.band_bounds_ticks[1][transverse] - phase).abs()));
            let minimum_flow = spacing.max(2. * m - loss);
            let length = path_length(&result.paths[i]);
            result.paths[i].bead.width_mm = minimum_flow + loss;
            result.paths[i].desired_volume_mm3 = minimum_flow * length * height;
            owner.area_mm2 = minimum_flow * length;
            owner.flow_spacing_mm = minimum_flow;
            assert!((result.paths[i].desired_volume_mm3 / height - minimum_flow * length)
                .abs() <= 64. * f64::EPSILON * owner.area_mm2.abs().max(1.));
            result.general_solid.as_mut().unwrap().allocations[i].path_sha256 =
                hash(&result.paths[i], &mut b).unwrap();
        }
        assert!(rows > 0);
        let before = serde_json::to_vec(&result).unwrap();
        assert!(plan(&result, &section, &center, &allowance, height, &mut b)
            .unwrap().is_none());
        assert_eq!(serde_json::to_vec(&result).unwrap(), before);
    }

    #[test]
    fn short_connector_covers_complete_oblique_pocket_and_pays_actual_length() {
        let policy = policy();
        let mut b = budget();
        let p = pocket(
            &[[0.31, 0.04], [0.39, 0.04], [0.39, 0.09], [0.31, 0.09]],
            &policy,
            &mut b,
        );
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let carrier = [q.point([0., 0.]).unwrap(), q.point([1., 0.]).unwrap()];
        let (span, area) = minimum_covering_subspan(&p, carrier, 0.4, 0.2, &policy, &mut b)
            .unwrap()
            .expect("oblique pocket has a funded subspan");
        let ends = span.map(|point| point_mm(point, &q));
        for vertex in &p.regions[0].outer.points {
            assert!(vertex_distance(point_mm(*vertex, &q), ends[0], ends[1]) < 0.195);
        }
        let actual = (ends[1][0] - ends[0][0]).hypot(ends[1][1] - ends[0][1]);
        assert_eq!(area, actual * capsule_flow(0.4, 0.2));
        assert!(area >= p.area_mm2(&policy.accuracy).unwrap());
        assert!(
            actual < 0.2,
            "uses a short funded segment, not the one-mm carrier"
        );
    }

    #[test]
    fn transverse_unreachable_or_underfunded_carrier_is_refused() {
        let policy = policy();
        let mut b = budget();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let long = [q.point([0., 0.]).unwrap(), q.point([1., 0.]).unwrap()];
        let far = pocket(
            &[[0.2, 0.205], [0.3, 0.205], [0.3, 0.22], [0.2, 0.22]],
            &policy,
            &mut b,
        );
        assert!(
            minimum_covering_subspan(&far, long, 0.4, 0.2, &policy, &mut b)
                .unwrap()
                .is_none()
        );
        let wide = pocket(
            &[[0., -0.15], [0.1, -0.15], [0.1, 0.15], [0., 0.15]],
            &policy,
            &mut b,
        );
        let too_short = [q.point([0., 0.]).unwrap(), q.point([0.02, 0.]).unwrap()];
        assert!(
            minimum_covering_subspan(&wide, too_short, 0.4, 0.2, &policy, &mut b)
                .unwrap()
                .is_none()
        );
    }
}
