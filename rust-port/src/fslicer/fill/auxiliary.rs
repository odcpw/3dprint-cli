//! Explicit first-slab auxiliary intent around separate frozen source objects.
//! Nominal swept area and line-integral volume are separate; neither establishes
//! physical adhesion, priming, removal quality or a qualified machine process.
//! Terminology: retained Prusa KB "Skirt and Brim" (version unspecified,
//! archived 2026-09-21); this is not QIDI algorithm parity. Captured QIDI
//! process has skirt_loops=0, skirt_per_object=1, skirt_distance=2 and brim gap
//! .1. Enabling these native paths is an explicit policy choice, not a default
//! inferred from that disabled skirt. Width/nozzle remain declared candidate
//! process dimensions; this module qualifies nominal geometry only.
use super::*;
use crate::native_foundation;
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxiliaryKind {
    Skirt,
    Brim,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuxiliaryPolicy {
    pub kind: AuxiliaryKind,
    /// Explicit nonempty selection. Each source remains a separate removable
    /// object: no convex hull or implicit union across models and pins.
    pub source_object_ids: Vec<String>,
    pub width_mm: f64,
    pub nozzle_diameter_mm: f64,
    /// Minimum nominal bead-edge clearance, including numeric uncertainty.
    pub separation_mm: f64,
    pub loops: u32,
    pub spacing_mm: f64,
    pub bed_clearance_mm: f64,
    pub arc_tolerance_mm: f64,
    pub tool: u32,
    pub accuracy: AccuracyPolicy,
}
#[derive(Debug, Serialize)]
pub struct AuxiliaryObject {
    pub object: d::ObjectIdentity,
    pub source_object_ids: Vec<String>,
    pub material_id: String,
    pub path_ids: Vec<String>,
    pub coverage: PolygonSet,
    pub nominal_swept_area_mm2: f64,
    /// A footprint proxy, NOT deposited or commanded material volume.
    pub nominal_area_height_proxy_mm3: f64,
    pub volumes: d::Volumes,
    pub centerline_error_bound_mm: f64,
    pub sweep_construction: SweepConstruction,
}
#[derive(Debug, Serialize)]
pub struct AuxiliaryClearance {
    pub auxiliary_object_id: String,
    pub target_id: String,
    pub kind: String,
    /// Conservative lower bound on nominal bead-edge clearance. Source mesh
    /// tessellation error is not known material/physical uncertainty.
    pub minimum_mm: f64,
    pub required_mm: f64,
}
#[derive(Debug, Serialize)]
pub struct AuxiliaryResult {
    pub implementation_sha256: String,
    pub frozen_plan_sha256: String,
    pub consumers_sha256: String,
    pub first_slab_sha256: String,
    pub wall_implementation_sha256: String,
    pub generation_sha256: String,
    pub policy: AuxiliaryPolicy,
    pub bed: native_foundation::BedDomain,
    pub slab: p::LayerSlab,
    pub objects: Vec<AuxiliaryObject>,
    pub paths: Vec<d::NativePath>,
    pub dependencies: Vec<d::Dependency>,
    pub clearances: Vec<AuxiliaryClearance>,
    pub topology: Vec<StageTopology>,
    pub volumes: d::Volumes,
    pub scope: &'static str,
}
fn de(e: d::DepositionFailure) -> p::PlanarError {
    p::error(&e.code, e.message)
}
fn distance(a: d::PointMm, z: d::PointMm) -> f64 {
    (a.0[0] - z.0[0]).hypot(a.0[1] - z.0[1])
}
fn cross(a: p::Point, z: p::Point, c: p::Point) -> i128 {
    (z.x as i128 - a.x as i128) * (c.y as i128 - a.y as i128)
        - (z.y as i128 - a.y as i128) * (c.x as i128 - a.x as i128)
}
fn on(a: p::Point, z: p::Point, c: p::Point) -> bool {
    cross(a, z, c) == 0
        && c.x >= a.x.min(z.x)
        && c.x <= a.x.max(z.x)
        && c.y >= a.y.min(z.y)
        && c.y <= a.y.max(z.y)
}
fn touch(a: p::Point, z: p::Point, c: p::Point, d: p::Point) -> bool {
    let (x, y, u, v) = (
        cross(a, z, c),
        cross(a, z, d),
        cross(c, d, a),
        cross(c, d, z),
    );
    (x.signum() != y.signum() && x != 0 && y != 0 && u.signum() != v.signum() && u != 0 && v != 0)
        || on(a, z, c)
        || on(a, z, d)
        || on(c, d, a)
        || on(c, d, z)
}
fn point_distance(c: p::Point, a: p::Point, z: p::Point) -> f64 {
    let (dx, dy) = (z.x as i128 - a.x as i128, z.y as i128 - a.y as i128);
    let (x, y) = (c.x as i128 - a.x as i128, c.y as i128 - a.y as i128);
    let den = dx * dx + dy * dy;
    let projection = x * dx + y * dy;
    if den == 0 || projection <= 0 {
        ((x * x + y * y) as f64).sqrt()
    } else if projection >= den {
        let (x, y) = (c.x as i128 - z.x as i128, c.y as i128 - z.y as i128);
        ((x * x + y * y) as f64).sqrt()
    } else {
        cross(a, z, c).unsigned_abs() as f64 / (den as f64).sqrt()
    }
}
fn segment_distance(
    a: p::Point,
    z: p::Point,
    c: p::Point,
    d: p::Point,
    q: &Quantizer,
    accuracy: &AccuracyPolicy,
) -> f64 {
    if touch(a, z, c, d) {
        return 0.;
    }
    let ticks = point_distance(a, c, d)
        .min(point_distance(z, c, d))
        .min(point_distance(c, a, z))
        .min(point_distance(d, a, z));
    // Integer topology/projection decisions above are exact at <=1e9 ticks.
    // Only conversion/sqrt/division and final mm conversion are rounded. This
    // outward allowance exceeds their relative error at the declared range;
    // no near-collinear point is discarded and no gap is rounded into success.
    let evaluation = 64. * f64::EPSILON * q.mm(accuracy.max_coordinate_ticks).abs().max(1.);
    (ticks * accuracy.quantum_mm - evaluation)
        .next_down()
        .max(0.)
}
fn polygon_distance(
    path: &d::NativePath,
    polygon: &PolygonSet,
    q: &Quantizer,
    a: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<f64> {
    let mut minimum = f64::INFINITY;
    for line in path.points.windows(2) {
        let (start, end) = (
            q.point([line[0].0[0], line[0].0[1]])?,
            q.point([line[1].0[0], line[1].0[1]])?,
        );
        let edges = polygon
            .regions
            .iter()
            .map(|r| r.outer.points.len() + r.holes.iter().map(|h| h.points.len()).sum::<usize>())
            .sum::<usize>();
        b.charge(0, 1 + 2 * edges as u64)?;
        if polygon.contains_point(start) || polygon.contains_point(end) {
            return Ok(0.);
        }
        for region in &polygon.regions {
            for ring in std::iter::once(&region.outer).chain(region.holes.iter()) {
                for i in 0..ring.points.len() {
                    b.charge(0, 1)?;
                    minimum = minimum.min(segment_distance(
                        start,
                        end,
                        ring.points[i],
                        ring.points[(i + 1) % ring.points.len()],
                        q,
                        a,
                    ));
                }
            }
        }
    }
    Ok(minimum)
}
fn rectangle(
    bounds: [[f64; 2]; 2],
    a: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    let q = Quantizer::new(a)?;
    reserve::<p::Point>(4, b)?;
    reserve::<p::Ring>(1, b)?;
    let [[x0, y0], [x1, y1]] = bounds;
    if x0 >= x1 || y0 >= y1 {
        return Err(p::error("auxiliary_domain", "Positive rectangle required"));
    }
    PolygonSet::from_rings(
        vec![p::Ring {
            points: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
                .into_iter()
                .map(|v| q.point(v))
                .collect::<p::Result<_>>()?,
        }],
        a,
        b,
    )
}
fn clearance(
    rows: &mut Vec<AuxiliaryClearance>,
    object: &str,
    target: &str,
    kind: &str,
    minimum: f64,
    required: f64,
    b: &mut WorkBudget,
) -> p::Result<()> {
    if !minimum.is_finite() || minimum < required {
        return Err(p::error(
            match kind {
                "bed" | "bed_exclusion" => "auxiliary_bed_clearance",
                "required_opening" => "auxiliary_required_opening",
                _ => "auxiliary_overlap",
            },
            format!(
                "Auxiliary {object} {kind} clearance to {target}: {minimum} mm < required {required} mm."
            ),
        ));
    }
    grow(rows, b)?;
    b.charge((object.len() + target.len() + kind.len()) as u64, 1)?;
    rows.push(AuxiliaryClearance {
        auxiliary_object_id: object.into(),
        target_id: target.into(),
        kind: kind.into(),
        minimum_mm: minimum,
        required_mm: required,
    });
    Ok(())
}

/// Generate optional outer-only loops for actual first-slab source geometry.
/// `consumers` is genuine existing native intent, used for additional swept
/// clearance and dependency IDs. It is never relabelled as an auxiliary object.
pub fn generate_auxiliary(
    frozen: &m::FrozenPlan,
    consumers: &d::DepositionPlan,
    policy: &AuxiliaryPolicy,
    limits: &d::Limits,
    b: &mut WorkBudget,
) -> p::Result<AuxiliaryResult> {
    consumers.manufacturing.single().map_err(de)?;
    m::validation_reads::with_budget(
        frozen.request().declaration().resources.max_input_bytes,
        b,
        |b| {
            if consumers.auxiliary.is_some() {
                return Err(p::error(
                    "auxiliary_recursion",
                    "Auxiliary generation requires the original nonauxiliary consumer intent",
                ));
            }
            consumers.validate_with_budget(limits, b).map_err(de)?;
            m::validation_reads::without_source_reads(|| {
                generate_auxiliary_verified(frozen, consumers, policy, limits, b)
            })
        },
    )
}

/// Internal replay entrypoint: FS02 has just validated all consumer paths and
/// exact source bindings under the same work/read budget. The enclosing zero-
/// document guard enforces this phase boundary. No caller-supplied proof is used.
pub(crate) fn generate_auxiliary_verified(
    frozen: &m::FrozenPlan,
    consumers: &d::DepositionPlan,
    policy: &AuxiliaryPolicy,
    limits: &d::Limits,
    b: &mut WorkBudget,
) -> p::Result<AuxiliaryResult> {
    b.checkpoint()?;
    m::validation_reads::require_zero_read_guard()?;
    b.temporary(|b| {
        b.metadata(consumers)?; b.metadata(policy)?;
        if consumers.auxiliary.is_some() {return Err(p::error("auxiliary_recursion","Auxiliary generation requires the original nonauxiliary consumer intent"));}
        if hash(&consumers.manufacturing,b)?!=hash(frozen,b)? {
            return Err(p::error("auxiliary_source","Consumers bind a different FrozenPlan"));
        }
        let a=&policy.accuracy;
        let q=Quantizer::new(a)?;
        if policy.source_object_ids.is_empty()||policy.source_object_ids.len()>limits.max_events
            || policy.loops==0||policy.loops as usize>limits.max_events
            || !policy.width_mm.is_finite()||!policy.nozzle_diameter_mm.is_finite()
            || policy.width_mm<policy.nozzle_diameter_mm||policy.nozzle_diameter_mm<=0.
            || !policy.separation_mm.is_finite()||policy.separation_mm<=0.
            || !policy.spacing_mm.is_finite()||policy.spacing_mm<=0.
            || (policy.kind==AuxiliaryKind::Brim && policy.spacing_mm>policy.width_mm)
            || !policy.bed_clearance_mm.is_finite()||policy.bed_clearance_mm<0.
            || !policy.arc_tolerance_mm.is_finite()||policy.arc_tolerance_mm<a.quantum_mm
            || policy.arc_tolerance_mm>=policy.width_mm/2. {
            return Err(p::error("auxiliary_policy","Explicit bounded positive loops, width/nozzle, separation, spacing, bed clearance and arc tolerance required; brim spacing cannot exceed width."));
        }
        b.charge(policy.source_object_ids.len() as u64*256,policy.source_object_ids.len() as u64)?;
        let selected:BTreeSet<_>=policy.source_object_ids.iter().collect();
        if selected.len()!=policy.source_object_ids.len() {
            return Err(p::error("auxiliary_policy","Duplicate auxiliary source object"));
        }
        let sections=p::section_plan_verified(frozen,a,b)?;
        if sections.layer_policy.is_none() {return Err(p::error("auxiliary_layer_policy","Actual profile-bound first slab required"));}
        let slab=sections.slabs.first().ok_or_else(||p::error("auxiliary_layer_policy","No source slab"))?;
        let (z,height)=(q.mm(slab.top),q.mm(slab.top-slab.bottom));
        if slab.bottom!=0||height<=0.||policy.width_mm<height {
            return Err(p::error("auxiliary_layer_policy","Bed-rooted positive first slab and rounded bead width >= height required"));
        }
        // Root exposes the existing bounded reader; no profile parser fork.
        let bed=native_foundation::bed(&frozen.request().declaration().machine.profile,b)?;
        let frozen_hash=hash(frozen,b)?;
        b.charge(256,2)?;
        let implementation=super::implementation_identity();
        reserve::<&LayerSection>(sections.objects.len(),b)?;
        let mut first_sections=Vec::with_capacity(sections.objects.len());
        for layers in &sections.objects {
            b.charge(0,layers.len() as u64)?;
            if let Some(first)=layers.iter().find(|s|s.slab.index==slab.index) {first_sections.push(first);}
        }
        let first_slab_sha256=hash(&first_sections,b)?;
        let wall_implementation_sha256=walls::implementation_identity();
        let generation=hash(&(&frozen_hash,&consumers.sha256,policy,&implementation,&first_slab_sha256,&wall_implementation_sha256),b)?;
        let mut result=AuxiliaryResult {
            implementation_sha256:implementation,frozen_plan_sha256:frozen_hash,
            consumers_sha256:consumers.sha256.clone(),first_slab_sha256,wall_implementation_sha256,
            generation_sha256:generation.clone(),policy:policy.clone(),bed,slab:slab.clone(),
            objects:vec![],paths:vec![],dependencies:vec![],clearances:vec![],topology:vec![],volumes:d::Volumes::default(),
            scope:"Explicit optional per-object outer skirt/brim. Source sections and nominal consumer beads only; no physical adhesion/priming/removal or source tessellation qualification. Source objects remain separate. Source-bound auxiliary ownership must be retained when merging native intent.",
        };
        // Consumer validation above independently rederived these selectors
        // from the identical FrozenPlan. Borrow them; do not reparse the source
        // while retaining sections solely to recreate the same feature vector.
        let features=&consumers.features;
        let fill_policy=FillPolicy {width_mm:policy.width_mm,nozzle_diameter_mm:policy.nozzle_diameter_mm,
            arc_tolerance_mm:policy.arc_tolerance_mm,wall_overlap_mm:0.,phase_mm:0.,overlap_check_step_mm:a.quantum_mm,
            axis:Axis::X,tool:policy.tool,accuracy:a.clone()};
        let mut total_spans=0usize;
        for source_id in selected {
            b.checkpoint()?;
            let section=sections.objects.iter().flatten().find(|s|s.object.id==*source_id&&s.slab.index==slab.index)
                .ok_or_else(||p::error("auxiliary_source","Selected object has no first slab"))?;
            if section.polygons.regions.is_empty()||!consumers.paths.values().any(|p|p.object_id==*source_id&&p.stratum.top_z_mm==z) {
                return Err(p::error("auxiliary_source","Selected object lacks actual first-slab geometry or dependent deposition"));
            }
            b.charge((generation.len()*5+source_id.len()*8+640) as u64,1)?;
            let object_id=format!("auxiliary:{}:{}",generation,source_id);
            let first=result.paths.len();
            let mut center_error=0_f64;
            // Separation is a MINIMUM. This explicit construction guard gives
            // the independently tested bead-edge distance room for all numeric
            // errors. It never moves or changes accepted source geometry.
            let guard=2.*a.max_boundary_error_mm+q.rounding_bound_mm();
            for loop_index in 0..policy.loops {
                let offset=policy.separation_mm+policy.width_mm/2.+guard+f64::from(loop_index)*policy.spacing_mm;
                let contours=record(section.polygons.offset(offset,p::OffsetJoin::Miter{limit:2.},a,b)?,
                    "auxiliary_centerline",&mut result.topology,b)?;
                center_error=center_error.max(contours.boundary_error_bound_mm);
                if contours.regions.is_empty() {return Err(p::error("auxiliary_collapse","Requested loop disappeared"));}
                for (region_index,region) in contours.regions.iter().enumerate() {
                    if result.paths.len()>=limits.max_events {return Err(p::error("resource_budget","Auxiliary path count exceeds limits"));}
                    let ring=&region.outer;
                    let n=ring.points.len()+1;
                    total_spans=total_spans.checked_add(n-1).ok_or_else(||p::error("resource_budget","Auxiliary span count overflow"))?;
                    if total_spans>limits.max_spans {return Err(p::error("resource_budget","Auxiliary span count exceeds limits"));}
                    reserve::<d::PointMm>(n,b)?;
                    reserve::<Vec<d::FeatureMembership>>(n-1,b)?;
                    let mut points=Vec::with_capacity(n);
                    for point in ring.points.iter().chain(ring.points.first()) {
                        points.push(d::PointMm([q.mm(point.x),q.mm(point.y),z]));
                    }
                    let length=points.windows(2).map(|v|distance(v[0],v[1])).sum::<f64>();
                    let bead=d::DesiredBead{width_mm:policy.width_mm,height_mm:height,cross_section:d::CrossSection::RoundedRectangle};
                    let volume=length*d::bead_area(&bead).map_err(de)?;
                    if !volume.is_finite()||volume<=0. {return Err(p::error("auxiliary_volume","Nonpositive or overflowed auxiliary line volume"));}
                    grow(&mut result.paths,b)?;
                    b.charge((object_id.len()*2+section.object.material_id.len()+128) as u64,1)?;
                    result.paths.push(d::NativePath {
                        id:format!("{object_id}:loop:{loop_index:010}:region:{region_index:010}"),object_id:object_id.clone(),
                        material_id:section.object.material_id.clone(),tool:policy.tool,role:d::ExtrusionRole::Auxiliary,
                        stratum:d::Stratum{id:format!("layer:{}",slab.index),top_z_mm:z,height_mm:height},
                        memberships:vec![vec![];n-1],points,bead,desired_volume_mm3:volume,
                    });
                }
            }
            let construction=path_sweep_construction(center_error,&result.paths[first..],&fill_policy,b)?;
            let mut sweep_accuracy=a.clone();sweep_accuracy.max_boundary_error_mm=construction.per_cohort_error_limit_mm;
            let wall=walls::WallPolicy {width_mm:policy.width_mm,nozzle_diameter_mm:policy.nozzle_diameter_mm,count:1,
                spacing_mm:policy.spacing_mm,order:walls::WallOrder::OuterFirst,join:p::OffsetJoin::Miter{limit:2.},
                arc_tolerance_mm:construction.arc_tolerance_mm,max_boundary_deviation_mm:a.max_boundary_error_mm,
                boundary_sample_step_mm:a.quantum_mm,tool:policy.tool,accuracy:sweep_accuracy};
            let (coverage,topology)=walls::sweep_fixed_width(&result.paths[first..],&wall,center_error,b).map_err(failure)?;
            if coverage.boundary_error_bound_mm>construction.sweep_error_limit_mm {
                return Err(p::error("numeric_uncertainty","Auxiliary sweep exceeded its unchanged numerical allowance"));
            }
            grow(&mut result.topology,b)?;b.charge(15,1)?;
            result.topology.push(StageTopology{stage:"auxiliary_sweep".into(),topology});
            // Independent analytic checks below examine the actual emitted
            // centerline segments plus nominal radii, not the sweep's own report.
            let own_paths=&result.paths[first..];
            let area=coverage.area_mm2(a)?;
            let volume=own_paths.iter().map(|p|p.desired_volume_mm3).sum::<f64>();
            let geometry=hash(&own_paths,b)?;
            b.charge(own_paths.len() as u64*std::mem::size_of::<String>() as u64
                +own_paths.iter().map(|p|p.id.len() as u64).sum::<u64>(),1)?;
            let path_ids=own_paths.iter().map(|p|p.id.clone()).collect();
            grow(&mut result.objects,b)?;
            result.objects.push(AuxiliaryObject {
                object:d::ObjectIdentity{id:object_id.clone(),instance_id:format!("{object_id}:instance"),role:d::ObjectRole::Auxiliary,geometry_sha256:geometry},
                source_object_ids:vec![source_id.clone()],material_id:section.object.material_id.clone(),path_ids,coverage,
                nominal_swept_area_mm2:area,nominal_area_height_proxy_mm3:area*height,
                volumes:d::Volumes{desired_mm3:Some(volume),..Default::default()},centerline_error_bound_mm:center_error,sweep_construction:construction,
            });
        }
        audit_clearances(&mut result,&sections,consumers,features,&q,b)?;
        for object in &result.objects {
            for auxiliary in &object.path_ids {
                for consumer in consumers.paths.values().filter(|p|object.source_object_ids.contains(&p.object_id)) {
                    if result.dependencies.len()>=limits.max_memberships {return Err(p::error("resource_budget","Auxiliary dependency limit exceeded"));}
                    grow(&mut result.dependencies,b)?;
                    let reason="first-slab auxiliary before its dependent object";
                    b.charge((auxiliary.len()+consumer.id.len()+reason.len()) as u64,1)?;
                    result.dependencies.push(d::Dependency{before:auxiliary.clone(),after:consumer.id.clone(),reason:reason.into()});
                }
            }
        }
        result.volumes.desired_mm3=Some(result.paths.iter().map(|p|p.desired_volume_mm3).sum());
        let bytes=result.retained_bytes()?;
        Ok((result,bytes))
    })
}

fn audit_clearances(
    result: &mut AuxiliaryResult,
    sections: &p::SectionedPlan,
    consumers: &d::DepositionPlan,
    features: &d::FeatureSet,
    q: &Quantizer,
    b: &mut WorkBudget,
) -> p::Result<()> {
    let a = &result.policy.accuracy;
    let z = q.mm(result.slab.top);
    for object in &result.objects {
        let id = &object.object.id;
        let radius = result.policy.width_mm / 2.;
        let numerical = object.centerline_error_bound_mm + q.rounding_bound_mm();
        for section in sections
            .objects
            .iter()
            .flatten()
            .filter(|s| s.slab.index == result.slab.index && !s.polygons.regions.is_empty())
        {
            let mut nearest = f64::INFINITY;
            for path in result.paths.iter().filter(|p| p.object_id == *id) {
                nearest = nearest.min(polygon_distance(path, &section.polygons, q, a, b)?);
            }
            clearance(
                &mut result.clearances,
                id,
                &section.object.id,
                "source_model_or_pin",
                nearest - radius - numerical - section.numerical_error_bound_mm,
                result.policy.separation_mm,
                b,
            )?;
        }
        // Planned beads can extend beyond the nominal source boundary. They
        // therefore get their own radius-aware check, not just source masking.
        for consumer in consumers.paths.values().filter(|p| {
            p.stratum.top_z_mm - p.bead.height_mm < z
                && p.stratum.top_z_mm > q.mm(result.slab.bottom)
        }) {
            let mut nearest = f64::INFINITY;
            for path in result.paths.iter().filter(|p| p.object_id == *id) {
                for v in path.points.windows(2) {
                    for u in consumer.points.windows(2) {
                        b.charge(0, 1)?;
                        nearest = nearest.min(segment_distance(
                            q.point([v[0].0[0], v[0].0[1]])?,
                            q.point([v[1].0[0], v[1].0[1]])?,
                            q.point([u[0].0[0], u[0].0[1]])?,
                            q.point([u[1].0[0], u[1].0[1]])?,
                            q,
                            a,
                        ));
                    }
                }
            }
            clearance(
                &mut result.clearances,
                id,
                &consumer.id,
                "planned_model_or_pin",
                nearest - radius - consumer.bead.width_mm / 2. - numerical - q.rounding_bound_mm(),
                result.policy.separation_mm,
                b,
            )?;
        }
        let mut bed_min = f64::INFINITY;
        let round_eval = 64. * f64::EPSILON * q.mm(a.max_coordinate_ticks).abs().max(1.);
        for path in result.paths.iter().filter(|p| p.object_id == *id) {
            for point in &path.points {
                b.charge(0, 1)?;
                for axis in 0..2 {
                    bed_min = bed_min
                        .min(point.0[axis] - result.bed.printable_xy_mm[0][axis])
                        .min(result.bed.printable_xy_mm[1][axis] - point.0[axis]);
                }
            }
        }
        clearance(
            &mut result.clearances,
            id,
            "printable_area",
            "bed",
            bed_min - radius - numerical - round_eval,
            result.policy.bed_clearance_mm,
            b,
        )?;
        for (index, bounds) in result.bed.excluded_xy_mm.iter().enumerate() {
            let exclusion = rectangle(*bounds, a, b)?;
            let mut nearest = f64::INFINITY;
            for path in result.paths.iter().filter(|p| p.object_id == *id) {
                nearest = nearest.min(polygon_distance(path, &exclusion, q, a, b)?);
            }
            clearance(
                &mut result.clearances,
                id,
                &format!("bed_exclude_area/{index}"),
                "bed_exclusion",
                nearest - radius - numerical - q.rounding_bound_mm(),
                result.policy.bed_clearance_mm,
                b,
            )?;
        }
        // Conservative explicit removal scope: EVERY source required opening
        // intersecting the first slab stays empty of auxiliary material, even
        // if the final fit is only required after removal.
        for feature in &features.features {
            if !matches!(feature.rule, d::CoverageRule::Empty { .. })
                || feature.bounds.min.0[2] > z
                || feature.bounds.max.0[2] < q.mm(result.slab.bottom)
            {
                continue;
            }
            let required = rectangle(
                [
                    [feature.bounds.min.0[0], feature.bounds.min.0[1]],
                    [feature.bounds.max.0[0], feature.bounds.max.0[1]],
                ],
                a,
                b,
            )?;
            let mut nearest = f64::INFINITY;
            for path in result.paths.iter().filter(|p| p.object_id == *id) {
                nearest = nearest.min(polygon_distance(path, &required, q, a, b)?);
            }
            clearance(
                &mut result.clearances,
                id,
                &feature.id,
                "required_opening",
                nearest - radius - numerical - q.rounding_bound_mm(),
                0.,
                b,
            )?;
        }
    }
    // Same-object brim loops may intentionally overlap. Separate removable
    // source groups may not merge through their auxiliary beads.
    for i in 0..result.objects.len() {
        for j in 0..i {
            let (aobj, zobj) = (&result.objects[i], &result.objects[j]);
            let mut nearest = f64::INFINITY;
            for path in result
                .paths
                .iter()
                .filter(|p| p.object_id == aobj.object.id)
            {
                for other in result
                    .paths
                    .iter()
                    .filter(|p| p.object_id == zobj.object.id)
                {
                    for v in path.points.windows(2) {
                        for u in other.points.windows(2) {
                            b.charge(0, 1)?;
                            nearest = nearest.min(segment_distance(
                                q.point([v[0].0[0], v[0].0[1]])?,
                                q.point([v[1].0[0], v[1].0[1]])?,
                                q.point([u[0].0[0], u[0].0[1]])?,
                                q.point([u[1].0[0], u[1].0[1]])?,
                                q,
                                a,
                            ));
                        }
                    }
                }
            }
            clearance(
                &mut result.clearances,
                &aobj.object.id,
                &zobj.object.id,
                "separate_auxiliary",
                nearest
                    - result.policy.width_mm
                    - aobj.centerline_error_bound_mm
                    - zobj.centerline_error_bound_mm
                    - 2. * q.rounding_bound_mm(),
                0.,
                b,
            )?;
        }
    }
    Ok(())
}
impl AuxiliaryResult {
    fn retained_bytes(&self) -> p::Result<u64> {
        let mut bytes = self.implementation_sha256.capacity()
            + self.frozen_plan_sha256.capacity()
            + self.consumers_sha256.capacity()
            + self.first_slab_sha256.capacity()
            + self.wall_implementation_sha256.capacity()
            + self.generation_sha256.capacity()
            + self.policy.source_object_ids.capacity() * std::mem::size_of::<String>()
            + self.objects.capacity() * std::mem::size_of::<AuxiliaryObject>()
            + self.paths.capacity() * std::mem::size_of::<d::NativePath>()
            + self.dependencies.capacity() * std::mem::size_of::<d::Dependency>()
            + self.clearances.capacity() * std::mem::size_of::<AuxiliaryClearance>()
            + self.bed.profile.path.capacity()
            + self.bed.profile.sha256.capacity()
            + self.bed.excluded_xy_mm.capacity() * std::mem::size_of::<[[f64; 2]; 2]>();
        for id in &self.policy.source_object_ids {
            bytes += id.capacity();
        }
        let mut polygons = 0_u64;
        for o in &self.objects {
            bytes += o.object.id.capacity()
                + o.object.instance_id.capacity()
                + o.object.geometry_sha256.capacity()
                + o.source_object_ids.capacity() * std::mem::size_of::<String>()
                + o.material_id.capacity()
                + o.path_ids.capacity() * std::mem::size_of::<String>();
            for s in o.source_object_ids.iter().chain(o.path_ids.iter()) {
                bytes += s.capacity();
            }
            polygons = polygons
                .checked_add(o.coverage.retained_bytes()?)
                .ok_or_else(|| {
                    p::error("resource_budget", "Auxiliary retained geometry overflow")
                })?;
        }
        for p in &self.paths {
            bytes += p.id.capacity()
                + p.object_id.capacity()
                + p.material_id.capacity()
                + p.stratum.id.capacity()
                + p.points.capacity() * std::mem::size_of::<d::PointMm>()
                + p.memberships.capacity() * std::mem::size_of::<Vec<d::FeatureMembership>>();
            for m in &p.memberships {
                bytes += m.capacity() * std::mem::size_of::<d::FeatureMembership>();
                for f in m {
                    bytes += f.feature_id.capacity();
                }
            }
        }
        for d in &self.dependencies {
            bytes += d.before.capacity() + d.after.capacity() + d.reason.capacity();
        }
        for c in &self.clearances {
            bytes += c.auxiliary_object_id.capacity() + c.target_id.capacity() + c.kind.capacity();
        }
        (bytes as u64)
            .checked_add(polygons)
            .and_then(|n| n.checked_add(stages_bytes(&self.topology).ok()?))
            .ok_or_else(|| p::error("resource_budget", "Auxiliary retained output overflow"))
    }
}
