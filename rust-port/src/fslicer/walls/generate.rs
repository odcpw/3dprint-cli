use super::*;
use crate::{
    manufacturing as m,
    planar::{BooleanOp, PolygonSet, Quantizer, WorkBudget},
};
use std::io::Read;

// Move the already charged backend normalization records into the public wall
// product; account for the map node/key before allocating either. No cloning
// or loss of the original generated walk occurs at the stage boundary.
fn retain_topology(
    records: &mut BTreeMap<String, p::GeneratedTopology>,
    stage: &str,
    topology: p::GeneratedTopology,
    budget: &mut WorkBudget,
) -> WallResult<()> {
    budget.charge(512 + stage.len() as u64, 1)?;
    if records.contains_key(stage) {
        return Err(error("stage_identity", "Duplicate wall geometry stage"));
    }
    records.insert(stage.to_owned(), topology);
    Ok(())
}

// Initial native fixed-width scope resolves the declared generic line width,
// not donor-specific first/inner width overrides. Other profile formats require
// an explicit adapter instead of guessed aliases or a width/nozzle ratio.
fn width_profile_matches(
    source: &m::FrozenPlan,
    policy: &WallPolicy,
    budget: &mut WorkBudget,
) -> WallResult<bool> {
    let read =
        |identity: &m::ProfileIdentity, budget: &mut WorkBudget| -> WallResult<serde_json::Value> {
            let file = crate::native_slice::resolver::open(&identity.profile.path)
                .map_err(|e| error("profile_input", e.to_string()))?;
            let meta = file
                .metadata()
                .map_err(|e| error("profile_input", e.to_string()))?;
            if !meta.is_file() || meta.len() > 1024 * 1024 {
                return Err(error(
                    "resource_budget",
                    "Width profile must be a regular JSON file no larger than 1 MiB",
                ));
            }
            budget.charge(meta.len().saturating_mul(16), meta.len())?;
            let mut bytes = Vec::new();
            file.take(meta.len() + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| error("profile_input", e.to_string()))?;
            if crate::evidence::digest_bytes(&bytes) != identity.profile.sha256 {
                return Err(error(
                    "profile_changed",
                    "Width/nozzle profile bytes changed",
                ));
            }
            serde_json::from_slice(&bytes).map_err(|e| error("profile_format", e.to_string()))
        };
    let scalar = |v: &serde_json::Value| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
            .filter(|v| v.is_finite() && *v > 0.)
    };
    let request = source.request().declaration();
    let machine = read(&request.machine, budget)?;
    let process = read(&request.process, budget)?;
    Ok(machine
        .get("nozzle_diameter")
        .and_then(|v| v.get(policy.tool as usize))
        .and_then(scalar)
        == Some(policy.nozzle_diameter_mm)
        && process.get("line_width").and_then(scalar) == Some(policy.width_mm))
}

fn validate_policy(policy: &WallPolicy) -> WallResult<()> {
    Quantizer::new(&policy.accuracy)?;
    if [
        policy.width_mm,
        policy.nozzle_diameter_mm,
        policy.spacing_mm,
        policy.arc_tolerance_mm,
        policy.max_boundary_deviation_mm,
        policy.boundary_sample_step_mm,
    ]
    .iter()
    .any(|v| !v.is_finite() || *v <= 0.)
        || policy.count == 0
        || policy.count > 256
        || policy.spacing_mm > policy.width_mm
        || policy.arc_tolerance_mm >= policy.width_mm / 2.
        || policy.arc_tolerance_mm < policy.accuracy.quantum_mm
        || policy.max_boundary_deviation_mm < policy.accuracy.max_boundary_error_mm
    {
        return Err(error(
            "invalid_policy",
            "Finite positive dimensions, count 1..256, spacing <= width and resolved sweep accuracy required",
        ));
    }
    Ok(())
}
fn issue(
    section: &p::LayerSection,
    code: &str,
    message: impl Into<String>,
    point: Option<[f64; 2]>,
    features: Vec<String>,
) -> LocatedIssue {
    LocatedIssue {
        code: code.into(),
        object_id: section.object.id.clone(),
        layer: section.slab.index,
        feature_ids: features,
        point_mm: point,
        message: message.into(),
    }
}
fn empty(policy: &WallPolicy) -> PolygonSet {
    PolygonSet {
        regions: vec![],
        quantum_mm: policy.accuracy.quantum_mm,
        boundary_error_bound_mm: 0.,
        generated_hole_contacts: vec![],
    }
}
fn stage<T>(result: p::Result<T>, name: &str, section: &p::LayerSection) -> WallResult<T> {
    result.map_err(|e| {
        error(
            &e.code,
            format!(
                "{name}, object {}, layer {}: {}",
                section.object.id, section.slab.index, e.message
            ),
        )
    })
}

/// Evaluate explicit process/nozzle choices against the unchanged source.
/// A returned geometry alternative does not qualify a changed nozzle/process.
pub fn generate_layer_alternatives(
    section: &p::LayerSection,
    features: &d::FeatureSet,
    choices: &[WallPolicy],
    budget: &mut WorkBudget,
) -> WallResult<Vec<WallAlternative>> {
    if choices.is_empty() || choices.len() > 16 {
        return Err(error(
            "candidate_budget",
            "Choose between 1 and 16 explicit wall alternatives",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for choice in choices {
        if !seen.insert(digest(choice)?) {
            return Err(error(
                "duplicate_candidate",
                "Duplicate wall policy choices are not distinct alternatives",
            ));
        }
    }
    budget.charge(choices.len() as u64 * 1024, choices.len() as u64)?;
    Ok(choices
        .iter()
        .map(|policy| WallAlternative {
            policy: policy.clone(),
            outcome: generate_layer_walls(section, features, policy, budget),
        })
        .collect())
}

// The same plate-box predicate used by FS02 is recomputed there during
// DepositionPlan validation. Membership is not guessed from nearby source faces.
fn memberships(
    points: &[d::PointMm],
    object: &str,
    features: &d::FeatureSet,
    budget: &mut WorkBudget,
) -> WallResult<Vec<Vec<d::FeatureMembership>>> {
    let mut result = Vec::new();
    for edge in points.windows(2) {
        let mut members = Vec::new();
        for feature in features.features.iter().filter(|f| f.object_id == object) {
            budget.charge(96, 1)?;
            let mut lo = 0f64;
            let mut hi = 1f64;
            for k in 0..3 {
                let delta = edge[1].0[k] - edge[0].0[k];
                if delta == 0. {
                    if edge[0].0[k] < feature.bounds.min.0[k]
                        || edge[0].0[k] > feature.bounds.max.0[k]
                    {
                        hi = -1.;
                        break;
                    }
                } else {
                    let x = (feature.bounds.min.0[k] - edge[0].0[k]) / delta;
                    let y = (feature.bounds.max.0[k] - edge[0].0[k]) / delta;
                    lo = lo.max(x.min(y));
                    hi = hi.min(x.max(y));
                }
            }
            if hi > lo {
                members.push(d::FeatureMembership {
                    feature_id: feature.id.clone(),
                    start_fraction: lo,
                    end_fraction: hi,
                });
            }
        }
        result.push(members);
    }
    Ok(result)
}

/// Geometry-stage function, intentionally not a print eligibility result. The
/// full-plan entrypoint derives selectors and validates resolved profile slabs.
pub fn generate_layer_walls(
    section: &p::LayerSection,
    features: &d::FeatureSet,
    policy: &WallPolicy,
    budget: &mut WorkBudget,
) -> WallResult<LayerWalls> {
    validate_policy(policy)?;
    let q = Quantizer::new(&policy.accuracy)?;
    if section.implementation != p::implementation_identity()
        || section.polygons.quantum_mm != policy.accuracy.quantum_mm
        || section.slab.bottom >= section.slab.section
        || section.slab.section >= section.slab.top
        || !section.numerical_error_bound_mm.is_finite()
        || section.numerical_error_bound_mm > policy.accuracy.max_boundary_error_mm
    {
        return Err(error(
            "section_identity",
            "Section implementation, units, slab or numerical policy differs",
        ));
    }
    for feature in &features.features {
        if feature.object_id == section.object.id
            && (feature.geometry_sha256 != section.object.geometry.artifact.sha256
                || (0..3).any(|k| {
                    !feature.bounds.min.0[k].is_finite()
                        || !feature.bounds.max.0[k].is_finite()
                        || feature.bounds.min.0[k] > feature.bounds.max.0[k]
                }))
        {
            return Err(error(
                "feature_identity",
                "Feature selector has stale geometry or invalid bounds",
            ));
        }
    }
    let height = q.mm(section.slab.top - section.slab.bottom);
    if policy.width_mm < height {
        return Err(error(
            "invalid_bead",
            "Rounded supported bead requires width at least the actual slab height",
        ));
    }
    // The attributed source segments are borrowed. Only two polygon copies and
    // the small identity/slab values below survive; the canonical hash's JSON
    // allocation is scoped separately instead of reserving the entire section
    // for the rest of wall generation.
    let section_sha256 = scoped_digest(section, budget)?;
    let policy_sha256 = scoped_digest(policy, budget)?;
    let polygon_copy_bytes = section
        .polygons
        .retained_bytes()?
        .checked_mul(2)
        .ok_or_else(|| error("resource_budget", "Wall source-copy reservation overflow"))?;
    budget.charge(polygon_copy_bytes, 1)?;
    budget.metadata(&(&section.object, &section.slab, &section.inherited_features))?;
    budget.charge(1024, 1)?;
    let mut domain = section.polygons.clone();
    domain.boundary_error_bound_mm = domain
        .boundary_error_bound_mm
        .max(section.numerical_error_bound_mm);
    // Validate the public product without an unnecessary Boolean operation.
    // Its exact coordinates and accumulated source error stay unchanged.
    stage(
        domain.validate_source(&policy.accuracy, budget),
        "source validation",
        section,
    )?;
    let mut result = LayerWalls {
        policy_sha256,
        object_id: section.object.id.clone(),
        source_sha256: section.object.geometry.artifact.sha256.clone(),
        section_sha256,
        slab: section.slab.clone(),
        paths: BTreeMap::new(),
        wall_levels: BTreeMap::new(),
        dependencies: vec![],
        path_order: vec![],
        coverage: empty(policy),
        sweep_topology: SweepTopology::default(),
        generated_topology: BTreeMap::new(),
        residual_interior: domain.clone(),
        excess: empty(policy),
        unresolved_geometry: empty(policy),
        residual_core_margin_mm: 0.,
        boundary: None,
        excess_region: None,
        numerical_error_bound_mm: domain.boundary_error_bound_mm,
        opening_clearance_guard_mm: 0.,
        source_tessellation_error_mm: section.source_tessellation_error_mm,
        desired_volume_mm3: 0.,
        nominal_tiling_pitch_mm: policy.width_mm - height * (1. - std::f64::consts::PI / 4.),
        unresolved: vec![],
        scope: "fixed_width_wall_geometry; foundation, fill, process scheduling and physical shape unresolved",
    };
    if domain.regions.is_empty() {
        // Empty upper pin strata remain real source-bound stack entries. Use
        // the same residual operation as occupied strata so downstream exact
        // replay compares both geometry and accumulated numerical evidence.
        let residual = stage(
            domain.boolean(
                &result.coverage,
                BooleanOp::Difference,
                &policy.accuracy,
                budget,
            ),
            "empty residual difference",
            section,
        )?;
        retain_topology(
            &mut result.generated_topology,
            "residual_difference",
            residual.generated_topology,
            budget,
        )?;
        result.residual_interior = residual.polygons;
        result.numerical_error_bound_mm = result.residual_interior.boundary_error_bound_mm;
        return Ok(result);
    }
    if policy.count > 1 && policy.spacing_mm < result.nominal_tiling_pitch_mm {
        result.unresolved.push(issue(section, "overlapping_bead_pitch",
            format!("Spacing {} mm is below rounded-bead area/height pitch {} mm for this slab. Summed intended extrusion is retained; this overlapping choice needs a separately qualified deposition policy.", policy.spacing_mm, result.nominal_tiling_pitch_mm),
            None, section.inherited_features.iter().map(|f| f.id.clone()).collect()));
    }
    if policy.width_mm < policy.nozzle_diameter_mm {
        result.unresolved.push(issue(section,"width_below_nozzle_unqualified",
            "This sub-nozzle width is geometry-only. No bound process declaration qualifies it; choose an explicit process/nozzle candidate without thickening the source.",None,
            section.inherited_features.iter().map(|f|f.id.clone()).collect()));
    }
    let mut levels = Vec::new();
    let mut error_bound = domain.boundary_error_bound_mm;
    // Authored source holes are empty regions even when no separate Empty
    // feature was declared. A tangent bead can otherwise round into their
    // open area while still passing the coarser boundary-distance allowance.
    budget.charge(0, domain.regions.len() as u64)?;
    let guarded = domain.regions.iter().any(|r| !r.holes.is_empty())
        || features.features.iter().any(|f| {
            matches!(f.rule, d::CoverageRule::Empty { .. })
                && q.mm(section.slab.top) > f.bounds.min.0[2]
                && q.mm(section.slab.bottom) < f.bounds.max.0[2]
        });
    // Tangent nominal footprints have no clearance witness under FS02's closed
    // conservative envelope. Reserve the already declared construction error
    // plus one checked tick; keep the movement explicit and budgeted.
    if guarded {
        if matches!(policy.join, p::OffsetJoin::Square) {
            result.unresolved.push(issue(section, "unsupported_square_opening",
                "Square joins around a source hole or active empty selector are geometry-only: the FS02 conservative square envelope cannot qualify their round-capsule corner clearance. Use the supported miter choice or a separately verified envelope implementation.",
                None, features.features.iter().filter(|f| matches!(f.rule, d::CoverageRule::Empty { .. })).map(|f| f.id.clone()).collect()));
        }
        let guard = (2. * domain.boundary_error_bound_mm / policy.accuracy.quantum_mm).ceil()
            * policy.accuracy.quantum_mm
            + policy.accuracy.quantum_mm;
        if guard + domain.boundary_error_bound_mm > policy.accuracy.max_boundary_error_mm {
            return Err(error(
                "numeric_uncertainty",
                "Protected-opening clearance guard exceeds the numerical policy",
            ));
        }
        result.opening_clearance_guard_mm = guard;
    }
    for level in 0..policy.count {
        let distance = policy.width_mm / 2.
            + level as f64 * policy.spacing_mm
            + result.opening_clearance_guard_mm;
        let inset = stage(
            domain.offset(-distance, policy.join, &policy.accuracy, budget),
            &format!("centerline offset {level}"),
            section,
        )?;
        if level == 0
            && (!inset.split_input_components.is_empty()
                || !inset.vanished_input_components.is_empty())
        {
            result.unresolved.push(issue(section,"first_wall_topology_loss",
                format!("First centerline split components {:?} and removed components {:?}; the residual geometry remains available.",inset.split_input_components,inset.vanished_input_components),
                None,section.inherited_features.iter().map(|f|f.id.clone()).collect()));
        }
        // The guard is a deliberate displacement already present in the
        // emitted centerline coordinates. The sweep inherits uncertainty in
        // those coordinates, not their distance from the unguarded wall.
        // Source-to-wall deviation is measured from the actual paths below.
        error_bound = error_bound.max(inset.boundary_error_bound_mm);
        let mut ids = Vec::new();
        for (ring_index, ring) in inset.polygons.rings().enumerate() {
            budget.charge(ring.points.len() as u64 * 256, ring.points.len() as u64)?;
            let mut points: Vec<_> = ring
                .points
                .iter()
                .map(|p| d::PointMm([q.mm(p.x), q.mm(p.y), q.mm(section.slab.top)]))
                .collect();
            points.push(points[0]);
            let id = format!(
                "wall:{}:{}:{}:{}",
                section.object.id, section.slab.index, level, ring_index
            );
            let length = points
                .windows(2)
                .map(|p| (p[1].0[0] - p[0].0[0]).hypot(p[1].0[1] - p[0].0[1]))
                .sum::<f64>();
            let volume = length
                * (height * (policy.width_mm - height)
                    + std::f64::consts::PI * height * height / 4.);
            budget.metadata(&(&section.object.id, &section.object.material_id))?;
            let path = d::NativePath {
                id: id.clone(),
                object_id: section.object.id.clone(),
                material_id: section.object.material_id.clone(),
                tool: policy.tool,
                role: match section.object.role {
                    m::ObjectRole::FinishedModel => d::ExtrusionRole::Model,
                    m::ObjectRole::SacrificialPin => d::ExtrusionRole::Support,
                },
                stratum: d::Stratum {
                    id: format!("layer:{}", section.slab.index),
                    top_z_mm: q.mm(section.slab.top),
                    height_mm: height,
                },
                memberships: memberships(&points, &section.object.id, features, budget)?,
                points,
                bead: d::DesiredBead {
                    width_mm: policy.width_mm,
                    height_mm: height,
                    cross_section: d::CrossSection::RoundedRectangle,
                },
                desired_volume_mm3: volume,
            };
            result.desired_volume_mm3 += volume;
            // One full conservative BTree node and owned key per level entry.
            budget.charge(
                (11 * std::mem::size_of::<(String, u32)>() + 16 * std::mem::size_of::<usize>())
                    as u64
                    + id.len() as u64,
                1,
            )?;
            result.wall_levels.insert(id.clone(), level);
            result.paths.insert(id.clone(), path);
            ids.push(id);
        }
        retain_topology(
            &mut result.generated_topology,
            &format!("centerline_offset:{level}"),
            inset.generated_topology,
            budget,
        )?;
        levels.push(ids);
    }
    if policy.order == WallOrder::InnerFirst {
        levels.reverse();
    }
    // A deterministic chain is a compact sufficient constraint, not a claimed
    // travel optimizer. FS07 can preserve it while adding all movement/state.
    result.path_order = levels.into_iter().flatten().collect();
    for edge in result.path_order.windows(2) {
        result.dependencies.push(d::Dependency {
            before: edge[0].clone(),
            after: edge[1].clone(),
            reason: "declared fixed wall ordering".into(),
        });
    }
    if result.paths.is_empty() {
        // A nonempty source may have no fixed-width centerline. Keep its full
        // residual, but construct the exact difference consumed by FS06: a
        // source clone omits the Boolean's numerical/topology evidence.
        let residual = stage(
            domain.boolean(
                &result.coverage,
                BooleanOp::Difference,
                &policy.accuracy,
                budget,
            ),
            "zero-path residual difference",
            section,
        )?;
        retain_topology(
            &mut result.generated_topology,
            "residual_difference",
            residual.generated_topology,
            budget,
        )?;
        result.residual_interior = residual.polygons;
        result.numerical_error_bound_mm =
            error_bound.max(result.residual_interior.boundary_error_bound_mm);
        result.unresolved_geometry = domain;
        result.unresolved.push(issue(section,"width_does_not_fit","No closed fixed-width centerline survives. Select a smaller qualified nozzle/width or a separate variable-width candidate; source geometry was retained.",None,section.inherited_features.iter().map(|f|f.id.clone()).collect()));
        return Ok(result);
    }
    let paths: Vec<_> = result.paths.values().cloned().collect();
    let (coverage, topology) = super::coverage::sweep(&paths, policy, error_bound, budget)
        .map_err(|e| {
            error(
                &e.code,
                format!(
                    "wall sweep, object {}, layer {}: {}",
                    section.object.id, section.slab.index, e.message
                ),
            )
        })?;
    result.coverage = coverage;
    result.sweep_topology = topology;
    let residual = stage(
        domain.boolean(
            &result.coverage,
            BooleanOp::Difference,
            &policy.accuracy,
            budget,
        ),
        "residual difference",
        section,
    )?;
    retain_topology(
        &mut result.generated_topology,
        "residual_difference",
        residual.generated_topology,
        budget,
    )?;
    result.residual_interior = residual.polygons;
    let excess = stage(
        result
            .coverage
            .boolean(&domain, BooleanOp::Difference, &policy.accuracy, budget),
        "excess difference",
        section,
    )?;
    retain_topology(
        &mut result.generated_topology,
        "excess_difference",
        excess.generated_topology,
        budget,
    )?;
    result.excess = excess.polygons;
    result.residual_core_margin_mm = result
        .coverage
        .boundary_error_bound_mm
        .max(domain.boundary_error_bound_mm);
    let core_depth = policy.width_mm + (policy.count - 1) as f64 * policy.spacing_mm
        - result.residual_core_margin_mm;
    if core_depth <= 0. {
        return Err(error(
            "numeric_uncertainty",
            "The wall band cannot be distinguished from its numerical transition",
        ));
    }
    let core = stage(
        domain.offset(-core_depth, policy.join, &policy.accuracy, budget),
        "residual core offset",
        section,
    )?;
    retain_topology(
        &mut result.generated_topology,
        "residual_core_offset",
        core.generated_topology,
        budget,
    )?;
    let core = core.polygons;
    let gap = stage(
        result
            .residual_interior
            .boolean(&core, BooleanOp::Difference, &policy.accuracy, budget),
        "wall gap difference",
        section,
    )?;
    retain_topology(
        &mut result.generated_topology,
        "wall_gap_difference",
        gap.generated_topology,
        budget,
    )?;
    result.unresolved_geometry = gap.polygons;
    result.numerical_error_bound_mm = result
        .coverage
        .boundary_error_bound_mm
        .max(result.residual_interior.boundary_error_bound_mm)
        .max(result.excess.boundary_error_bound_mm)
        .max(result.unresolved_geometry.boundary_error_bound_mm);
    let boundary = super::measure_boundary(
        &domain,
        &paths,
        policy.boundary_sample_step_mm,
        result.numerical_error_bound_mm,
        budget,
    )?;
    if boundary.maximum_deficit_upper_bound_mm > policy.max_boundary_deviation_mm {
        result.unresolved.push(issue(section,"boundary_undercoverage",format!("Certified boundary deficit bound {} mm exceeds declared {} mm; rounded corners and lost ribs remain located.",boundary.maximum_deficit_upper_bound_mm,policy.max_boundary_deviation_mm),boundary.worst.as_ref().map(|w|w.point_mm),section.inherited_features.iter().map(|f|f.id.clone()).collect()));
    }
    result.boundary = Some(boundary);
    let excess_boundary = super::coverage::measure_excess(
        &result.excess,
        &domain,
        policy.boundary_sample_step_mm,
        result.numerical_error_bound_mm,
        policy.max_boundary_deviation_mm,
        budget,
    )?;
    if excess_boundary.maximum_distance_upper_bound_mm > policy.max_boundary_deviation_mm {
        result.unresolved.push(issue(
            section,
            "boundary_overcoverage",
            format!(
                "Swept material exceeds source by at most {} mm, beyond the declared {} mm bound",
                excess_boundary.maximum_distance_upper_bound_mm, policy.max_boundary_deviation_mm
            ),
            excess_boundary.worst_point_mm,
            section
                .inherited_features
                .iter()
                .map(|f| f.id.clone())
                .collect(),
        ));
    }
    result.excess_region = Some(excess_boundary);
    // Inspect explicit empty selectors using swept polygons, not centerline labels.
    for feature in &features.features {
        let role = match section.object.role {
            m::ObjectRole::FinishedModel => d::ObjectRole::FinishedModel,
            m::ObjectRole::SacrificialPin => d::ObjectRole::SacrificialPin,
        };
        if !matches!(&feature.rule, d::CoverageRule::Empty { forbidden_roles } if forbidden_roles.contains(&role))
            || q.mm(section.slab.top) <= feature.bounds.min.0[2]
            || q.mm(section.slab.bottom) >= feature.bounds.max.0[2]
        {
            continue;
        }
        let b = &feature.bounds;
        let ring = p::Ring {
            points: vec![
                q.point([b.min.0[0], b.min.0[1]])?,
                q.point([b.max.0[0], b.min.0[1]])?,
                q.point([b.max.0[0], b.max.0[1]])?,
                q.point([b.min.0[0], b.max.0[1]])?,
            ],
        };
        let opening = PolygonSet::from_rings(vec![ring], &policy.accuracy, budget)?;
        let collision =
            result
                .coverage
                .boolean(&opening, BooleanOp::Intersection, &policy.accuracy, budget)?;
        retain_topology(
            &mut result.generated_topology,
            &format!("protected_opening:{}", feature.id),
            collision.generated_topology,
            budget,
        )?;
        result.numerical_error_bound_mm = result
            .numerical_error_bound_mm
            .max(collision.boundary_error_bound_mm);
        if !collision.polygons.regions.is_empty() {
            result.unresolved.push(issue(
                section,
                "protected_opening_obstructed",
                "Swept fixed-width material intersects the declared empty region",
                Some([b.min.0[0], b.min.0[1]]),
                vec![feature.id.clone()],
            ));
        }
    }
    Ok(result)
}

pub fn generate_walls(
    source: &m::FrozenPlan,
    sections: &p::SectionedPlan,
    policy: &WallPolicy,
    limits: &d::Limits,
    budget: &mut WorkBudget,
) -> WallResult<WallPlan> {
    validate_policy(policy)?;
    if sections.layer_policy.is_none() || source.request().declaration().layer_policy.is_none() {
        return Err(error(
            "unqualified_layers",
            "Uniform geometry sampling is not profile-resolved executable layer intent",
        ));
    }
    if sections.request_sha256 != source.request_sha256()
        || sections.candidate_sha256 != source.candidate_sha256()
        || sections.accuracy != policy.accuracy
        || sections.implementation != p::implementation_identity()
    {
        return Err(error(
            "section_identity",
            "Sections do not bind this exact request/candidate/numeric implementation",
        ));
    }
    // The enclosing orientation sweep holds one aggregate source-read scope.
    // Recheck this exact source in a charged parser arena when that scope is
    // active; the ordinary wall route keeps its existing verification path.
    let (_, features) = if m::validation_reads::is_active() {
        d::manufacturing_bindings_with_budget(source, limits, budget)?
    } else {
        d::manufacturing_bindings(source, limits)?
    };
    let profile_matches = width_profile_matches(source, policy, budget)?;
    // The sections are the caller's product of this same operation; their
    // digest binds the wall plan to them. The mesh is not sectioned again.
    let section_sha256 = scoped_digest(sections, budget)?;
    let mut layers = Vec::new();
    let mut paths = BTreeMap::new();
    let mut dependencies = Vec::new();
    let mut unresolved = Vec::new();
    for object in &sections.objects {
        for section in object {
            let layer = generate_layer_walls(section, &features, policy, budget)?;
            budget.metadata(&layer)?;
            paths.extend(layer.paths.clone());
            dependencies.extend(layer.dependencies.clone());
            unresolved.extend(layer.unresolved.clone());
            layers.push(layer);
        }
    }
    if !profile_matches {
        unresolved.push(LocatedIssue{code:"width_profile_mismatch".into(),object_id:String::new(),layer:0,feature_ids:vec![],point_mm:None,
            message:"Selected nozzle/width does not match the bound machine nozzle_diameter[tool] and process line_width. Retained paths are geometry-only; supply a separately bound process/nozzle candidate.".into()});
    } else {
        // Explicit profile declaration is the scope evidence for this particular
        // sub-nozzle choice, never a universal physical feasibility assertion.
        unresolved.retain(|i| i.code != "width_below_nozzle_unqualified");
        for layer in &mut layers {
            layer
                .unresolved
                .retain(|i| i.code != "width_below_nozzle_unqualified");
        }
    }
    // A partial geometry result must never escape as ordinary schedulable
    // intent. Every current issue is blocking; retain its layers and volumes.
    let deposition = if !unresolved.is_empty() {
        None
    } else {
        // A sweep already owns the source-read allowance and caller budget.
        // Keep the complete plan recheck and issue reporting, but run its FS01
        // parser in that allowance instead of opening a naked nested read.
        let generated = if m::validation_reads::is_active() {
            d::DepositionPlan::new_with_budget(source, paths, dependencies, limits, budget)
        } else {
            d::DepositionPlan::new(source, paths, dependencies, limits)
        };
        match generated {
            Ok(p) => Some(p),
            Err(e) => {
                unresolved.push(LocatedIssue {
                    code: e.code,
                    object_id: String::new(),
                    layer: 0,
                    feature_ids: vec![],
                    point_mm: None,
                    message: e.message,
                });
                None
            }
        }
    };
    Ok(WallPlan {
        schema: "3dp/native-walls/1",
        section_sha256,
        policy: policy.clone(),
        deposition,
        layers,
        unresolved,
        scope: "native wall deposition intent only; FS06 foundations/fill and FS07 schedule required",
    })
}

#[cfg(test)]
mod clearance_error_tests {
    use super::*;

    fn budget() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 256 * 1024 * 1024,
            wall_time_seconds: 30,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        })
        .unwrap()
    }

    #[test]
    fn guarded_hole_sweep_inherits_actual_center_error_once() {
        let accuracy = p::AccuracyPolicy::default();
        let q = Quantizer::new(&accuracy).unwrap();
        let ring = |coordinates: &[[f64; 2]]| p::Ring {
            points: coordinates.iter().map(|xy| q.point(*xy).unwrap()).collect(),
        };
        let source = p::LayerSection {
            implementation: p::implementation_identity(),
            object: m::ManufacturingObject {
                id: "guarded-model".into(),
                instance_id: "guarded-instance".into(),
                role: m::ObjectRole::FinishedModel,
                geometry: m::Geometry {
                    artifact: crate::evidence::Artifact {
                        path: "analytic-guarded-hole".into(),
                        sha256: crate::evidence::digest_bytes(b"analytic-guarded-hole"),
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
                bottom: q.tick(0.).unwrap(),
                section: q.tick(0.1).unwrap(),
                top: q.tick(0.2).unwrap(),
                requested_bottom_mm: 0.,
                requested_top_mm: 0.2,
                final_sliver: false,
                source_top_mm: None,
                top_quantization_delta_mm: 0.,
            },
            polygons: PolygonSet::from_rings(
                vec![
                    ring(&[[0., 0.], [10., 0.], [10., 10.], [0., 10.]]),
                    ring(&[[3., 3.], [3., 7.], [7., 7.], [7., 3.]]),
                ],
                &accuracy,
                &mut budget(),
            )
            .unwrap(),
            segments: vec![],
            inherited_features: vec![],
            numerical_error_bound_mm: 1e-5,
            source_tessellation_error_mm: Some(0.),
            half_open_rule: "analytic guarded-hole fixture",
        };
        let policy = WallPolicy {
            width_mm: 0.4,
            nozzle_diameter_mm: 0.4,
            count: 1,
            spacing_mm: 0.4,
            order: WallOrder::OuterFirst,
            join: p::OffsetJoin::Miter { limit: 2. },
            arc_tolerance_mm: 0.001,
            max_boundary_deviation_mm: 0.1,
            boundary_sample_step_mm: 0.01,
            tool: 0,
            accuracy: accuracy.clone(),
        };
        let actual = generate_layer_walls(&source, &d::FeatureSet::default(), &policy, &mut budget())
            .unwrap();
        assert!(actual.opening_clearance_guard_mm > 0.);
        let mut domain = source.polygons.clone();
        domain.boundary_error_bound_mm = domain
            .boundary_error_bound_mm
            .max(source.numerical_error_bound_mm);
        let inset = domain
            .offset(
                -(policy.width_mm / 2. + actual.opening_clearance_guard_mm),
                policy.join,
                &accuracy,
                &mut budget(),
            )
            .unwrap();
        let emitted = actual.paths.values().cloned().collect::<Vec<_>>();
        let (from_emitted, _) = super::coverage::sweep(
            &emitted,
            &policy,
            inset.polygons.boundary_error_bound_mm,
            &mut budget(),
        )
        .unwrap();
        let (double_counted, _) = super::coverage::sweep(
            &emitted,
            &policy,
            inset.polygons.boundary_error_bound_mm + actual.opening_clearance_guard_mm,
            &mut budget(),
        )
        .unwrap();
        assert_eq!(actual.coverage, from_emitted);
        assert_eq!(actual.coverage.regions, double_counted.regions);
        assert!(double_counted.boundary_error_bound_mm > actual.coverage.boundary_error_bound_mm);
        let mut void_ring = source.polygons.regions[0].holes[0].clone();
        void_ring.points.reverse();
        let void = PolygonSet::from_rings(vec![void_ring], &accuracy, &mut budget()).unwrap();
        assert!(actual
            .coverage
            .boolean(&void, BooleanOp::Intersection, &accuracy, &mut budget())
            .unwrap()
            .polygons
            .regions
            .is_empty());
    }
}
