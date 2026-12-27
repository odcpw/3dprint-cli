//! Explicit circular native candidates with captured bridge-role operating
//! controls. This does not claim captured flow geometry or physical bridging.
use super::*;
use crate::{
    deposition as d, fill, manufacturing as m, native_foundation as f, native_schedule as ns,
    planar as p,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeSeedProcess {
    /// Anchored span and full-footprint-supported junction retain separate
    /// source-replayed process provenance despite their shared circular flow.
    pub kind: NativeProcessKind,
    pub path_sha256: String,
    pub generation_sha256: String,
    pub recipe_index: usize,
    pub diameter_mm: f64,
    pub nominal_area_mm2: f64,
    pub desired_volume_mm3: f64,
    pub fixed_feed_mm_s: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeDependentProcess {
    pub path_sha256: String,
    pub bridge_paths: Vec<String>,
    pub contact_paths: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeProcessBinding {
    pub schema: String,
    pub sha256: String,
    pub implementation_sha256: String,
    pub deposition_sha256: String,
    pub request_sha256: String,
    pub candidate_sha256: String,
    pub foundation_sha256: String,
    pub material: MaterialProcess,
    pub reference_sha256: String,
    pub seeds: BTreeMap<String, BridgeSeedProcess>,
    pub dependents: BTreeMap<String, BridgeDependentProcess>,
    pub scope: String,
}
fn map(e: LoweringFailure) -> p::PlanarError {
    p::error(&e.code, e.message)
}
fn lower(e: p::PlanarError) -> LoweringFailure {
    let cancelled = e.code == "cancelled";
    let mut error = fail(&e.code, e.message);
    if cancelled {
        error.exit_code = 130;
    }
    error
}
fn hash_b(value: &impl Serialize, b: &mut p::WorkBudget) -> p::Result<String> {
    m::canonical_hash_bounded(value, b)
}
impl BridgeProcessBinding {
    pub fn content_hash(&self) -> Result<String, LoweringFailure> {
        let mut copy = self.clone();
        copy.sha256.clear();
        hash(&copy)
    }
    pub fn verify(
        &self,
        intent: &d::DepositionPlan,
        foundation: &f::FoundationReport,
        machine: &MachineProfile,
        limits: &d::Limits,
        budget: &mut p::WorkBudget,
    ) -> Result<(), LoweringFailure> {
        budget.temporary(|b| {
            let actual = resolve_bridge_process(intent, foundation, machine, limits, b).map_err(map)?;
            if actual != *self { return Err(p::error("bridge_process_mismatch", "Rehashed bridge process differs from actual source, circular paths or pending ancestry")); }
            Ok(((), 0))
        }).map_err(lower)
    }
    pub(crate) fn verify_for_schedule(
        &self,
        intent: &d::DepositionPlan,
        foundation: &f::FoundationReport,
        profile: &ns::ScheduleProfile,
        limits: &d::Limits,
        b: &mut p::WorkBudget,
    ) -> p::Result<()> {
        // Planner already replayed this report immediately before this call.
        // This private entry does not authorize a source-skipping public path.
        b.temporary(|b| {
            let actual = derive_verified(intent, foundation, limits, b)?;
            if actual != *self {
                return Err(p::error(
                    "bridge_process_mismatch",
                    "Schedule bridge binding differs from source-derived candidate process",
                ));
            }
            let op = profile.operating_policy.as_ref().ok_or_else(|| {
                p::error(
                    "bridge_operating_policy",
                    "Bridge requires resolved operating controls before timing",
                )
            })?;
            if op.manufacturing_sha256 != self.request_sha256
                || op.snapshot_sha256 != self.material.machine_snapshot_sha256
                || op.machine
                    != intent
                        .manufacturing
                        .single()
                        .map_err(|e| p::error(&e.code, e.message))?
                        .request()
                        .declaration()
                        .machine
                || op.process
                    != intent
                        .manufacturing
                        .single()
                        .map_err(|e| p::error(&e.code, e.message))?
                        .request()
                        .declaration()
                        .process
                || op.material
                    != intent
                        .manufacturing
                        .single()
                        .map_err(|e| p::error(&e.code, e.message))?
                        .request()
                        .declaration()
                        .material
                || op.fans.part_channel.channel != 0
                || op.fans.auxiliary_channel.channel != 2
                || op.fans.chamber_channel.channel != 3
                || op.fans.part_fraction != 1.
                || op.fans.auxiliary_fraction != 1.
                || op.fans.chamber_fraction != 1.
                || op.fans.part_off_layers != 1
                || op.fans.auxiliary_off_layers != 3
                || op.fans.first_part_fraction != 0.
            {
                return Err(p::error(
                    "bridge_operating_policy",
                    "Bridge controls differ from the fixed captured source branch",
                ));
            }
            for (id, seed) in &self.seeds {
                b.charge(0, 1)?;
                if profile.motion.path_feed_overrides_mm_s.get(id) != Some(&seed.fixed_feed_mm_s)
                    || profile.motion.max_volumetric_mm3_s / seed.nominal_area_mm2
                        < seed.fixed_feed_mm_s
                {
                    return Err(p::error(
                        "bridge_feed",
                        "Bridge feed/flow was not resolved before timing",
                    ));
                }
                for span in intent.paths[id].points.windows(2) {
                    if ns::command_feed(&profile.motion, span[0], span[1], seed.fixed_feed_mm_s)?
                        != seed.fixed_feed_mm_s
                    {
                        return Err(p::error(
                            "bridge_feed",
                            "Axis constraint conflicts with fixed bridge feed",
                        ));
                    }
                }
            }
            Ok(((), 0))
        })
    }
}

pub fn resolve_bridge_process(
    intent: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    machine: &MachineProfile,
    limits: &d::Limits,
    budget: &mut p::WorkBudget,
) -> Result<BridgeProcessBinding, LoweringFailure> {
    budget
        .temporary(|b| {
            b.metadata(&machine.capture)?;
            b.charge(0, machine.reference_gcode.len() as u64 / 64 + 1)?;
            machine.validate(limits).map_err(map)?;
            Ok(((), 0))
        })
        .map_err(lower)?;
    let result = m::validation_reads::with_budget(
        intent.manufacturing.resources().max_input_bytes,
        budget,
        |b| {
            f::verify(foundation, intent, limits, b)?;
            let result = derive_verified(intent, foundation, limits, b)?;
            if machine.snapshot_sha256 != result.material.machine_snapshot_sha256
                || machine.reference_profile_sha256 != result.material.effective_settings_sha256
                || machine.reference_sha256 != result.reference_sha256
                || machine.filament_diameter_mm() != result.material.filament_diameter_mm
            {
                return Err(p::error(
                    "bridge_profile",
                    "Bridge machine/material sources differ",
                ));
            }
            Ok(result)
        },
    )
    .map_err(lower)?;
    Ok(result)
}

fn derive_verified(
    intent: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    limits: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<BridgeProcessBinding> {
    b.checkpoint()?;
    if foundation.deposition_plan_sha256 != intent.sha256
        || foundation.bridge_foundations.is_empty()
        || intent.auxiliary.is_some()
    {
        return Err(p::error(
            "bridge_process_scope",
            "Actual bridge recipes and original nonauxiliary intent are required",
        ));
    }
    let material = b.temporary(|b| {
        let bytes = include_bytes!("q2-effective-settings.json").len() as u64;
        b.charge(bytes * 128 + 32768, bytes / 64 + 1)?;
        let material = super::material::from_verified_source(
            intent
                .manufacturing
                .single()
                .map_err(|e| p::error(&e.code, e.message))?,
            limits,
        )
        .map_err(map)?
        .ok_or_else(|| {
            p::error(
                "bridge_profile",
                "Explicit candidate currently requires the captured material/process family",
            )
        })?;
        let v = super::park::effective(limits).map_err(map)?;
        for (key, wanted) in [
            ("/bridge_speed/0", 50.),
            ("/override_process_overhang_speed/0", 0.),
            ("/bridge_flow", 1.),
            ("/thick_bridges", 0.),
            ("/nozzle_diameter/0", 0.4),
            ("/enable_overhang_bridge_fan/0", 1.),
            ("/overhang_fan_speed/0", 100.),
            ("/pre_start_fan_time/0", 0.),
        ] {
            let n = v["values"].pointer(key).and_then(|x| {
                x.as_f64()
                    .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
            });
            if n != Some(wanted) {
                return Err(p::error(
                    "bridge_profile",
                    format!("Unsupported captured bridge control {key}"),
                ));
            }
        }
        Ok((material, 32768))
    })?;
    let q = p::Quantizer::new(&foundation.policy.accuracy)?;
    for path in intent.paths.values() {
        for point in &path.points {
            b.charge(0, 1)?;
            canonical_point(*point, &q)?;
        }
    }
    // Every pending seed and descendant is inventoried; no selected subset can
    // promote omitted paths. Other unresolved foundation classes remain refused.
    b.charge(8192, 1)?;
    // The origin map is the classifier's own product: f::verify above bound
    // this report to this intent by its recorded content hash. Classification
    // and the bridge recipes are not replayed here.
    let recipe_seeds = &foundation.bridge_recipe_origins;
    for (index, recipe) in foundation.bridge_foundations.iter().enumerate() {
        b.checkpoint()?;
        if recipe.policy.nozzle_diameter_mm != 0.4 {
            return Err(p::error(
                "bridge_recipe_scope",
                "Every source-bound bridge recipe requires the captured nozzle",
            ));
        }
        // Independently namespaced generations may coexist on one slab only
        // when their original declared targets have no geometric intersection.
        for earlier in &foundation.bridge_foundations[..index] {
            b.charge(0, 1)?;
            if earlier.object_id != recipe.object_id || earlier.layer_index != recipe.layer_index {
                continue;
            }
            let overlaps = b.temporary(|b| {
                let intersection = earlier.target.boolean(
                    &recipe.target,
                    p::BooleanOp::Intersection,
                    &foundation.policy.accuracy,
                    b,
                )?;
                Ok((!intersection.polygons.regions.is_empty(), 0))
            })?;
            if overlaps {
                return Err(p::error(
                    "bridge_recipe_overlap",
                    "Same-object/slab bridge recipe targets overlap",
                ));
            }
        }
    }
    let mut seeds = BTreeMap::new();
    let mut dependents = BTreeMap::new();
    for root in &foundation.model_roots {
        b.charge(0, 1)?;
        let path = &intent.paths[&root.path_id];
        match &root.root {
            f::ModelRoot::PendingBridgeProcess {
                bridge_paths,
                contact_paths,
                overlap,
                seed_kind,
            } => {
                if !contact_paths.is_empty() || bridge_paths.is_empty() {
                    return Err(p::error(
                        "bridge_process_scope",
                        "Mixed contact ancestry remains pending; a bridge binding cannot erase it",
                    ));
                }
                b.charge(
                    2048 + root.path_id.len() as u64 * 4
                        + bridge_paths
                            .iter()
                            .map(|s| 128 + s.len() as u64 * 2)
                            .sum::<u64>(),
                    1,
                )?;
                if overlap.is_none() {
                    let kind = match seed_kind {
                        Some(f::CircularSeedKind::AnchoredRow) => NativeProcessKind::AnchoredBridge,
                        Some(f::CircularSeedKind::SupportedJunction) => {
                            NativeProcessKind::SupportedJunction
                        }
                        None => {
                            return Err(p::error(
                                "bridge_provenance",
                                "Circular seed lacks its distinct regenerated foundation kind",
                            ));
                        }
                    };
                    b.charge(0, 16 * (recipe_seeds.len().max(1).ilog2() as u64 + 1))?;
                    let origin = recipe_seeds.get(&path.id).copied().ok_or_else(|| {
                        p::error("bridge_provenance", "Seed lacks its source recipe")
                    })?;
                    if Some(origin.seed_kind) != *seed_kind {
                        return Err(p::error(
                            "bridge_provenance",
                            "Circular root kind differs from exact source-replayed recipe",
                        ));
                    }
                    let index = origin.recipe_index;
                    let recipe = foundation.bridge_foundations.get(index).ok_or_else(|| {
                        p::error("bridge_provenance", "Circular recipe index is out of range")
                    })?;
                    b.charge(32, 1)?;
                    if recipe.object_id != path.object_id
                        || path.stratum.id != format!("layer:{}", recipe.layer_index)
                    {
                        return Err(p::error(
                            "bridge_provenance",
                            "Circular source recipe differs from path object or slab",
                        ));
                    }
                    let diameter = recipe.policy.diameter_mm;
                    let area = std::f64::consts::PI * diameter * diameter / 4.;
                    if path.role != d::ExtrusionRole::Bridge
                        || path.tool != 0
                        || path.bead.width_mm != diameter
                        || path.bead.height_mm != diameter
                        || path.bead.cross_section
                            != (d::CrossSection::DeclaredArea { area_mm2: area })
                        || bridge_paths.as_slice() != [path.id.clone()]
                    {
                        return Err(p::error(
                            "bridge_geometry",
                            "Seed must retain its actual circular area, diameter and own ancestry",
                        ));
                    }
                    seeds.insert(
                        path.id.clone(),
                        BridgeSeedProcess {
                            kind,
                            path_sha256: hash_b(path, b)?,
                            generation_sha256: recipe.generation_sha256.clone(),
                            recipe_index: index,
                            diameter_mm: diameter,
                            nominal_area_mm2: area,
                            desired_volume_mm3: path.desired_volume_mm3,
                            fixed_feed_mm_s: super::contact::quantized_feed_mm_s(
                                50_f64.min(14. / area),
                            )
                            .map_err(map)?,
                        },
                    );
                } else {
                    if seed_kind.is_some() {
                        return Err(p::error(
                            "bridge_ancestry",
                            "A prior-width descendant cannot impersonate a circular seed",
                        ));
                    }
                    if path.role == d::ExtrusionRole::Bridge {
                        return Err(p::error(
                            "bridge_geometry",
                            "Circular seed cannot masquerade as an ordinary descendant",
                        ));
                    }
                    dependents.insert(
                        path.id.clone(),
                        BridgeDependentProcess {
                            path_sha256: hash_b(path, b)?,
                            bridge_paths: bridge_paths.clone(),
                            contact_paths: contact_paths.clone(),
                        },
                    );
                }
            }
            f::ModelRoot::BedPlane | f::ModelRoot::PriorModelDeposition { .. } => {
                if path.role == d::ExtrusionRole::Bridge {
                    return Err(p::error(
                        "bridge_provenance",
                        "Circular role has no source-replayed anchor or full-footprint junction recipe",
                    ));
                }
            }
            _ => {
                return Err(p::error(
                    "bridge_process_scope",
                    "Unsupported or pending-contact foundation is not resolved by a bridge process",
                ));
            }
        }
    }
    if seeds.is_empty()
        || seeds.len() != recipe_seeds.len()
        || intent
            .paths
            .values()
            .filter(|p| p.role == d::ExtrusionRole::Bridge)
            .count()
            != seeds.len()
        || dependents
            .values()
            .any(|v| v.bridge_paths.iter().any(|id| !seeds.contains_key(id)))
    {
        return Err(p::error(
            "bridge_ancestry",
            "Every circular path and pending ancestor must be bound exactly once",
        ));
    }
    if foundation
        .pins
        .iter()
        .any(|r| matches!(r.root, f::PinRoot::Unsupported { .. }))
    {
        return Err(p::error(
            "unsupported_foundation",
            "Unsupported pins remain unsupported",
        ));
    }
    let mut result=BridgeProcessBinding{schema:"3dp/explicit-circular-bridge-process/1".into(),sha256:String::new(),implementation_sha256:implementation_sha256(),deposition_sha256:intent.sha256.clone(),request_sha256:intent.manufacturing.request_sha256().into(),candidate_sha256:intent.manufacturing.candidate_sha256().into(),foundation_sha256:foundation.sha256.clone(),material,reference_sha256:super::machine::Q2_REFERENCE_SHA256.into(),seeds,dependents,scope:"Explicit native circular candidate: desired pi*d^2/4 line volume, FS00 anchored rows and independently full-footprint-supported junctions retained; captured bridge-role speed/fans and common .98 material conversion only. Captured thick_bridges=0 uses rounded flow; thick diameter would be nozzle*sqrt(bridge_flow), not this candidate. No source spacing/generator, nozzle compatibility, sag, strength or physical equivalence claim. Pending descendants retain their original bead/feed with explicit bridge prerequisites.".into()};
    result.sha256 = hash_b(&result, b)?;
    Ok(result)
}

pub(super) fn seed<'a>(options: &'a ProcessOptions, id: &str) -> Option<&'a BridgeSeedProcess> {
    options.bridge_process.as_ref()?.seeds.get(id)
}
pub(super) fn attribution(options: &ProcessOptions, id: &str) -> Option<ProcessAttribution> {
    let binding = options.bridge_process.as_ref()?;
    let kind = if let Some(seed) = binding.seeds.get(id) {
        seed.kind.clone()
    } else if binding.dependents.contains_key(id) {
        NativeProcessKind::BridgeDependent
    } else {
        NativeProcessKind::Ordinary
    };
    Some(ProcessAttribution {
        binding_sha256: binding.sha256.clone(),
        path_id: id.into(),
        kind,
    })
}

// The same representation-only criterion as fill::bridge::exact_tick. This is
// NOT a mm allowance. Parsed bytes must equal the canonical grid coordinate;
// subsequent complete geometry replay still proves actual support.
fn canonical_point(point: d::PointMm, q: &p::Quantizer) -> p::Result<d::PointMm> {
    let mut xyz = [0.; 3];
    for (axis, value) in point.0.into_iter().enumerate() {
        let tick = q.tick(value)?;
        let canonical = q.mm(tick);
        if (value - canonical).abs() > 4. * f64::EPSILON * value.abs().max(canonical.abs()).max(1.)
            || format!("{value:.6}").parse::<f64>().ok() != Some(canonical)
        {
            return Err(p::error(
                "bridge_formatter",
                "Circular process requires representation-exact source grid coordinates that survive six-decimal emission",
            ));
        }
        xyz[axis] = canonical;
    }
    Ok(d::PointMm(xyz))
}
fn rehash_plan(plan: &mut d::DepositionPlan, b: &mut p::WorkBudget) -> p::Result<()> {
    plan.sha256 = hash_b(
        &(
            &plan.schema,
            &plan.manufacturing_request_sha256,
            plan.manufacturing
                .single()
                .map_err(|e| p::error(&e.code, e.message))?,
            &plan.objects,
            &plan.features,
            &plan.paths,
            &plan.dependencies,
            &plan.auxiliary,
            &plan.purposes,
        ),
        b,
    )?;
    Ok(())
}

/// The independently parsed trajectory is rebuilt and re-proved. Generation
/// namespaces may change with canonical f64 representation of prior rows. A
/// geometry-checked bijection changes audit-view names only, never emitted paths.
pub(super) fn reopen_foundation(
    plan: &ExecutionPlan,
    observed: &[d::Event],
    limits: &d::Limits,
) -> Result<serde_json::Value, LoweringFailure> {
    let Some(binding) = &plan.options.bridge_process else {
        return Ok(serde_json::Value::Null);
    };
    let scheduled = plan.options.native_schedule.as_ref().ok_or_else(|| {
        fail(
            "bridge_schedule",
            "Circular process requires its actual timed native schedule",
        )
    })?;
    let d::ScheduleSource::Native { intent } = &plan.schedule.source else {
        return Err(fail(
            "not_native_intent",
            "Bridge audit requires native intent",
        ));
    };
    let mut budget = p::WorkBudget::new(&intent.manufacturing.resources()).map_err(lower)?;
    m::validation_reads::with_budget(
        intent.manufacturing.resources().max_input_bytes,
        &mut budget,
        |b| reopen_inner(plan, observed, binding, scheduled, intent, limits, b),
    )
    .map_err(lower)
}
fn reopen_inner(
    plan: &ExecutionPlan,
    observed: &[d::Event],
    binding: &BridgeProcessBinding,
    scheduled: &ns::NativeSchedule,
    intent: &d::DepositionPlan,
    limits: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<serde_json::Value> {
    binding
        .verify(intent, &scheduled.foundation, &plan.machine, limits, b)
        .map_err(map)?;
    // Reconstruct every actual span and reprove all bridge ancestry first.
    // Original intent clones, observed-row copies, per-recipe proofs, and
    // classification scratch die before constructing the final JSON tree.
    // The budget reserves no bytes (planar::budget), so the proof is not
    // serialized a second time to size a reservation.
    let proof = b.temporary(|b| {
        let proof = reprove_geometry(plan, observed, binding, scheduled, intent, limits, b)?;
        Ok((proof, 0))
    })?;
    // Both typed proof and final JSON are live during conversion. Reserve the
    // additional tree with the unchanged metadata factor, plus fixed labels.
    b.metadata(&proof)?;
    b.charge(4096, 1)?;
    Ok(
        json!({"state":"explicit_circular_candidate_reproved","original_intent_sha256":intent.sha256,
        "emitted_geometry_sha256":proof.emitted_geometry_sha256,"foundation":proof.foundation,
        "seed_id_bijection":proof.seed_id_bijection,
        "maximum_formatter_representation_displacement_mm":proof.maximum_formatter_representation_displacement_mm,
        "scope":"Actual canonical-grid emitted trajectory independently re-rooted against actual prior deposited paths; original complete intent and material retained. This is nominal geometry/process evidence, not captured flow parity or physical bridge qualification."}),
    )
}

#[derive(Serialize)]
struct ReprovedGeometry {
    emitted_geometry_sha256: String,
    foundation: f::FoundationReport,
    seed_id_bijection: BTreeMap<String, String>,
    maximum_formatter_representation_displacement_mm: f64,
}

// Count without allocating another JSON representation. This bound uses the
// same 16x factor as WorkBudget::metadata and cannot exceed storage already
// admitted while producing the typed result. Only dead memory is released;
// serialization work, input reads, cancellation and deadline remain cumulative.
fn reprove_geometry(
    plan: &ExecutionPlan,
    observed: &[d::Event],
    binding: &BridgeProcessBinding,
    scheduled: &ns::NativeSchedule,
    intent: &d::DepositionPlan,
    limits: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<ReprovedGeometry> {
    let q = p::Quantizer::new(&scheduled.foundation.policy.accuracy)?;
    b.metadata(intent)?;
    b.metadata(&observed)?;
    let mut actual = intent.clone();
    // Generation purpose was checked on original immutable intent above.
    // This is only an actual-byte geometry proof, not a new editable product.
    actual.purposes = None;
    let mut rows = Vec::new();
    let mut sources = Vec::new();
    let mut seen = BTreeSet::new();
    let mut maximum_displacement = 0_f64;
    for (event, origin) in observed.iter().zip(&plan.origins) {
        if origin.phase != Phase::Deposition {
            continue;
        }
        b.charge(256, 1)?;
        let id = origin
            .native_path
            .as_ref()
            .ok_or_else(|| p::error("bridge_origin", "Missing native path"))?;
        let index = origin
            .native_span
            .ok_or_else(|| p::error("bridge_origin", "Missing native span"))?;
        let path = intent
            .paths
            .get(id)
            .ok_or_else(|| p::error("bridge_origin", "Unknown native path"))?;
        if event.spans.len() != 1
            || index + 1 >= path.points.len()
            || !seen.insert((id.clone(), index))
        {
            return Err(p::error(
                "bridge_origin",
                "Missing or duplicate actual deposition span",
            ));
        }
        for (source, parsed) in [
            (path.points[index], event.spans[0].start),
            (path.points[index + 1], event.spans[0].end),
        ] {
            if parsed != canonical_point(source, &q)? {
                return Err(p::error(
                    "bridge_formatter",
                    "Parsed bridge/ancestor geometry is not the exact admitted grid representation",
                ));
            }
            maximum_displacement = maximum_displacement.max(distance(source, parsed));
        }
        let target = actual.paths.get_mut(id).unwrap();
        if index > 0 && target.points[index] != event.spans[0].start {
            return Err(p::error(
                "bridge_geometry",
                "Parsed trajectory is discontinuous",
            ));
        }
        target.points[index] = event.spans[0].start;
        target.points[index + 1] = event.spans[0].end;
        if let Some(seed) = binding.seeds.get(id) {
            // Independent area/feed arithmetic, not the production feed helper.
            let circle = std::f64::consts::PI * path.bead.width_mm.powi(2) / 4.;
            let feed = format!("{:.6}", 50_f64.min(14. / circle) * 60.)
                .parse::<f64>()
                .unwrap()
                / 60.;
            // Independent association pi*(d*d)/4 differs by an ulp from
            // the producer's (pi*d)*d/4. Four eps bounds these positive
            // products; this is an area-arithmetic bound, not XY tolerance.
            if event.feed_mm_s != Some(feed)
                || (seed.nominal_area_mm2 - circle).abs() > 4. * f64::EPSILON * circle
            {
                return Err(p::error(
                    "bridge_feed",
                    "Actual fixed circular-bridge feed/area differs",
                ));
            }
            let commanded = event
                .volumes
                .commanded_mm3
                .ok_or_else(|| p::error("bridge_volume", "Missing actual actuator volume"))?;
            let desired = distance(event.spans[0].start, event.spans[0].end) * circle;
            let filament = std::f64::consts::PI * 1.75_f64.powi(2) / 4.;
            // Nine-decimal E plus admitted formatter movement, never an
            // alternate flow factor. General byte audit checks original
            // desired volume separately for ordinary and bridge paths.
            let native_length = distance(path.points[index], path.points[index + 1]);
            let tolerance = filament * 1.01e-9
                + (native_length - distance(event.spans[0].start, event.spans[0].end)).abs()
                    * circle
                    * 0.98;
            if (commanded - desired * 0.98).abs() > tolerance {
                return Err(p::error(
                    "bridge_volume",
                    "Actual E does not implement circular line volume times shared material ratio once",
                ));
            }
        }
        rows.push(event.clone());
        sources.push((id.clone(), index));
    }
    if seen.len()
        != intent
            .paths
            .values()
            .map(|p| p.points.len() - 1)
            .sum::<usize>()
    {
        return Err(p::error(
            "bridge_geometry",
            "Emitted proof must retain every original path span",
        ));
    }
    d::attribute_events(&mut rows, &intent.objects, &intent.features, limits)
        .map_err(|e| p::error(&e.code, e.message))?;
    for (event, (id, index)) in rows.iter().zip(&sources) {
        actual.paths.get_mut(id).unwrap().memberships[*index] = event.spans[0].memberships.clone();
    }
    for path in actual.paths.values_mut() {
        path.desired_volume_mm3 = path
            .points
            .windows(2)
            .map(|s| distance(s[0], s[1]))
            .sum::<f64>()
            * d::bead_area(&path.bead).map_err(|e| p::error(&e.code, e.message))?;
    }
    rehash_plan(&mut actual, b)?;
    actual
        .validate_with_budget(limits, b)
        .map_err(|e| p::error(&e.code, e.message))?;
    let mut regenerated = Vec::new();
    let mut renames = BTreeMap::new();
    for (recipe_index, recipe) in scheduled.foundation.bridge_foundations.iter().enumerate() {
        b.metadata(&actual)?;
        let mut prior = actual.clone();
        prior
            .paths
            .retain(|id, _| recipe.previous_path_ids.binary_search(id).is_ok());
        prior.dependencies = recipe.previous_dependencies.clone();
        rehash_plan(&mut prior, b)?;
        let proof = f::classify(
            &prior,
            &recipe.previous_foundation_selection,
            &recipe.policy.accuracy,
            limits,
            b,
        )?;
        let generated = fill::generate_bridges(
            &prior,
            &proof,
            &recipe.object_id,
            recipe.layer_index,
            &recipe.target,
            &recipe.policy,
            limits,
            b,
        )?;
        let originals = binding
            .seeds
            .iter()
            .filter(|(_, s)| s.recipe_index == recipe_index)
            .map(|(id, _)| id)
            .collect::<Vec<_>>();
        if generated.paths.len() + generated.junction_paths.len() != originals.len() {
            return Err(p::error(
                "emitted_bridge_foundation",
                "Actual prior beads changed the complete generated circular path set",
            ));
        }
        for (row, expected_kind) in generated
            .paths
            .iter()
            .map(|p| (p, NativeProcessKind::AnchoredBridge))
            .chain(
                generated
                    .junction_paths
                    .iter()
                    .map(|p| (p, NativeProcessKind::SupportedJunction)),
            )
        {
            b.charge(1024, originals.len() as u64)?;
            let matches = originals
                .iter()
                .filter(|id| {
                    if binding
                        .seeds
                        .get(**id)
                        .is_none_or(|seed| seed.kind != expected_kind)
                    {
                        return false;
                    }
                    let p = &actual.paths[**id];
                    p.points == row.points
                        && p.bead == row.bead
                        && p.stratum == row.stratum
                        && p.object_id == row.object_id
                        && p.material_id == row.material_id
                        && p.tool == row.tool
                        && p.role == row.role
                        && p.memberships == row.memberships
                })
                .collect::<Vec<_>>();
            if matches.len() != 1 {
                return Err(p::error(
                    "emitted_bridge_foundation",
                    "Regenerated circular geometry has no exact unique emitted row or junction",
                ));
            }
            let old = (**matches[0]).clone();
            if renames.insert(old.clone(), row.id.clone()).is_some() {
                return Err(p::error(
                    "emitted_bridge_foundation",
                    "Generated row mapped twice",
                ));
            }
            let actual_row = actual.paths.get_mut(&old).unwrap();
            if (actual_row.desired_volume_mm3 - row.desired_volume_mm3).abs()
                > 64. * f64::EPSILON * row.desired_volume_mm3.max(1.)
            {
                return Err(p::error(
                    "emitted_bridge_volume",
                    "Canonical regenerated circular line integral differs",
                ));
            }
            // Same coordinates and area, with the producer's exact integer
            // length expression, required for its independently replayed
            // recipe. Parsed line volume/E was checked separately above.
            actual_row.desired_volume_mm3 = row.desired_volume_mm3;
        }
        let new_recipe = fill::BridgeFoundation::new(&prior, &proof, &generated, limits, b)?;
        regenerated.push(new_recipe);
    }
    let mut changed = BTreeMap::new();
    for (id, mut path) in std::mem::take(&mut actual.paths) {
        let id = renames.get(&id).cloned().unwrap_or(id);
        path.id = id.clone();
        if changed.insert(id, path).is_some() {
            return Err(p::error(
                "bridge_origin",
                "Regenerated seed namespace collides with another path",
            ));
        }
    }
    actual.paths = changed;
    for edge in &mut actual.dependencies {
        if let Some(id) = renames.get(&edge.before) {
            edge.before = id.clone();
        }
        if let Some(id) = renames.get(&edge.after) {
            edge.after = id.clone();
        }
    }
    rehash_plan(&mut actual, b)?;
    let ids = actual.paths.keys().cloned().collect::<Vec<_>>();
    let complete = f::classify_with_bridges(
        &actual,
        &ids,
        &scheduled.foundation.policy.accuracy,
        &regenerated,
        limits,
        b,
    )?;
    // Recheck complete actual geometry, not merely the equality of ticks.
    let actual_process = derive_verified(&actual, &complete, limits, b)?;
    if actual_process.seeds.len() != binding.seeds.len()
        || actual_process.dependents.len() != binding.dependents.len()
    {
        return Err(p::error(
            "emitted_bridge_foundation",
            "Actual emitted bridge ancestry changed",
        ));
    }
    for (id, old) in &binding.seeds {
        let new_id = renames.get(id).unwrap_or(id);
        let new = actual_process.seeds.get(new_id).ok_or_else(|| {
            p::error(
                "emitted_bridge_foundation",
                "Replayed circular seed disappeared",
            )
        })?;
        if new.kind != old.kind {
            return Err(p::error(
                "emitted_bridge_foundation",
                "Anchored row and supported junction process kinds differ after emission",
            ));
        }
    }
    for (id, old) in &binding.dependents {
        let new = actual_process.dependents.get(id).ok_or_else(|| {
            p::error(
                "emitted_bridge_foundation",
                "Pending descendant disappeared",
            )
        })?;
        let mut expected = old
            .bridge_paths
            .iter()
            .map(|id| renames.get(id).cloned().unwrap_or_else(|| id.clone()))
            .collect::<Vec<_>>();
        expected.sort();
        if expected != new.bridge_paths || old.contact_paths != new.contact_paths {
            return Err(p::error(
                "emitted_bridge_foundation",
                "Actual pending ancestry changed",
            ));
        }
    }
    let mut positions = BTreeMap::new();
    for (i, e) in plan.schedule.events.iter().enumerate() {
        positions.insert(renames.get(&e.id).unwrap_or(&e.id).clone(), i);
    }
    for edge in &complete.dependencies {
        if positions
            .get(&edge.before)
            .zip(positions.get(&edge.after))
            .is_none_or(|(a, z)| a >= z)
        {
            return Err(p::error(
                "emitted_bridge_order",
                "Actual anchor/descendant prerequisite is absent from emitted deposition order",
            ));
        }
    }
    Ok(ReprovedGeometry {
        emitted_geometry_sha256: actual.sha256,
        foundation: complete,
        seed_id_bijection: renames,
        maximum_formatter_representation_displacement_mm: maximum_displacement,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatter_accepts_original_fixture_representation_but_not_real_displacement() {
        let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
        let raw = 100.44 + 7_f64 * 0.28;
        assert_ne!(raw, 102.4); // exact original rectangle_paths expression
        assert_eq!(
            canonical_point(d::PointMm([raw, 100.16, 6.12]), &q).unwrap(),
            d::PointMm([102.4, 100.16, 6.12])
        );
        for displacement in [1e-7, 1e-6, 4e-6] {
            assert_eq!(
                canonical_point(d::PointMm([102.4 + displacement, 100.16, 6.12]), &q)
                    .unwrap_err()
                    .code,
                "bridge_formatter"
            );
        }
    }
    #[test]
    fn independent_circle_area_bound_covers_association_only_not_changed_flow() {
        let diameter = 0.16_f64;
        let producer = std::f64::consts::PI * diameter * diameter / 4.;
        let independent = std::f64::consts::PI * diameter.powi(2) / 4.;
        assert_ne!(producer, independent);
        let bound = 4. * f64::EPSILON * independent;
        assert!((producer - independent).abs() <= bound);
        assert!((producer * 0.98 - independent).abs() > bound);
        assert!((producer * 0.98 * 0.98 - independent).abs() > bound);
    }
}
