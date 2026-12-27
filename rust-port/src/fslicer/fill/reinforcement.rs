//! Explicit extra bottom material over an unchanged source-bound fill result.
//! This is a nominal geometry candidate, not conserved solid infill, a
//! foundation certificate, or physical/process qualification.
use super::*;

/// The base product remains unchanged. Every additional line is commanded
/// material, including portions whose nominal footprint overlaps old fill.
#[derive(Debug, Serialize)]
pub struct BottomReinforcement {
    pub schema: &'static str,
    pub implementation_sha256: String,
    pub request_sha256: String,
    pub candidate_sha256: String,
    pub source_sha256: String,
    pub section_sha256: String,
    pub wall_input_sha256: String,
    pub target_sha256: String,
    pub base_fill_sha256: String,
    pub base_path_geometry_sha256: String,
    pub paths: Vec<d::NativePath>,
    /// Sweep of added paths alone, using the original arc and error cap.
    pub added_coverage: PolygonSet,
    /// Independent sweep of the exact base plus added paths in emitted order.
    pub combined_coverage: PolygonSet,
    /// Actual target residual remains explicit; no complete-solid flag is set.
    pub remaining_unfilled: PolygonSet,
    pub nominal_overlap_with_base_mm2: f64,
    pub baseline_desired_volume_mm3: f64,
    pub added_desired_volume_mm3: f64,
    pub total_desired_volume_mm3: f64,
    pub selection_eligible: bool,
}

impl BottomReinforcement {
    fn retained_bytes(&self) -> p::Result<u64> {
        let mut bytes = std::mem::size_of::<Self>() as u64;
        for s in [
            &self.implementation_sha256,
            &self.request_sha256,
            &self.candidate_sha256,
            &self.source_sha256,
            &self.section_sha256,
            &self.wall_input_sha256,
            &self.target_sha256,
            &self.base_fill_sha256,
            &self.base_path_geometry_sha256,
        ] {
            bytes = bytes.checked_add(s.capacity() as u64).ok_or_else(|| {
                p::error("resource_budget", "Bottom reinforcement identity overflow")
            })?;
        }
        bytes = bytes
            .checked_add((self.paths.capacity() * std::mem::size_of::<d::NativePath>()) as u64)
            .ok_or_else(|| p::error("resource_budget", "Bottom reinforcement path overflow"))?;
        for path in &self.paths {
            let mut path_bytes = path.id.capacity()
                + path.object_id.capacity()
                + path.material_id.capacity()
                + path.stratum.id.capacity()
                + path.points.capacity() * std::mem::size_of::<d::PointMm>()
                + path.memberships.capacity() * std::mem::size_of::<Vec<d::FeatureMembership>>();
            for members in &path.memberships {
                path_bytes += members.capacity() * std::mem::size_of::<d::FeatureMembership>();
                for member in members {
                    path_bytes += member.feature_id.capacity();
                }
            }
            bytes = bytes.checked_add(path_bytes as u64).ok_or_else(|| {
                p::error("resource_budget", "Bottom reinforcement path overflow")
            })?;
        }
        for polygon in [
            &self.added_coverage,
            &self.combined_coverage,
            &self.remaining_unfilled,
        ] {
            bytes = bytes.checked_add(polygon.retained_bytes()?).ok_or_else(|| {
                p::error("resource_budget", "Bottom reinforcement coverage overflow")
            })?;
        }
        Ok(bytes)
    }
}

fn bounds(polygon: &PolygonSet, b: &mut WorkBudget) -> p::Result<[[i64; 2]; 2]> {
    let mut lo = [i64::MAX; 2];
    let mut hi = [i64::MIN; 2];
    for ring in polygon.rings() {
        for pt in &ring.points {
            b.charge(0, 1)?;
            lo[0] = lo[0].min(pt.x);
            lo[1] = lo[1].min(pt.y);
            hi[0] = hi[0].max(pt.x);
            hi[1] = hi[1].max(pt.y);
        }
    }
    if lo[0] >= hi[0] || lo[1] >= hi[1] {
        return Err(p::error("reinforcement_geometry", "Missing pocket has no positive bounds"));
    }
    Ok([lo, hi])
}

/// One nominal-width horizontal candidate for one complete actual missing
/// component. Unreachable components are left in `remaining_unfilled`.
fn candidate(
    pocket: &PolygonSet,
    center: &PolygonSet,
    allowance: &PolygonSet,
    height: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<Option<[p::Point; 2]>> {
    let q = Quantizer::new(&policy.accuracy)?;
    let pocket_box = bounds(pocket, b)?;
    let center_box = bounds(center, b)?;
    let (u, v) = match policy.axis {
        Axis::X => (0, 1),
        Axis::Y => return Err(p::error("reinforcement_scope", "Only the selected X bottom raster has this explicit alternative")),
    };
    let radius_mm = (policy.width_mm / 2. - policy.accuracy.max_boundary_error_mm).next_down();
    if !radius_mm.is_finite() || radius_mm <= policy.accuracy.quantum_mm {
        return Err(p::error("reinforcement_scope", "Nominal bead has no guarded pocket reach"));
    }
    let radius = q.tick(radius_mm)?.abs();
    let low = pocket_box[1][v].saturating_sub(radius);
    let high = pocket_box[0][v].saturating_add(radius);
    if low > high {
        return Ok(None);
    }
    let pitch = center_box[1][v]
        .checked_sub(center_box[0][v])
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| p::error("resource_budget", "Reinforcement clip pitch overflow"))?;
    let mut best: Option<([p::Point; 2], f64)> = None;
    for step in 0..=16_i128 {
        b.charge(0, 1)?;
        let phase = i64::try_from(i128::from(low) + i128::from(high - low) * step / 16)
            .map_err(|_| p::error("numeric_overflow", "Reinforcement phase overflow"))?;
        if phase <= center_box[0][v] || phase >= center_box[1][v] {
            continue;
        }
        let clipped = clip::rows(center, policy.axis, pitch, phase, b)?;
        for span in clipped.spans {
            let lo = [span[0].x, span[0].y][u];
            let hi = [span[1].x, span[1].y][u];
            if hi < pocket_box[0][u].saturating_sub(radius)
                || lo > pocket_box[1][u].saturating_add(radius)
                || hi - lo <= 2
            {
                continue;
            }
            // The clipped endpoints are on the centre boundary. Keep the
            // covering search inside the same source-derived open centre.
            let mut interior = span;
            interior[0].x += 1;
            interior[1].x -= 1;
            let Some((proposal, area)) = solid::minimum_covering_subspan(
                pocket, interior, policy.width_mm, height, policy, b,
            )? else {
                continue;
            };
            if !solid::endpoints_in_open_center(proposal, center, b)?
                || !domain::admits_span(
                    proposal,
                    allowance,
                    policy.width_mm / 2.,
                    &policy.accuracy,
                    b,
                )?
            {
                continue;
            }
            let key = |value: &([p::Point; 2], f64)| {
                (value.1, value.0[0].x, value.0[0].y, value.0[1].x, value.0[1].y)
            };
            let proposed = (proposal, area);
            if best.as_ref().is_none_or(|old| key(&proposed) < key(old)) {
                best = Some(proposed);
            }
        }
    }
    Ok(best.map(|value| value.0))
}

fn protected_openings_clear(
    added: &PolygonSet,
    section: &p::LayerSection,
    features: &d::FeatureSet,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<bool> {
    let q = Quantizer::new(&policy.accuracy)?;
    let role = match section.object.role {
        m::ObjectRole::FinishedModel => d::ObjectRole::FinishedModel,
        m::ObjectRole::SacrificialPin => d::ObjectRole::SacrificialPin,
    };
    for feature in features.features.iter().filter(|f| f.object_id == section.object.id) {
        b.charge(0, 1)?;
        if !matches!(&feature.rule, d::CoverageRule::Empty { forbidden_roles }
            if forbidden_roles.contains(&role))
            || q.mm(section.slab.top) <= feature.bounds.min.0[2]
            || q.mm(section.slab.bottom) >= feature.bounds.max.0[2]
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
            &policy.accuracy,
            b,
        )?;
        if !added.boolean(&opening, BooleanOp::Intersection, &policy.accuracy, b)?
            .polygons.regions.is_empty()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// An explicit alternative built from real missing bottom regions. It does
/// not change the ordinary producer or make the result selection eligible.
pub fn generate_bottom_reinforcement_profiled(
    frozen: &m::FrozenPlan,
    section_policy: p::SectionPolicy,
    input: LayerInput<'_>,
    wall_policy: &walls::WallPolicy,
    target: &PolygonSet,
    features: &d::FeatureSet,
    policy: &FillPolicy,
    base: &FillResult,
    b: &mut WorkBudget,
) -> p::Result<BottomReinforcement> {
    b.temporary(|b| {
        if base.kind != FillKind::Bottom || base.policy != *policy || policy.axis != Axis::X
            || base.general_solid.as_ref().is_none_or(|a| !a.material_allocation_resolved)
            || base.paths.is_empty() || base.unfilled.regions.is_empty()
        {
            return Err(p::error("reinforcement_scope", "A resolved ordinary X bottom fill with actual residual is required"));
        }
        let source = p::section_plan_source_with_policy(
            frozen, &policy.accuracy, section_policy, b,
        )?;
        let mut matching = source.sections().objects.iter().flatten().filter(|s|
            s.object.id == input.section.object.id && s.slab.index == input.section.slab.index);
        let original = matching.next().ok_or_else(|| {
            p::error("stale_source", "Bottom section is absent from the frozen source")
        })?;
        if matching.next().is_some() || hash(original, b)? != hash(input.section, b)? {
            return Err(p::error("stale_source", "Bottom section differs from the frozen source"));
        }
        let verified_walls = walls::generate_layer_walls(
            original, features, wall_policy, b,
        ).map_err(failure)?;
        if hash(&verified_walls, b)? != hash(input.walls, b)? {
            return Err(p::error("stale_source", "Bottom walls differ from source-generated walls"));
        }
        let replay = sparse::fill_region_from_source(
            &source, input, target, FillKind::Bottom, features, policy, b,
        )?;
        let base_fill_sha256 = hash(base, b)?;
        if hash(&replay, b)? != base_fill_sha256 {
            return Err(p::error("stale_source", "Bottom fill differs from source replay"));
        }
        let accounting = base.general_solid.as_ref().unwrap();
        if !matches!(&accounting.center_rule, CenterRule::DirectTargetInset) {
            return Err(p::error("reinforcement_scope", "Bottom reinforcement requires the verified direct-inset centre"));
        }
        let used_overlap = (policy.wall_overlap_mm - policy.accuracy.max_boundary_error_mm
            - policy.overlap_check_step_mm).max(0.);
        let mut topology = Vec::new();
        let allowance = domain::overlap_allowance(
            target, input, used_overlap, policy, &mut topology, b,
        )?;
        if hash(&allowance, b)? != accounting.allowance_sha256 {
            return Err(p::error("stale_source", "Bottom overlap allowance differs from replay"));
        }
        let center = domain::domain(
            target, &allowance, accounting.center_inset_mm, &accounting.center_rule,
            0., &policy.accuracy, &mut topology, b,
        )?;
        if hash(&center, b)? != accounting.center_domain_sha256 {
            return Err(p::error("stale_source", "Bottom centre differs from replay"));
        }
        let missing = target.boolean(&base.coverage, BooleanOp::Difference,
            &policy.accuracy, b)?.polygons;
        if missing != base.unfilled {
            return Err(p::error("stale_source", "Bottom residual differs from actual base sweep"));
        }
        let q = Quantizer::new(&policy.accuracy)?;
        let height = q.mm(input.section.slab.top - input.section.slab.bottom);
        let bead = d::DesiredBead {
            width_mm: policy.width_mm,
            height_mm: height,
            cross_section: d::CrossSection::RoundedRectangle,
        };
        let area = d::bead_area(&bead).map_err(|e| p::error(&e.code, e.message))?;
        let mut paths = Vec::new();
        for index in 0..missing.regions.len() {
            b.charge(0, 1)?;
            let span = b.temporary(|b| {
                let pocket = missing.select_region(index, &policy.accuracy, b)?;
                let selected = candidate(&pocket, &center, &allowance, height, policy, b)?;
                Ok((selected, 0))
            })?;
            let Some(span) = span else { continue };
            let xy = span.map(|pt| [q.mm(pt.x), q.mm(pt.y)]);
            let length = (xy[1][0] - xy[0][0]).hypot(xy[1][1] - xy[0][1]);
            let volume = length * area;
            if !length.is_finite() || length <= 0. || !volume.is_finite() || volume <= 0. {
                return Err(p::error("reinforcement_geometry", "Emitted reinforcement has no positive line volume"));
            }
            reserve::<d::PointMm>(2, b)?;
            let points = vec![
                d::PointMm([xy[0][0], xy[0][1], q.mm(input.section.slab.top)]),
                d::PointMm([xy[1][0], xy[1][1], q.mm(input.section.slab.top)]),
            ];
            b.charge(
                ("fill-reinforcement:".len() + base_fill_sha256.len() + 20
                    + "layer:".len() + 20
                    + input.section.object.id.len()
                    + input.section.object.material_id.len()) as u64,
                4,
            )?;
            let id = format!("fill-reinforcement:{}:{}", base_fill_sha256, index);
            let members = memberships(&points, &input.section.object.id, features, b)?;
            grow(&mut paths, b)?;
            paths.push(d::NativePath {
                id,
                object_id: input.section.object.id.clone(),
                material_id: input.section.object.material_id.clone(),
                tool: policy.tool,
                role: match input.section.object.role {
                    m::ObjectRole::FinishedModel => d::ExtrusionRole::Model,
                    m::ObjectRole::SacrificialPin => d::ExtrusionRole::Support,
                },
                stratum: d::Stratum {
                    id: format!("layer:{}", input.section.slab.index),
                    top_z_mm: q.mm(input.section.slab.top),
                    height_mm: height,
                },
                points,
                bead: bead.clone(),
                desired_volume_mm3: volume,
                memberships: members,
            });
        }
        if paths.is_empty() {
            return Err(p::error("reinforcement_no_candidate", "No full residual pocket admits a nominal-width source-clipped bottom path"));
        }
        let original_arc = base.sweep_construction.as_ref().ok_or_else(|| {
            p::error("stale_source", "Bottom base has no actual sweep construction")
        })?.arc_tolerance_mm;
        let (added_coverage, _) = sweep_fill_paths_with_arc(
            &paths, base.centerline_error_bound_mm, policy, Some(original_arc),
            &mut topology, b,
        )?;
        b.metadata(&base.paths)?;
        reserve::<d::NativePath>(base.paths.len() + paths.len(), b)?;
        let mut all_paths = Vec::with_capacity(base.paths.len() + paths.len());
        all_paths.extend(base.paths.iter().cloned());
        all_paths.extend(paths.iter().cloned());
        let (combined_coverage, _) = sweep_fill_paths_with_arc(
            &all_paths, base.centerline_error_bound_mm, policy, Some(original_arc),
            &mut topology, b,
        )?;
        let remaining_unfilled = target.boolean(&combined_coverage, BooleanOp::Difference,
            &policy.accuracy, b)?.polygons;
        if !domain::subset(&remaining_unfilled, &base.unfilled, b)?
            || domain::subset(&base.unfilled, &remaining_unfilled, b)?
        {
            return Err(p::error("reinforcement_no_gain", "Added bottom material did not strictly reduce the actual residual without new loss"));
        }
        for coverage in [&added_coverage, &combined_coverage] {
            if !coverage.boolean(&allowance, BooleanOp::Difference, &policy.accuracy, b)?
                .polygons.regions.is_empty()
            {
                return Err(p::error("reinforcement_outside_source", "Actual added bottom sweep exceeds the unchanged source/wall allowance"));
            }
        }
        let outside_target = combined_coverage.boolean(target, BooleanOp::Difference,
            &policy.accuracy, b)?.polygons;
        if !outside_target.regions.is_empty()
            && domain::measure_overlap(&outside_target, target, policy, b)?
                .maximum_distance_upper_bound_mm > policy.wall_overlap_mm
        {
            return Err(p::error("reinforcement_overlap", "Actual combined sweep exceeds the original overlap limit"));
        }
        if !protected_openings_clear(&added_coverage, input.section, features, policy, b)? {
            return Err(p::error("reinforcement_protected", "Added bottom sweep intersects a source-bound protected opening"));
        }
        let nominal_overlap_with_base_mm2 = added_coverage.boolean(
            &base.coverage, BooleanOp::Intersection, &policy.accuracy, b,
        )?.polygons.area_mm2(&policy.accuracy)?;
        let baseline_desired_volume_mm3 = base.volumes.desired_mm3.ok_or_else(|| {
            p::error("stale_source", "Bottom base lacks line-based desired volume")
        })?;
        let added_desired_volume_mm3: f64 = paths.iter().map(|p| p.desired_volume_mm3).sum();
        let total_desired_volume_mm3 = baseline_desired_volume_mm3 + added_desired_volume_mm3;
        if !baseline_desired_volume_mm3.is_finite() || baseline_desired_volume_mm3 <= 0.
            || !added_desired_volume_mm3.is_finite() || added_desired_volume_mm3 <= 0.
            || !total_desired_volume_mm3.is_finite()
            || total_desired_volume_mm3 <= baseline_desired_volume_mm3
        {
            return Err(p::error("reinforcement_volume", "Explicit extra line material is not positive and finite"));
        }
        b.charge(64, 1)?;
        b.metadata(&(
            &source.sections().request_sha256,
            &source.sections().candidate_sha256,
            &base.source_sha256,
            &base.section_sha256,
            &base.wall_input_sha256,
            &base.path_geometry_sha256,
        ))?;
        let result = BottomReinforcement {
            schema: "3dp/native-bottom-reinforcement/1",
            implementation_sha256: implementation_identity(),
            request_sha256: source.sections().request_sha256.clone(),
            candidate_sha256: source.sections().candidate_sha256.clone(),
            source_sha256: base.source_sha256.clone(),
            section_sha256: base.section_sha256.clone(),
            wall_input_sha256: base.wall_input_sha256.clone(),
            target_sha256: hash(target, b)?,
            base_fill_sha256,
            base_path_geometry_sha256: base.path_geometry_sha256.clone(),
            paths,
            added_coverage,
            combined_coverage,
            remaining_unfilled,
            nominal_overlap_with_base_mm2,
            baseline_desired_volume_mm3,
            added_desired_volume_mm3,
            total_desired_volume_mm3,
            selection_eligible: false,
        };
        let retained = result.retained_bytes()?;
        Ok((result, retained))
    })
}
