//! Full-role inventory for an explicit wider-sparse/top-bridge alternative.
//! This preserves all source top material, including uncommanded and
//! unsupported remainder. It never grants process or package eligibility.
use super::*;
use crate::native_foundation as foundation;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
pub struct TopCorridor {
    /// Both paths are present in the actual predecessor and rooted in prior model.
    pub prior_rib_ids: [String; 2],
    /// Independent full-footprint anchor witnesses and actual deposited geometry.
    pub bridge: BridgeResult,
}

#[derive(Debug, Serialize)]
pub struct TopCorridorSkip {
    pub prior_rib_ids: [String; 2],
    pub reason: &'static str,
    /// Exact rejected target or deposited-footprint intersection, when relevant.
    pub intersection_area_mm2: Option<f64>,
    /// Only a rejected deposited-footprint collision carries this proxy.
    pub deposited_overlap_area_height_proxy_mm3: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct TopCoverCandidate {
    pub source_sha256: String,
    pub top_section_sha256: String,
    pub requested_sparse_fraction: f64,
    pub selected_sparse_fraction: f64,
    pub selected_sparse_width_mm: f64,
    pub requested_bridge_phase_mm: f64,
    pub additional_sparse_desired_volume_mm3: f64,
    /// The exact complete source-derived top role, never a local rectangle.
    pub full_top_target: PolygonSet,
    /// Union of the source-contained, non-overlapping selected corridors.
    pub bridge_target: PolygonSet,
    /// Every other top-role region, including wall-side/opening-adjacent work.
    pub ordinary_target: PolygonSet,
    /// Right-to-left, disjoint source-derived corridors; empty means no anchor grant.
    pub corridors: Vec<TopCorridor>,
    /// Adjacent pairs not granted as corridors, with a bounded local reason.
    pub skipped_corridors: Vec<TopCorridorSkip>,
    /// Each disconnected remainder is retained, even with zero paths/issues.
    pub ordinary_fills: Vec<FillResult>,
    /// Actual prior-only foundation of every ordinary top path.
    pub ordinary_foundation: Option<foundation::FoundationReport>,
    pub missing_selected_prior_paths: Vec<String>,
    /// Widened prior beads whose independently replayed root is not prior model.
    pub unrooted_selected_prior_paths: Vec<String>,
    pub unsupported_top_paths: Vec<String>,
    /// Nominal union of every generated bridge and ordinary fill footprint.
    pub generated_coverage: PolygonSet,
    /// Full top minus all generated footprints; no rejected bridge row vanishes.
    pub uncommanded_top: PolygonSet,
    /// Full top minus accepted bridge and wholly self-supported fill products.
    /// A partly unsupported fill product receives no optimistic area credit.
    pub unqualified_top: PolygonSet,
    pub new_top_desired_volume_mm3: f64,
    /// Nominal geometry/rooting only; whole-layer FS00 quality, purpose,
    /// lowering and process remain separate authorities. The wide sparse
    /// bead and circular bridge are process-pending even if this is true.
    pub complete_nominal_rooted_top: bool,
}

fn union(
    a: &PolygonSet,
    z: &PolygonSet,
    policy: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    Ok(a.boolean(z, BooleanOp::Union, policy, b)?.polygons)
}

fn difference(
    a: &PolygonSet,
    z: &PolygonSet,
    policy: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    Ok(a.boolean(z, BooleanOp::Difference, policy, b)?.polygons)
}

/// A source edge nearer than this distance would leave two independently
/// generated ordinary contours in a strip narrower than their flow spacing.
/// The final fill still proves its own actual paths, volume and coverage.
fn ordinary_contour_clearance_ticks(
    policy: &FillPolicy,
    height_mm: f64,
    q: &Quantizer,
) -> p::Result<i64> {
    let loss = height_mm * (1. - std::f64::consts::PI / 4.);
    let flow_spacing = policy.width_mm - loss;
    let required = policy.width_mm
        + flow_spacing
        + 2. * (policy.accuracy.max_boundary_error_mm + policy.accuracy.quantum_mm);
    if !required.is_finite() || flow_spacing <= 0. || required <= 0. {
        return Err(p::error(
            "top_cover_scope",
            "Invalid ordinary contour spacing",
        ));
    }
    let mut ticks = q.tick(required)?;
    if q.mm(ticks) < required {
        ticks = ticks
            .checked_add(1)
            .ok_or_else(|| p::error("coordinate_range", "Ordinary contour clearance overflow"))?;
    }
    Ok(ticks)
}

/// Conservative L-infinity clearance to every original top-role edge. Edge
/// boxes may reject a diagonal candidate; they never invent room near a hole.
fn clear_of_role_edges(
    bounds: [[i64; 2]; 2],
    roles: &PolygonSet,
    clearance: i64,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    for ring in roles.rings() {
        for (&a, &z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            b.charge(0, 1)?;
            let lo = [a.x.min(z.x), a.y.min(z.y)];
            let hi = [a.x.max(z.x), a.y.max(z.y)];
            let gap = |axis: usize| {
                if hi[axis] < bounds[0][axis] {
                    bounds[0][axis] - hi[axis]
                } else if lo[axis] > bounds[1][axis] {
                    lo[axis] - bounds[1][axis]
                } else {
                    0
                }
            };
            if gap(0) < clearance && gap(1) < clearance {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Move only the candidate's short ends away from source-derived horizontal
/// edges. This does not crop the source top role or change bridge eligibility.
fn trim_to_ordinary_room(
    x: [i64; 2],
    mut y: [i64; 2],
    full_top: &PolygonSet,
    clearance: i64,
    b: &mut WorkBudget,
) -> p::Result<Option<[i64; 2]>> {
    let original = y;
    let mut lower = None::<i64>;
    let mut upper = None::<i64>;
    for ring in full_top.rings() {
        for (&a, &z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            b.charge(0, 1)?;
            if a.x.max(z.x) <= x[0] || a.x.min(z.x) >= x[1] {
                continue;
            }
            let low = a.y.min(z.y);
            let high = a.y.max(z.y);
            if high <= original[0] {
                lower = Some(lower.map_or(high, |old| old.max(high)));
            }
            if low >= original[1] {
                upper = Some(upper.map_or(low, |old| old.min(low)));
            }
        }
    }
    if let Some(edge) = lower {
        y[0] = y[0]
            .max(edge.checked_add(clearance).ok_or_else(|| {
                p::error("coordinate_range", "Lower ordinary clearance overflow")
            })?);
    }
    if let Some(edge) = upper {
        y[1] = y[1]
            .min(edge.checked_sub(clearance).ok_or_else(|| {
                p::error("coordinate_range", "Upper ordinary clearance overflow")
            })?);
    }
    Ok((y[0] < y[1]).then_some(y))
}

fn record_skip(
    skipped: &mut Vec<TopCorridorSkip>,
    left: &d::NativePath,
    right: &d::NativePath,
    reason: &'static str,
    intersection_area_mm2: Option<f64>,
    deposited_overlap_area_height_proxy_mm3: Option<f64>,
    b: &mut WorkBudget,
) -> p::Result<()> {
    b.charge(std::mem::size_of::<TopCorridorSkip>() as u64, 1)?;
    b.metadata(&left.id)?;
    b.metadata(&right.id)?;
    skipped.push(TopCorridorSkip {
        prior_rib_ids: [left.id.clone(), right.id.clone()],
        reason,
        intersection_area_mm2,
        deposited_overlap_area_height_proxy_mm3,
    });
    Ok(())
}

/// The explicit wider L2 product supplies only geometry and accounting. The
/// unchanged foundation report and bridge constructor prove actual prior roots
/// and local full-footprint anchors. Replaying the complete source stack and
/// exposure partition binds `full_top_target`; no caller crop can replace it.
pub fn generate_top_cover_candidate(
    frozen: &m::FrozenPlan,
    section_policy: p::SectionPolicy,
    inputs: &[LayerInput<'_>],
    shell_policy: &ShellPolicy,
    previous: &d::DepositionPlan,
    previous_report: &foundation::FoundationReport,
    wider: &FillResult,
    choice: &TopAnchorSparse,
    bridge_policy: &BridgePolicy,
    top_policy: &FillPolicy,
    limits: &d::Limits,
    b: &mut WorkBudget,
) -> p::Result<TopCoverCandidate> {
    b.checkpoint()?;
    if shell_policy.accuracy != bridge_policy.accuracy
        || shell_policy.accuracy != top_policy.accuracy
        || previous.manufacturing.request_sha256() != frozen.request_sha256()
        || previous.manufacturing.candidate_sha256() != frozen.candidate_sha256()
    {
        return Err(p::error(
            "top_cover_source",
            "Top, prior intent and policies differ from the frozen source",
        ));
    }
    // The frozen request binds the material identity, while the actual wider
    // prior paths carry this candidate's selected tool. Neither caller policy
    // may silently switch tools when funding the adjacent bridge/top paths.
    b.charge(0, (wider.paths.len() as u64).saturating_add(1))?;
    if !wider.paths.is_empty()
        && (bridge_policy.tool != top_policy.tool
            || wider.paths.iter().any(|path| {
                path.tool != bridge_policy.tool
                    || path.material_id != frozen.request().declaration().material.id
            }))
    {
        return Err(p::error(
            "top_cover_tool",
            "Bridge and top tools must match the selected wider prior paths and frozen material; regenerate with one bound tool",
        ));
    }
    foundation::verify(previous_report, previous, limits, b)?;
    let source =
        p::section_plan_source_with_policy(frozen, &top_policy.accuracy, section_policy, b)?;
    let surfaces =
        super::surfaces::classify_surfaces_from_source(inputs, shell_policy, &source, b)?;
    let top_index = wider
        .slab
        .index
        .checked_add(1)
        .ok_or_else(|| p::error("top_cover_scope", "Adjacent top layer index overflow"))?;
    b.charge(0, inputs.len() as u64)?;
    let position = inputs
        .iter()
        .position(|input| {
            input.section.object.id == wider.object_id
                && input.section.slab.index == top_index
                && input.section.slab.bottom == wider.slab.top
        })
        .ok_or_else(|| p::error("top_cover_scope", "No adjacent actual top section"))?;
    let input = inputs[position];
    let full_top = &surfaces.layers[position].top;
    if full_top.regions.is_empty()
        || wider.source_sha256 != input.section.object.geometry.artifact.sha256
        || wider.paths.is_empty()
        || wider.policy.width_mm != choice.selected_width_mm
        || wider.sparse_lattice.as_ref().is_none_or(|lattice| {
            lattice.requested_reference_fraction != choice.selected_reference_fraction
        })
        || !matches!(wider.kind, FillKind::Sparse { fraction }
            if fraction == choice.selected_reference_fraction)
        || m::canonical_hash_bounded(wider, b)? != choice.selected_fill_sha256
    {
        return Err(p::error(
            "top_cover_scope",
            "Wider material or complete source top does not bind the explicit choice",
        ));
    }
    let q = Quantizer::new(&top_policy.accuracy)?;
    let top_diameter = q.mm(input.section.slab.top - input.section.slab.bottom);
    if top_diameter != bridge_policy.diameter_mm || top_diameter <= 0. {
        return Err(p::error(
            "top_cover_scope",
            "Top circular diameter must equal the actual profile slab",
        ));
    }
    // Only actual straight wider ribs can fund the local alternative. The
    // common corridor and bridge witness prove usable span and full anchors.
    b.charge(
        (wider.paths.len() as u64)
            .saturating_mul(std::mem::size_of::<(&d::NativePath, f64, f64, f64)>() as u64),
        wider.paths.len() as u64,
    )?;
    let mut ribs = Vec::new();
    for path in &wider.paths {
        b.charge(0, path.points.len() as u64 + 1)?;
        if path.points.len() != 2
            || path.points[0].0[0] != path.points[1].0[0]
            || path.bead.width_mm != choice.selected_width_mm
        {
            continue;
        }
        let low = path.points[0].0[1].min(path.points[1].0[1]);
        let high = path.points[0].0[1].max(path.points[1].0[1]);
        ribs.push((path, path.points[0].0[0], low, high));
    }
    if ribs.len() < 2 {
        return Err(p::error(
            "top_cover_anchor_pair",
            "Complete source has fewer than two actual straight wider ribs",
        ));
    }
    b.charge(
        0,
        ribs.len() as u64 * (ribs.len().max(1).ilog2() as u64 + 1),
    )?;
    ribs.sort_by(|a, z| a.1.total_cmp(&z.1).then(a.0.id.cmp(&z.0.id)));
    let ordinary_clearance = ordinary_contour_clearance_ticks(top_policy, top_diameter, &q)?;
    let mut missing_selected_prior_paths = Vec::new();
    b.charge(
        0,
        (wider.paths.len() as u64).saturating_mul(previous.paths.len().max(1).ilog2() as u64 + 1),
    )?;
    for path in &wider.paths {
        b.charge(0, 1)?;
        if previous.paths.get(&path.id) != Some(path) {
            b.metadata(&path.id)?;
            missing_selected_prior_paths.push(path.id.clone());
        }
    }
    b.charge(
        0,
        (wider.paths.len() as u64).saturating_mul(previous_report.model_roots.len() as u64),
    )?;
    let mut unrooted_selected_prior_paths = Vec::new();
    for path in &wider.paths {
        if !previous_report.model_roots.iter().any(|root| {
            root.path_id == path.id
                && matches!(
                    &root.root,
                    foundation::ModelRoot::PriorModelDeposition { .. }
                )
        }) {
            b.metadata(&path.id)?;
            unrooted_selected_prior_paths.push(path.id.clone());
        }
    }
    // Each bridge call receives the same verified predecessor, never another
    // same-layer bay. A rib can anchor at most one admitted full-width bay.
    b.charge(ribs.len() as u64, ribs.len() as u64)?;
    let mut consumed = vec![false; ribs.len()];
    let mut bridge_target = PolygonSet::empty();
    bridge_target.quantum_mm = top_policy.accuracy.quantum_mm;
    let mut bridge_coverage = PolygonSet::empty();
    bridge_coverage.quantum_mm = top_policy.accuracy.quantum_mm;
    let mut corridors = Vec::new();
    let mut skipped_corridors = Vec::new();
    for right_index in (1..ribs.len()).rev() {
        b.checkpoint()?;
        let left_index = right_index - 1;
        let left = ribs[left_index];
        let right = ribs[right_index];
        if consumed[left_index] || consumed[right_index] {
            record_skip(
                &mut skipped_corridors,
                left.0,
                right.0,
                "shared_rib",
                None,
                None,
                b,
            )?;
            continue;
        }
        b.charge(
            0,
            ((missing_selected_prior_paths.len() + unrooted_selected_prior_paths.len()) as u64)
                .saturating_mul(2),
        )?;
        if missing_selected_prior_paths.contains(&left.0.id)
            || missing_selected_prior_paths.contains(&right.0.id)
            || unrooted_selected_prior_paths.contains(&left.0.id)
            || unrooted_selected_prior_paths.contains(&right.0.id)
        {
            record_skip(
                &mut skipped_corridors,
                left.0,
                right.0,
                "missing_prior_root",
                None,
                None,
                b,
            )?;
            continue;
        }
        let y0 = left.2.max(right.2) + 2. * top_diameter;
        let y1 = left.3.min(right.3) - 2. * top_diameter;
        if !(y1 > y0 && right.1 > left.1) {
            record_skip(
                &mut skipped_corridors,
                left.0,
                right.0,
                "no_common_corridor",
                None,
                None,
                b,
            )?;
            continue;
        }
        let x0 = left.1 - left.0.bead.width_mm / 2.;
        let x1 = right.1 + right.0.bead.width_mm / 2.;
        let x = [q.tick(x0)?, q.tick(x1)?];
        let Some(y) = trim_to_ordinary_room(
            x,
            [q.tick(y0)?, q.tick(y1)?],
            full_top,
            ordinary_clearance,
            b,
        )?
        else {
            record_skip(
                &mut skipped_corridors,
                left.0,
                right.0,
                "narrow_ordinary_channel",
                None,
                None,
                b,
            )?;
            continue;
        };
        let bounds = [[x[0], y[0]], [x[1], y[1]]];
        if !clear_of_role_edges(bounds, full_top, ordinary_clearance, b)?
            || !clear_of_role_edges(bounds, &bridge_target, ordinary_clearance, b)?
        {
            record_skip(
                &mut skipped_corridors,
                left.0,
                right.0,
                "narrow_ordinary_channel",
                None,
                None,
                b,
            )?;
            continue;
        }
        let target = PolygonSet::from_rings(
            vec![p::Ring {
                points: [
                    p::Point { x: x[0], y: y[0] },
                    p::Point { x: x[1], y: y[0] },
                    p::Point { x: x[1], y: y[1] },
                    p::Point { x: x[0], y: y[1] },
                ]
                .to_vec(),
            }],
            &top_policy.accuracy,
            b,
        )?;
        if !difference(&target, full_top, &top_policy.accuracy, b)?
            .regions
            .is_empty()
        {
            record_skip(
                &mut skipped_corridors,
                left.0,
                right.0,
                "outside_full_top",
                None,
                None,
                b,
            )?;
            continue;
        }
        if !bridge_target.regions.is_empty() {
            let intersection = target
                .boolean(
                    &bridge_target,
                    BooleanOp::Intersection,
                    &top_policy.accuracy,
                    b,
                )?
                .polygons;
            if !intersection.regions.is_empty() {
                let area = intersection.area_mm2(&top_policy.accuracy)?;
                record_skip(
                    &mut skipped_corridors,
                    left.0,
                    right.0,
                    "target_overlap",
                    Some(area),
                    None,
                    b,
                )?;
                continue;
            }
        }
        let mut policy = bridge_policy.clone();
        // The bridge constructor insets this exact target by radius plus the
        // unchanged accuracy margin. Start one grid tick inside that centre
        // domain, rather than leaving a whole diameter below its first row.
        let lower_tick = target
            .rings()
            .flat_map(|ring| &ring.points)
            .map(|point| point.y)
            .min()
            .ok_or_else(|| p::error("top_cover_target", "Bridge corridor has no lower edge"))?;
        let inset_tick = q.tick(top_diameter / 2. + policy.accuracy.max_boundary_error_mm)?;
        let phase_tick = lower_tick
            .checked_add(inset_tick)
            .and_then(|tick| tick.checked_add(1))
            .ok_or_else(|| p::error("coordinate_range", "Bridge phase exceeds tick range"))?;
        policy.phase_mm = q.mm(phase_tick);
        if q.tick(policy.phase_mm)? != phase_tick {
            return Err(p::error(
                "numeric_uncertainty",
                "Bridge phase is not stable on the declared grid",
            ));
        }
        let bridge = super::bridge::generate_bridges(
            previous,
            previous_report,
            &input.section.object.id,
            input.section.slab.index,
            &target,
            &policy,
            limits,
            b,
        )?;
        b.charge(
            0,
            (bridge.witnesses.len() as u64)
                .saturating_mul(previous.paths.len() as u64)
                .saturating_mul(2),
        )?;
        let anchored_to_pair = bridge.paths.len() == bridge.witnesses.len()
            && bridge.witnesses.iter().all(|witness| {
                let first = &witness.anchors[0].supporting_paths;
                let second = &witness.anchors[1].supporting_paths;
                (first.contains(&left.0.id) && second.contains(&right.0.id))
                    || (first.contains(&right.0.id) && second.contains(&left.0.id))
            });
        if bridge.paths.is_empty() || bridge.selected_axis != Axis::X || !anchored_to_pair {
            record_skip(
                &mut skipped_corridors,
                left.0,
                right.0,
                "no_pair_anchored_rows",
                None,
                None,
                b,
            )?;
            continue;
        }
        if !bridge_coverage.regions.is_empty() {
            let intersection = bridge
                .coverage
                .boolean(
                    &bridge_coverage,
                    BooleanOp::Intersection,
                    &top_policy.accuracy,
                    b,
                )?
                .polygons;
            if !intersection.regions.is_empty() {
                let area = intersection.area_mm2(&top_policy.accuracy)?;
                record_skip(
                    &mut skipped_corridors,
                    left.0,
                    right.0,
                    "coverage_overlap",
                    Some(area),
                    Some(area * top_diameter),
                    b,
                )?;
                continue;
            }
        }
        bridge_target = if bridge_target.regions.is_empty() {
            super::copy_polygon(&target, b)?
        } else {
            union(&bridge_target, &target, &top_policy.accuracy, b)?
        };
        bridge_coverage = if bridge_coverage.regions.is_empty() {
            super::copy_polygon(&bridge.coverage, b)?
        } else {
            union(&bridge_coverage, &bridge.coverage, &top_policy.accuracy, b)?
        };
        b.charge(std::mem::size_of::<TopCorridor>() as u64, 1)?;
        b.metadata(&left.0.id)?;
        b.metadata(&right.0.id)?;
        corridors.push(TopCorridor {
            prior_rib_ids: [left.0.id.clone(), right.0.id.clone()],
            bridge,
        });
        consumed[left_index] = true;
        consumed[right_index] = true;
    }
    let ordinary_target = difference(full_top, &bridge_target, &top_policy.accuracy, b)?;
    let assembled = union(&ordinary_target, &bridge_target, &top_policy.accuracy, b)?;
    if !difference(full_top, &assembled, &top_policy.accuracy, b)?
        .regions
        .is_empty()
        || !difference(&assembled, full_top, &top_policy.accuracy, b)?
            .regions
            .is_empty()
        || !ordinary_target
            .boolean(
                &bridge_target,
                BooleanOp::Intersection,
                &top_policy.accuracy,
                b,
            )?
            .polygons
            .regions
            .is_empty()
    {
        return Err(p::error(
            "top_cover_partition",
            "All bridges and ordinary remainder must conserve the original top role",
        ));
    }
    let (_, features) = d::manufacturing_bindings_with_budget(frozen, limits, b)
        .map_err(|e| p::error(&e.code, e.message))?;
    let mut ordinary_fills = Vec::new();
    b.charge(
        (ordinary_target.regions.len() as u64)
            .saturating_mul(std::mem::size_of::<FillResult>() as u64),
        ordinary_target.regions.len() as u64,
    )?;
    for region in 0..ordinary_target.regions.len() {
        b.checkpoint()?;
        let component = ordinary_target.select_region(region, &top_policy.accuracy, b)?;
        ordinary_fills.push(super::sparse::fill_region_from_source(
            &source,
            input,
            &component,
            FillKind::Top,
            &features,
            top_policy,
            b,
        )?);
    }
    // Top paths receive only actual earlier layers as support. A same-layer
    // bridge or mesh does not promote an otherwise unsupported ordinary fill.
    b.metadata(&previous.paths)?;
    let mut top_paths: BTreeMap<String, d::NativePath> = previous.paths.clone();
    let mut selected_top = Vec::new();
    for fill in &ordinary_fills {
        for path in &fill.paths {
            b.metadata(path)?;
            if top_paths.insert(path.id.clone(), path.clone()).is_some() {
                return Err(p::error(
                    "path_collision",
                    "Top candidate path aliases prior deposition",
                ));
            }
            selected_top.push(path.id.clone());
        }
    }
    // Bridge rows and junctions retain their independent prior-only witness
    // paths, but no two commanded paths may share an ID with one another or
    // with the predecessor/ordinary intent.
    let mut bridge_ids = std::collections::BTreeSet::new();
    for corridor in &corridors {
        for path in corridor
            .bridge
            .paths
            .iter()
            .chain(&corridor.bridge.junction_paths)
        {
            b.charge((std::mem::size_of::<&str>() + 64) as u64, 1)?;
            if top_paths.contains_key(&path.id) || !bridge_ids.insert(path.id.as_str()) {
                return Err(p::error(
                    "path_collision",
                    "Bridge path aliases predecessor, another bridge or ordinary top",
                ));
            }
        }
    }
    let ordinary_foundation = if selected_top.is_empty() {
        None
    } else {
        let intent = d::DepositionPlan::new_with_budget(
            frozen,
            top_paths,
            previous.dependencies.clone(),
            limits,
            b,
        )
        .map_err(|e| p::error(&e.code, e.message))?;
        Some(foundation::classify(
            &intent,
            &selected_top,
            &top_policy.accuracy,
            limits,
            b,
        )?)
    };
    let mut unsupported_top_paths = Vec::new();
    if let Some(report) = &ordinary_foundation {
        for row in &report.models {
            b.charge(0, 1)?;
            if !matches!(
                &row.classification,
                foundation::FoundationClass::SelfSupported { .. }
            ) {
                b.metadata(&row.path_id)?;
                unsupported_top_paths.push(row.path_id.clone());
            }
        }
    }
    let mut generated_coverage = super::copy_polygon(&bridge_coverage, b)?;
    let mut qualified_coverage = super::copy_polygon(&bridge_coverage, b)?;
    for fill in &ordinary_fills {
        generated_coverage = union(&generated_coverage, &fill.coverage, &top_policy.accuracy, b)?;
        b.charge(
            0,
            (fill.paths.len() as u64).saturating_mul(unsupported_top_paths.len() as u64),
        )?;
        if fill
            .paths
            .iter()
            .all(|path| !unsupported_top_paths.contains(&path.id))
        {
            qualified_coverage =
                union(&qualified_coverage, &fill.coverage, &top_policy.accuracy, b)?;
        }
    }
    let uncommanded_top = difference(full_top, &generated_coverage, &top_policy.accuracy, b)?;
    let unqualified_top = difference(full_top, &qualified_coverage, &top_policy.accuracy, b)?;
    let ordinary_volume = ordinary_fills.iter().try_fold(0.0, |total, fill| {
        let volume = fill.volumes.desired_mm3.ok_or_else(|| {
            p::error(
                "fill_volume_accounting",
                "Top fill lacks actual commanded volume",
            )
        })?;
        let next = total + volume;
        next.is_finite()
            .then_some(next)
            .ok_or_else(|| p::error("numeric_overflow", "Top candidate line-volume overflow"))
    })?;
    let new_top_desired_volume_mm3 =
        corridors
            .iter()
            .try_fold(ordinary_volume, |sum, corridor| {
                let next = sum + corridor.bridge.desired_volume_mm3;
                next.is_finite().then_some(next).ok_or_else(|| {
                    p::error("numeric_overflow", "Combined top line-volume overflow")
                })
            })?;
    let complete_nominal_rooted_top = !corridors.is_empty()
        && unqualified_top.regions.is_empty()
        && missing_selected_prior_paths.is_empty()
        && unrooted_selected_prior_paths.is_empty()
        && ordinary_fills
            .iter()
            .all(|fill| fill.excess.regions.is_empty())
        && ordinary_fills.iter().all(|fill| {
            fill.issues
                .iter()
                .all(|issue| issue.code == "foundation_unclassified")
        });
    let result = TopCoverCandidate {
        source_sha256: input.section.object.geometry.artifact.sha256.clone(),
        top_section_sha256: m::canonical_hash_bounded(input.section, b)?,
        requested_sparse_fraction: choice.requested_reference_fraction,
        selected_sparse_fraction: choice.selected_reference_fraction,
        selected_sparse_width_mm: choice.selected_width_mm,
        requested_bridge_phase_mm: bridge_policy.phase_mm,
        additional_sparse_desired_volume_mm3: choice.added_desired_volume_mm3,
        full_top_target: super::copy_polygon(full_top, b)?,
        bridge_target,
        ordinary_target,
        corridors,
        skipped_corridors,
        ordinary_fills,
        ordinary_foundation,
        missing_selected_prior_paths,
        unrooted_selected_prior_paths,
        unsupported_top_paths,
        generated_coverage,
        uncommanded_top,
        unqualified_top,
        new_top_desired_volume_mm3,
        complete_nominal_rooted_top,
    };
    b.metadata(&result)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 4 * 1024 * 1024,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1024,
        })
        .unwrap()
    }

    fn ring(points: &[(i64, i64)]) -> p::Ring {
        p::Ring {
            points: points.iter().map(|&(x, y)| p::Point { x, y }).collect(),
        }
    }

    fn square(x0: i64, y0: i64, x1: i64, y1: i64, hole: bool) -> p::Ring {
        let mut boundary = ring(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)]);
        if hole {
            boundary.points.reverse();
        }
        boundary
    }

    fn role(rings: Vec<p::Ring>, b: &mut WorkBudget) -> PolygonSet {
        PolygonSet::from_rings(rings, &p::AccuracyPolicy::default(), b).unwrap()
    }

    #[test]
    fn boundary_accepts_exact_clearance_and_rejects_one_tick_less() {
        let mut b = budget();
        let source = role(vec![square(0, 0, 1000, 1000, false)], &mut b);
        assert!(clear_of_role_edges([[100, 100], [200, 200]], &source, 100, &mut b).unwrap());
        assert!(!clear_of_role_edges([[99, 100], [199, 200]], &source, 100, &mut b).unwrap());
    }

    #[test]
    fn source_hole_edge_gets_the_same_clearance() {
        let mut b = budget();
        let source = role(
            vec![
                square(0, 0, 2000, 2000, false),
                square(800, 800, 1200, 1200, true),
            ],
            &mut b,
        );
        assert!(clear_of_role_edges([[650, 900], [750, 1000]], &source, 50, &mut b).unwrap());
        assert!(!clear_of_role_edges([[651, 900], [751, 1000]], &source, 50, &mut b).unwrap());
    }

    #[test]
    fn diagonal_edge_box_may_conservatively_reject_far_intersection() {
        let mut b = budget();
        let source = role(vec![ring(&[(0, 0), (1000, 1000), (0, 1000)])], &mut b);
        let bounds = [[200, 700], [300, 800]];
        // For y=x, the true L-infinity distance is at least 200 ticks.
        assert!((bounds[0][1] - bounds[1][0]) / 2 > 100);
        assert!(!clear_of_role_edges(bounds, &source, 100, &mut b).unwrap());
    }

    #[test]
    fn end_trim_returns_empty_when_source_edges_consume_the_span() {
        let mut b = budget();
        let source = role(vec![square(0, 0, 1000, 1000, false)], &mut b);
        assert_eq!(
            trim_to_ordinary_room([200, 300], [50, 950], &source, 100, &mut b).unwrap(),
            Some([100, 900])
        );
        assert_eq!(
            trim_to_ordinary_room([200, 300], [100, 900], &source, 500, &mut b).unwrap(),
            None
        );
    }
}
