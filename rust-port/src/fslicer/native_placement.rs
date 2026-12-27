//! Explicit rigid build placement of a complete existing manufacturing group.
//! Finished targets and relative model/pin poses stay fixed. The result is the
//! ordinary FrozenPlan: callers still run full native composition and its gates.
//! This is not independent finished-part packing or physical qualification.
use crate::{evidence, lowering as l, manufacturing as m, native_slice as n, planar as p};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildPose {
    /// Proper Z rotation, exactly 0, 1, 2 or 3 quarter turns about plate origin.
    pub quarter_turns_z: u8,
    /// Translation in plate axes, applied after rotation. Z never changes.
    pub translation_xy_mm: [f64; 2],
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementDomain {
    pub source_request_sha256: String,
    pub source_plan_sha256: String,
    pub source_candidate_sha256: String,
    pub accuracy: p::AccuracyPolicy,
    /// Exact IDs of plate-frame travel protections which stay machine-fixed.
    pub machine_fixed_protected_surface_ids: Vec<String>,
    /// Explicit caller-authorized build choices, bounded by original resources.
    /// This does not authorize changes to geometry or the finished target.
    pub allowed: Vec<BuildPose>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacedPlan {
    schema: String,
    implementation_sha256: String,
    source_candidate_sha256: String,
    domain_sha256: String,
    choice_index: usize,
    pose: BuildPose,
    frozen: m::FrozenPlan,
}
impl PlacedPlan {
    pub(crate) fn into_frozen(self) -> m::FrozenPlan {
        self.frozen
    }
    pub fn pose(&self) -> &BuildPose {
        &self.pose
    }
    pub fn source_candidate_sha256(&self) -> &str {
        &self.source_candidate_sha256
    }
    pub fn domain_sha256(&self) -> &str {
        &self.domain_sha256
    }
}
/// Crate version identity of the placement stage; no source text is hashed.
fn implementation() -> String {
    evidence::implementation_identity("native_placement")
}
fn invalid(message: &str) -> n::NativeFailure {
    m::ManufacturingFailure {
        code: "placement_domain".into(), message: message.into(), exit_code: 2,
        hint: "Declare finite distinct rigid build choices for this exact source candidate within its original candidate budget.".into(),
    }.into()
}
fn validate_domain(
    source: &m::FrozenPlan,
    domain: &PlacementDomain,
    index: usize,
    b: &mut p::WorkBudget,
) -> n::Result<()> {
    b.checkpoint()?;
    if source.request().generated_support().is_some() {
        return Err(p::error("unsupported_placement_scope",
            "Generated support placement requires origin-preserving transforms; its provenance cannot be dropped").into());
    }
    if domain.source_candidate_sha256 != source.candidate_sha256()
        || domain.source_request_sha256 != source.request_sha256()
        || domain.source_plan_sha256 != source.plan_sha256()
    {
        return Err(p::error(
            "stale_hash",
            "Placement domain belongs to a different source candidate",
        )
        .into());
    }
    if domain.allowed.is_empty()
        || domain.allowed.len() as u64
            > u64::from(source.request().declaration().resources.max_candidates)
        || index >= domain.allowed.len()
    {
        return Err(invalid(
            "Placement choices are empty, exceed max_candidates, or the selected index is absent",
        ));
    }
    let q = p::Quantizer::new(&domain.accuracy)?;
    for (i, id) in domain
        .machine_fixed_protected_surface_ids
        .iter()
        .enumerate()
    {
        b.charge(0, i as u64 + 1)?;
        if id.trim().is_empty() || domain.machine_fixed_protected_surface_ids[..i].contains(id) {
            return Err(invalid(
                "Machine-fixed protection IDs must be nonempty and distinct",
            ));
        }
    }
    for (i, pose) in domain.allowed.iter().enumerate() {
        b.charge(0, 1)?;
        if pose.quarter_turns_z > 3 || !pose.translation_xy_mm.iter().all(|v| v.is_finite()) {
            return Err(invalid(
                "Only finite XY translations and 0..=3 quarter turns are supported",
            ));
        }
        for &mm in &pose.translation_xy_mm {
            if q.mm(q.tick(mm)?) != mm {
                return Err(invalid(
                    "Build translation is not on the unchanged accuracy tick grid",
                ));
            }
        }
        for previous in &domain.allowed[..i] {
            b.charge(0, 1)?;
            if previous == pose {
                return Err(invalid(
                    "Repeated placement choice (including signed-zero aliases)",
                ));
            }
        }
    }
    Ok(())
}
/// Error-free TwoSum residual tests exact representability, not a tolerance.
/// Refusing a lossy coefficient preserves the common exact rigid transform of
/// every original object, including when different initial translations exist.
fn exact_add(a: f64, b: f64) -> p::Result<f64> {
    let sum = a + b;
    if !sum.is_finite() {
        return Err(p::error(
            "placement_transform",
            "Build translation overflows",
        ));
    }
    let bv = sum - a;
    let av = sum - bv;
    let residual = (a - av) + (b - bv);
    if !bv.is_finite() || !av.is_finite() || residual != 0. {
        return Err(p::error(
            "placement_transform",
            "Build translation is not exactly representable; no implicit rounding of relative poses",
        ));
    }
    Ok(if sum == 0. { 0. } else { sum })
}
fn transform(old: m::Transform, pose: &BuildPose) -> p::Result<m::Transform> {
    if pose.quarter_turns_z == 0 && pose.translation_xy_mm == [0.; 2] {
        return Ok(old);
    }
    let mut matrix = old;
    let negate = |row: [f64; 4]| row.map(|v| if v == 0. { 0. } else { -v });
    (matrix[0], matrix[1]) = match pose.quarter_turns_z {
        0 => (old[0], old[1]),
        1 => (negate(old[1]), old[0]),
        2 => (negate(old[0]), negate(old[1])),
        3 => (old[1], negate(old[0])),
        _ => return Err(p::error("placement_transform", "Unsupported quarter turn")),
    };
    for axis in 0..2 {
        matrix[axis][3] = exact_add(matrix[axis][3], pose.translation_xy_mm[axis])?;
    }
    Ok(matrix)
}
fn derive(
    workspace: &Path,
    source: &m::FrozenPlan,
    domain: &PlacementDomain,
    index: usize,
    b: &mut p::WorkBudget,
) -> p::Result<PlacedPlan> {
    use m::validation_reads as reads;
    reads::source_stage(source, b, || {
        source.verify().map_err(|e| p::error(&e.code, e.message))
    })?;
    let domain_sha256 = m::canonical_hash_bounded(domain, b)?;
    let pose = &domain.allowed[index];
    // Charge the declaration before cloning. Every variable-size field remains
    // unchanged; transform matrices have the same fixed shape and capacity.
    b.metadata(source.request().declaration())?;
    let mut declaration = source.request().declaration().clone();
    for object in &mut declaration.objects {
        b.charge(0, 1)?;
        object.geometry.part_to_plate = transform(object.geometry.part_to_plate, pose)?;
    }
    for feature in &mut declaration.features {
        b.charge(0, 1)?;
        if let m::FeatureMapping::Direct { geometry, .. } = &mut feature.mapping {
            geometry.part_to_plate = transform(geometry.part_to_plate, pose)?;
        }
    }
    // Input includes the full old plan AND the actual new declaration: new
    // coordinate spellings and all existing provenance are covered up front.
    // freeze independently reopens source records and recomputes mapped corners,
    // target/request/plan/candidate identities. It never receives old paths.
    let frozen = reads::source_stage_retained(&(source, &declaration), b, || {
        m::freeze(workspace, declaration.clone()).map_err(|e| p::error(&e.code, e.message))
    })?;
    if frozen.request().declaration() != &declaration
        || frozen.request().unresolved() != source.request().unresolved()
        || frozen.request().source_binding() != source.request().source_binding()
        || frozen.request().declaration().finished_target
            != source.request().declaration().finished_target
        || frozen.plan().target_sha256() != source.plan().target_sha256()
    {
        return Err(p::error(
            "stale_hash",
            "Placement changed source binding or finished target",
        ));
    }
    check_features(source, &frozen, pose, &domain.accuracy, b)?;
    b.temporary(|b| {
        let old = p::section_plan_with_policy(
            source,
            &domain.accuracy,
            p::SectionPolicy::DeclaredPinContacts,
            b,
        )?;
        let new = p::section_plan_with_policy(
            &frozen,
            &domain.accuracy,
            p::SectionPolicy::DeclaredPinContacts,
            b,
        )?;
        check_sections(&old, &new, pose, &domain.accuracy, b)?;
        drop((old, new));
        Ok(((), 0))
    })?;
    b.charge(4096, 1)?; // fixed-shape record plus three owned SHA-256 strings
    Ok(PlacedPlan {
        schema: "3dp/native-placement/1".into(),
        implementation_sha256: implementation(),
        source_candidate_sha256: source.candidate_sha256().into(),
        domain_sha256,
        choice_index: index,
        pose: pose.clone(),
        frozen,
    })
}
/// Derive one explicitly allowed placement of ALL original manufacturing objects.
/// No file is written. A placed plan still requires full native compose/audit;
/// this operation never marks a candidate feasible or clears a physical gate.
/// Machine obstacles, startup occupancy, parks and plate-frame protected regions
/// stay in the separately supplied machine/scheduler policy, never rotate here.
pub fn derive_placement(
    workspace: &Path,
    source: &m::FrozenPlan,
    domain: &PlacementDomain,
    choice_index: usize,
    budget: &mut p::WorkBudget,
) -> n::Result<PlacedPlan> {
    validate_domain(source, domain, choice_index, budget)?;
    Ok(m::validation_reads::with_budget(
        source.request().declaration().resources.max_input_bytes,
        budget,
        |b| {
            b.temporary(|b| {
                let placed = derive(workspace, source, domain, choice_index, b)?;
                // Full output is retained, including all new FrozenPlan storage.
                // Measure without creating another JSON tree or document buffer.
                let retained = retained(&placed, b)?;
                Ok((placed, retained))
            })
        },
    )?)
}
/// Reconstruct from the unchanged source and explicit choice domain, then compare
/// the entire actual object/feature/target/source-bound frozen result. Serialized
/// private fields alone never establish authority; altered placements are refused.
pub fn verify_placement(
    workspace: &Path,
    source: &m::FrozenPlan,
    domain: &PlacementDomain,
    placed: &PlacedPlan,
    budget: &mut p::WorkBudget,
) -> n::Result<()> {
    validate_domain(source, domain, placed.choice_index, budget)?;
    Ok(m::validation_reads::with_budget(
        source.request().declaration().resources.max_input_bytes,
        budget,
        |b| {
            b.temporary(|b| {
                let expected = derive(workspace, source, domain, placed.choice_index, b)?;
                if &expected != placed {
                    return Err(p::error(
                        "stale_hash",
                        "Placed plan differs from complete source-bound rigid derivation",
                    ));
                }
                drop(expected);
                Ok(((), 0))
            })
        },
    )?)
}
pub(crate) fn retained(value: &impl Serialize, b: &mut p::WorkBudget) -> p::Result<u64> {
    struct Counter<'a> {
        bytes: u64,
        b: &'a mut p::WorkBudget,
    }
    impl std::io::Write for Counter<'_> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.b
                .charge(0, data.len() as u64 / 64 + 1)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            self.bytes = self
                .bytes
                .checked_add(data.len() as u64)
                .ok_or_else(|| std::io::Error::other("Placement size overflow"))?;
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Counter { bytes: 0, b };
    let result = serde_json::to_writer(&mut count, value);
    count.b.checkpoint()?;
    result.map_err(|e| p::error("resource_budget", e.to_string()))?;
    count
        .bytes
        .checked_mul(16)
        .ok_or_else(|| p::error("resource_budget", "Placement size overflow"))
}

fn moved_point(point: [f64; 3], pose: &BuildPose) -> p::Result<[f64; 3]> {
    if pose.quarter_turns_z == 0 && pose.translation_xy_mm == [0.; 2] {
        return Ok(point);
    }
    let [x, y, z] = point;
    let xy = match pose.quarter_turns_z {
        0 => [x, y],
        1 => [-y, x],
        2 => [-x, -y],
        3 => [y, -x],
        _ => return Err(p::error("placement_transform", "Unsupported quarter turn")),
    };
    Ok([
        exact_add(xy[0], pose.translation_xy_mm[0])?,
        exact_add(xy[1], pose.translation_xy_mm[1])?,
        z,
    ])
}
fn moved_tick(point: p::Point, pose: &BuildPose, q: &p::Quantizer) -> p::Result<p::Point> {
    q.check_point(point)?;
    let p::Point { x, y } = point;
    let xy = match pose.quarter_turns_z {
        0 => [x, y],
        1 => [-y, x],
        2 => [-x, -y],
        3 => [y, -x],
        _ => return Err(p::error("placement_transform", "Unsupported quarter turn")),
    };
    let result = p::Point {
        x: xy[0]
            .checked_add(q.tick(pose.translation_xy_mm[0])?)
            .ok_or_else(|| p::error("coordinate_range", "Placement tick overflow"))?,
        y: xy[1]
            .checked_add(q.tick(pose.translation_xy_mm[1])?)
            .ok_or_else(|| p::error("coordinate_range", "Placement tick overflow"))?,
    };
    q.check_point(result)?;
    Ok(result)
}
fn check_features(
    source: &m::FrozenPlan,
    placed: &m::FrozenPlan,
    pose: &BuildPose,
    accuracy: &p::AccuracyPolicy,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    let old = source.request().mapped_bounds();
    let new = placed.request().mapped_bounds();
    if old.len() != new.len() {
        return Err(p::error(
            "placement_feature",
            "Mapped feature count changed",
        ));
    }
    let q = p::Quantizer::new(accuracy)?;
    for (old, new) in old.iter().zip(new) {
        if old.feature_id != new.feature_id {
            return Err(p::error(
                "placement_feature",
                "Mapped feature identity changed",
            ));
        }
        for (old, new) in old.plate_corners_mm.iter().zip(&new.plate_corners_mm) {
            b.charge(0, 1)?;
            let expected = moved_point(*old, pose)?;
            let old_tick = q.point([old[0], old[1]])?;
            let new_tick = q.point([new[0], new[1]])?;
            if expected.map(f64::to_bits) != new.map(f64::to_bits)
                || moved_tick(old_tick, pose, &q)? != new_tick
                || q.tick(old[2])? != q.tick(new[2])?
            {
                return Err(p::error(
                    "placement_feature",
                    "Mapped corner differs from exact rigid binary64/tick transform",
                ));
            }
        }
    }
    Ok(())
}
fn canonical_regions(regions: &mut [p::Region], b: &mut p::WorkBudget) -> p::Result<()> {
    for region in regions.iter_mut() {
        for ring in std::iter::once(&mut region.outer).chain(region.holes.iter_mut()) {
            b.charge(0, ring.points.len() as u64 + 1)?;
            if let Some((index, _)) = ring.points.iter().enumerate().min_by_key(|(_, p)| **p) {
                ring.points.rotate_left(index);
            }
        }
        b.charge(
            0,
            (region.holes.len() as u64).saturating_mul(usize::BITS as u64),
        )?;
        region
            .holes
            .sort_unstable_by(|a, b| a.points.cmp(&b.points));
    }
    b.charge(0, (regions.len() as u64).saturating_mul(usize::BITS as u64))?;
    regions.sort_unstable_by(|a, b| a.outer.points.cmp(&b.outer.points));
    Ok(())
}
fn check_polygons(
    old: &p::PolygonSet,
    new: &p::PolygonSet,
    pose: &BuildPose,
    accuracy: &p::AccuracyPolicy,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    let q = p::Quantizer::new(accuracy)?;
    if old.quantum_mm != accuracy.quantum_mm || new.quantum_mm != accuracy.quantum_mm {
        return Err(p::error("placement_sections", "Section tick grid changed"));
    }
    b.temporary(|b| {
        b.metadata(&(old, new))?;
        let mut expected = old.regions.clone();
        let mut actual = new.regions.clone();
        for region in &mut expected {
            for ring in std::iter::once(&mut region.outer).chain(region.holes.iter_mut()) {
                for point in &mut ring.points {
                    b.charge(0, 1)?;
                    *point = moved_tick(*point, pose, &q)?;
                }
            }
        }
        canonical_regions(&mut expected, b)?;
        canonical_regions(&mut actual, b)?;
        if expected != actual
            || !old.generated_hole_contacts.is_empty()
            || !new.generated_hole_contacts.is_empty()
        {
            return Err(p::error(
                "placement_sections",
                "Complete source section differs from exact rigid tick transform",
            ));
        }
        Ok(((), 0))
    })
}
fn check_sections(
    old: &p::SectionedPlan,
    new: &p::SectionedPlan,
    pose: &BuildPose,
    accuracy: &p::AccuracyPolicy,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    if old.slabs != new.slabs
        || old.source_extents != new.source_extents
        || old.section_policy != new.section_policy
        || old.objects.len() != new.objects.len()
        || old.layer_policy != new.layer_policy
        || old.final_layer_action != new.final_layer_action
    {
        return Err(p::error(
            "placement_sections",
            "Whole source extent, layers or object scope changed",
        ));
    }
    for (old, new) in old.objects.iter().zip(&new.objects) {
        if old.len() != new.len() {
            return Err(p::error(
                "placement_sections",
                "Source object strata were omitted",
            ));
        }
        for (old, new) in old.iter().zip(new) {
            b.charge(0, 1)?;
            if old.object.id != new.object.id
                || old.object.instance_id != new.object.instance_id
                || old.slab != new.slab
                || old.half_open_rule != new.half_open_rule
            {
                return Err(p::error(
                    "placement_sections",
                    "Section attribution or source slab changed",
                ));
            }
            check_polygons(&old.polygons, &new.polygons, pose, accuracy, b)?;
        }
    }
    Ok(())
}
/// The placement route. Verify exact whole-source derivation on the policy's
/// unchanged tick grid and require explicit machine-frame protection semantics.
/// Initial position, park, avoidance bends, startup and head/static geometry
/// remain precisely those in policy/machine. Normal compose owns every actual
/// deposition/foundation/clearance/lowering gate and all incomplete scope.
/// Future target comparisons must undo pose before using FinishedTarget's frame.
/// Derivation replay has its own aggregate source-read scope. The following
/// normal compose retains its existing per-stage source/resource semantics;
/// this wrapper does not claim a whole-route aggregate parser allowance.
pub fn compose_placed(
    workspace: &Path,
    source: &m::FrozenPlan,
    domain: &PlacementDomain,
    placed: &PlacedPlan,
    policy: &n::NativePolicy,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    retain: impl FnMut(&str, &[u8]) -> n::Result<()>,
) -> n::Result<n::PreparedNative> {
    if policy.accuracy != domain.accuracy {
        return Err(invalid(
            "Placement and native policy must use the identical accuracy policy",
        ));
    }
    verify_placement(workspace, source, domain, placed, budget)?;
    check_policy(domain, &placed.pose, policy)?;
    n::compose(&placed.frozen, policy, machine, budget, retain)
}

pub(crate) fn check_policy(
    domain: &PlacementDomain,
    pose: &BuildPose,
    policy: &n::NativePolicy,
) -> n::Result<()> {
    if policy.accuracy != domain.accuracy {
        return Err(invalid("Placement numeric policy differs"));
    }
    let identity = pose.quarter_turns_z == 0 && pose.translation_xy_mm == [0.; 2];
    for id in &domain.machine_fixed_protected_surface_ids {
        if !policy
            .scheduler
            .protected_surfaces
            .iter()
            .any(|p| &p.id == id)
        {
            return Err(invalid(
                "Declared machine-fixed protection is absent from the actual policy",
            ));
        }
    }
    if !identity
        && policy
            .scheduler
            .protected_surfaces
            .iter()
            .any(|p| !domain.machine_fixed_protected_surface_ids.contains(&p.id))
    {
        return Err(invalid(
            "Moved group has a travel protection without explicit machine-fixed frame authorization",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn budget() -> p::WorkBudget {
        p::WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 8 * 1024 * 1024,
            max_input_bytes: 1024 * 1024,
            max_candidates: 4,
            wall_time_seconds: 10,
        })
        .unwrap()
    }
    #[test]
    fn exact_polygon_checker_rejects_one_tick_material_and_hole_change() {
        let accuracy = p::AccuracyPolicy::default();
        let pose = BuildPose {
            quarter_turns_z: 1,
            translation_xy_mm: [0.01, 0.02],
        };
        let q = p::Quantizer::new(&accuracy).unwrap();
        let square = |lo, hi| p::Ring {
            points: vec![
                p::Point { x: lo, y: lo },
                p::Point { x: hi, y: lo },
                p::Point { x: hi, y: hi },
                p::Point { x: lo, y: hi },
            ],
        };
        let mut b = budget();
        let mut hole = square(30, 70);
        hole.points.reverse();
        let old = p::PolygonSet::from_rings(vec![square(0, 100), hole], &accuracy, &mut b).unwrap();
        let mut new = old.clone();
        for region in &mut new.regions {
            for ring in std::iter::once(&mut region.outer).chain(region.holes.iter_mut()) {
                for p in &mut ring.points {
                    *p = moved_tick(*p, &pose, &q).unwrap();
                }
                ring.points.rotate_left(1);
            }
        }
        check_polygons(&old, &new, &pose, &accuracy, &mut b).unwrap();
        let mut changed = new.clone();
        changed.regions[0].outer.points[0].x += 1;
        assert_eq!(
            check_polygons(&old, &changed, &pose, &accuracy, &mut b)
                .unwrap_err()
                .code,
            "placement_sections"
        );
        let mut changed = new;
        changed.regions[0].holes.clear();
        assert_eq!(
            check_polygons(&old, &changed, &pose, &accuracy, &mut b)
                .unwrap_err()
                .code,
            "placement_sections"
        );
    }
    #[test]
    fn exact_coefficient_admission_keeps_identity_and_refuses_lost_translation() {
        assert_eq!(
            exact_add(100., 1e-300).unwrap_err().code,
            "placement_transform"
        );
        assert_eq!(
            exact_add(f64::MAX, f64::MAX).unwrap_err().code,
            "placement_transform"
        );
        let mut original = m::IDENTITY;
        original[0][3] = -0.;
        let identity = BuildPose {
            quarter_turns_z: 0,
            translation_xy_mm: [0., -0.],
        };
        let result = transform(original, &identity).unwrap();
        assert_eq!(
            result.map(|r| r.map(f64::to_bits)),
            original.map(|r| r.map(f64::to_bits))
        );
        let pose = BuildPose {
            quarter_turns_z: 1,
            translation_xy_mm: [204., 0.],
        };
        original[0][3] = 100.;
        original[1][3] = 100.;
        let moved = transform(original, &pose).unwrap();
        assert_eq!(moved[0], [0., -1., 0., 104.]);
        assert_eq!(moved[1], [1., 0., 0., 100.]);
    }
}
