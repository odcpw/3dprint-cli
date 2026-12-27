//! FM10 postconditions for one local offset. Every ray result here is a sampled
//! observation, never a certified global wall or gap minimum.
use super::*;
use crate::modeller::measure::thickness::{
    self, RayStatus, SampleHandle, ScreenMode, ThicknessOptions,
};
use crate::modeller::measure::{self, MeasureLimits};
use crate::modeller::spatial::{FaceRef, SpatialIndex, SpatialLimits};

const MAX_PROBES: usize = 16;
const PROBE_INPUT_RESERVE: u64 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapScope {
    SampledLocal,
    WholeFeature,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearanceOrigin {
    Moving,
    ProtectedGap,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OffsetVerification {
    pub appearance_feature: String,
    pub protected_gap_feature: String,
    pub criteria_profile: String,
    pub gap_scope: GapScope,
    pub clearance_origin: ClearanceOrigin,
    pub minimum_wall_gain_mm: f64,
    pub wall: ThicknessOptions,
    pub clearance: ThicknessOptions,
    #[serde(default)]
    pub spatial_limits: SpatialLimits,
    #[serde(default)]
    pub measure_limits: MeasureLimits,
    pub gap_margin_mm: f64,
}

#[derive(Clone, Copy, Debug)]
struct Probe {
    distance: f64,
    hit: FaceRef,
    origin: [f64; 3],
}

#[derive(Clone, Copy, Debug, Serialize)]
struct ProbeDelta {
    parent_sample: FaceRef,
    before_mm: f64,
    after_mm: f64,
    before_hit: FaceRef,
    after_hit: FaceRef,
}

#[derive(Debug)]
pub struct Evidence {
    wall: [Option<ProbeDelta>; MAX_PROBES],
    wall_count: usize,
    clearance: [Option<ProbeDelta>; MAX_PROBES],
    clearance_count: usize,
    pub measured_work_steps: u64,
    pub measured_peak_bytes: u64,
    pub complete_gap_report: Option<Value>,
    pub complete_gap_charge: u64,
}

impl Evidence {
    pub fn value(
        &self,
        verification: &OffsetVerification,
        moved: &FaceSet,
        gap: &FaceSet,
    ) -> Value {
        json!({
            "method":"FM09 qualified face-normal probes at explicit parent handles, before and after; exact mapped hit identity",
            "frame":"world_mm",
            "scope":verification.gap_scope,
            "wall_origin":"pinned_appearance",
            "clearance_origin":verification.clearance_origin,
            "moved_parent_faces":moved.len(),
            "moved_parent_membership_sha256":moved.membership_sha256(),
            "protected_gap_parent_faces":gap.len(),
            "protected_gap_parent_membership_sha256":gap.membership_sha256(),
            "criteria_profile":verification.criteria_profile,
            "appearance_feature":verification.appearance_feature,
            "protected_gap_feature":verification.protected_gap_feature,
            "wall_samples":&self.wall[..self.wall_count],
            "clearance_samples":&self.clearance[..self.clearance_count],
            "minimum_wall_gain_mm":verification.minimum_wall_gain_mm,
            "minimum_wall_mm":verification.wall.min_thickness_mm,
            "minimum_clearance_mm":verification.clearance.min_clearance_mm,
            "complete_declared_gap":self.complete_gap_report,
            "certified_global_wall_minimum":false,
            "certified_global_gap_minimum":false,
            "measurement_work_steps":self.measured_work_steps,
            "measurement_peak_bytes":self.measured_peak_bytes,
        })
    }
}

fn refusal(field: &str, message: impl Into<String>) -> ModelError {
    error("edit_postcondition_failed", field, message, 1)
}

fn handles(options: &ThicknessOptions) -> &[SampleHandle] {
    options.samples.as_deref().unwrap_or(&[])
}

/// Prefix a failure with where it happened (measurement phase, probe set or comparison) so an
/// agent can act on it. Only the message changes; the stable code, field and exit stay as the
/// failing check set them.
fn located<T>(result: ModelResult<T>, context: impl FnOnce() -> String) -> ModelResult<T> {
    result.map_err(|mut error| {
        error.message = format!("{}: {}", context(), error.message);
        error
    })
}

fn probe_set(options: &ThicknessOptions) -> &'static str {
    match options.mode {
        ScreenMode::Thickness => "wall",
        ScreenMode::Clearance => "clearance",
        ScreenMode::Both => "combined",
    }
}

fn at(face: FaceRef) -> String {
    format!(
        "object {} mesh {} face {}",
        face.object, face.mesh, face.face
    )
}

pub fn validate(v: &OffsetVerification) -> ModelResult<()> {
    if v.gap_scope != GapScope::WholeFeature {
        return Err(error(
            "edit_postcondition_unchecked",
            "verification.gap_scope",
            "Offset publication requires whole_feature moved-to-protected-gap separation proof; sampled_local cannot protect the complete declared gap.",
            1,
        ));
    }
    for (field, name) in [
        ("verification.appearance_feature", &v.appearance_feature),
        (
            "verification.protected_gap_feature",
            &v.protected_gap_feature,
        ),
        ("verification.criteria_profile", &v.criteria_profile),
    ] {
        if name.is_empty() || name.len() > 160 {
            return Err(error(
                "edit_invalid",
                field,
                "Require a nonempty name of at most 160 bytes.",
                2,
            ));
        }
    }
    if v.appearance_feature == v.protected_gap_feature {
        return Err(error(
            "edit_invalid",
            "verification.protected_gap_feature",
            "Appearance and gap must be distinct declared protected features.",
            2,
        ));
    }
    if !v.gap_margin_mm.is_finite() || v.gap_margin_mm < 0.0 {
        return Err(error(
            "edit_invalid",
            "verification.gap_margin_mm",
            "Require a finite nonnegative whole-gap margin.",
            2,
        ));
    }
    if !v.minimum_wall_gain_mm.is_finite() || v.minimum_wall_gain_mm <= 0.0 {
        return Err(error(
            "edit_invalid",
            "verification.minimum_wall_gain_mm",
            "Require a finite positive sampled wall gain.",
            2,
        ));
    }
    if v.wall.mode != ScreenMode::Thickness || v.clearance.mode != ScreenMode::Clearance {
        return Err(error(
            "edit_invalid",
            "verification",
            "Wall mode must be thickness and gap mode must be clearance.",
            2,
        ));
    }
    if v.wall
        .min_thickness_mm
        .is_none_or(|n| !n.is_finite() || n <= 0.0)
        || v.clearance
            .min_clearance_mm
            .is_none_or(|n| !n.is_finite() || n <= 0.0)
    {
        return Err(error(
            "edit_invalid",
            "verification",
            "Require finite positive resulting wall and gap thresholds.",
            2,
        ));
    }
    for (field, samples) in [
        ("verification.wall.samples", handles(&v.wall)),
        ("verification.clearance.samples", handles(&v.clearance)),
    ] {
        if samples.is_empty() || samples.len() > MAX_PROBES {
            return Err(error(
                "edit_invalid",
                field,
                "Require 1..=16 explicit bound face samples.",
                2,
            ));
        }
    }
    if v.measure_limits.max_samples < handles(&v.wall).len().max(handles(&v.clearance).len()) {
        return Err(error(
            "edit_invalid",
            "verification.measure_limits.max_samples",
            "Measurement cap is below the declared sample count.",
            2,
        ));
    }
    Ok(())
}

pub fn protected_feature<'a>(
    features: &'a [ResolvedFeature],
    name: &str,
) -> ModelResult<&'a FaceSet> {
    let f = features.iter().find(|f| f.name == name).ok_or_else(|| {
        error(
            "edit_feature_missing",
            "verification",
            format!("No feature named {name}."),
            2,
        )
    })?;
    if !f.protect {
        return Err(refusal(
            "verification",
            format!("Feature {name} must be declared protected."),
        ));
    }
    feature_set(features, name)
}

fn build_index(
    asset: &ModelAsset,
    limits: &SpatialLimits,
    work: &mut measure::Work<'_>,
) -> ModelResult<SpatialIndex> {
    let reserved = limits.max_bytes.min(work.bytes_left());
    if reserved == 0 {
        return Err(measure::budget(
            "limits.max_bytes",
            "No room for spatial index.",
        ));
    }
    work.admit(reserved)?;
    let remaining_steps = work.limits().max_work_steps.saturating_sub(work.steps());
    if remaining_steps == 0 {
        work.release(reserved);
        return Err(measure::budget(
            "limits.max_work_steps",
            "No shared work remains for spatial index.",
        ));
    }
    let mut child = limits.clone();
    child.max_bytes = reserved;
    child.max_node_visits = child.max_node_visits.min(remaining_steps);
    child.max_candidate_tests = 0; // the observed builder spends only node work
    child.max_elapsed_ms = child.max_elapsed_ms.min(work.remaining_ms()?);
    child.cancellation = work.limits().cancellation.clone();
    let (built, observed) = SpatialIndex::build_observed(asset, &child);
    let spent = observed
        .node_visits
        .checked_add(observed.candidate_tests)
        .ok_or_else(|| measure::budget("limits.max_work_steps", "Spatial work overflow."))?;
    if let Err(e) = work.step(spent) {
        drop(built);
        work.release(reserved);
        return Err(e);
    }
    let index = match built {
        Ok(i) => i,
        Err(e) => {
            work.release(reserved);
            return Err(e);
        }
    };
    let actual = index.allocated_bytes();
    if actual > reserved {
        drop(index);
        work.release(reserved);
        return Err(measure::budget(
            "limits.max_bytes",
            "Spatial index exceeded pre-admission.",
        ));
    }
    work.release(reserved - actual);
    Ok(index)
}

fn probe(
    asset: &ModelAsset,
    index: &SpatialIndex,
    options: &ThicknessOptions,
    map: Option<&dyn feature::edit_carry::MembershipMap>,
    work: &mut measure::Work<'_>,
) -> ModelResult<[Option<Probe>; MAX_PROBES]> {
    let original = handles(options);
    // Both the cloned options and selection storage fit this explicit pre-admission.
    work.admit(PROBE_INPUT_RESERVE)?;
    let mut input = options.clone();
    let cloned = input.samples.as_mut().expect("validated explicit samples");
    for (i, h) in cloned.iter_mut().enumerate() {
        if let Some(mapping) = map {
            let parent = h.face;
            h.face = mapping.map(parent).ok_or_else(|| {
                refusal(
                    "verification.samples",
                    format!(
                        "Sample {i} (parent {}) has no exact child mapping.",
                        at(parent)
                    ),
                )
            })?;
        }
    }
    let selection = FaceSet::from_faces(asset, cloned.iter().map(|h| h.face))?;
    let before = work.resident_bytes();
    let report = thickness::screen_thickness(asset, index, &selection, &input, work)?;
    let report_bytes = work.resident_bytes() - before;
    if report.precision_insufficient
        || report.certified_global_minimum
        || report.samples.len() != original.len()
    {
        return Err(refusal(
            "verification",
            format!(
                "Sample coverage or numeric precision is unresolved: {} of {} samples measured, precision_insufficient={}, certified_global_minimum={}.",
                report.samples.len(),
                original.len(),
                report.precision_insufficient,
                report.certified_global_minimum
            ),
        ));
    }
    let mut output = [None; MAX_PROBES];
    for (i, row) in report.samples.iter().enumerate() {
        // The declared parent handle and the face actually probed in this asset.
        let sample = format!(
            "Sample {i} (parent {}, probed {})",
            at(original[i].face),
            at(row.face)
        );
        let measurement = match options.mode {
            ScreenMode::Thickness => row.thickness.as_ref(),
            ScreenMode::Clearance => row.clearance.as_ref(),
            ScreenMode::Both => None,
        }
        .ok_or_else(|| {
            refusal(
                "verification.samples",
                format!("{sample} has no required measurement."),
            )
        })?;
        let expected = match options.mode {
            ScreenMode::Thickness => matches!(
                measurement.status,
                RayStatus::SameWall | RayStatus::NestedWall
            ),
            ScreenMode::Clearance => matches!(
                measurement.status,
                RayStatus::SeparatePart | RayStatus::SelfGap
            ),
            ScreenMode::Both => false,
        };
        if !expected || !measurement.consistent {
            return Err(refusal(
                "verification.samples",
                format!(
                    "{sample} is {:?}, consistent={} (ray {:?} mm, estimate {:?} mm, hit {}); no revision accepted.",
                    measurement.status,
                    measurement.consistent,
                    measurement.ray_mm,
                    measurement.estimate_mm,
                    measurement.hit_face.map_or_else(|| "none".to_string(), at)
                ),
            ));
        }
        let distance = measurement
            .estimate_mm
            .filter(|d| d.is_finite() && *d > 0.0)
            .ok_or_else(|| {
                refusal(
                    "verification.samples",
                    format!("{sample} has no finite positive distance."),
                )
            })?;
        let hit = measurement.hit_face.ok_or_else(|| {
            refusal(
                "verification.samples",
                format!("{sample} has no exact hit face."),
            )
        })?;
        output[i] = Some(Probe {
            distance,
            hit,
            origin: row.point_mm,
        });
    }
    drop(report);
    work.release(report_bytes);
    drop(selection);
    drop(input);
    work.release(PROBE_INPUT_RESERVE);
    Ok(output)
}

fn phase(
    label: &'static str,
    asset: &ModelAsset,
    wall: &ThicknessOptions,
    clearance: &ThicknessOptions,
    map: Option<&dyn feature::edit_carry::MembershipMap>,
    spatial: &SpatialLimits,
    work: &mut measure::Work<'_>,
) -> ModelResult<([Option<Probe>; MAX_PROBES], [Option<Probe>; MAX_PROBES])> {
    let index = located(build_index(asset, spatial, work), || {
        format!("{label} measurement spatial index")
    })?;
    let bytes = index.allocated_bytes();
    let wall_out = located(probe(asset, &index, wall, map, work), || {
        format!("{label} {} probes", probe_set(wall))
    })?;
    let gap_out = located(probe(asset, &index, clearance, map, work), || {
        format!("{label} {} probes", probe_set(clearance))
    })?;
    drop(index);
    work.release(bytes);
    Ok((wall_out, gap_out))
}

fn equal_origin(a: [f64; 3], b: [f64; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| a.to_bits() == b.to_bits())
}

fn wall_delta(
    index: usize,
    parent_sample: FaceRef,
    before: Probe,
    after: Probe,
    moved: &FaceSet,
    mapping: &dyn feature::edit_carry::MembershipMap,
    minimum_wall_mm: f64,
    minimum_gain_mm: f64,
) -> ModelResult<ProbeDelta> {
    let sample = format!("Sample {index} (parent {})", at(parent_sample));
    if !equal_origin(before.origin, after.origin) {
        return Err(refusal(
            "verification.wall.samples",
            format!("{sample} pinned origin changed."),
        ));
    }
    if !moved.contains(before.hit) || mapping.map(before.hit) != Some(after.hit) {
        return Err(refusal(
            "verification.wall.samples",
            format!(
                "{sample} did not hit the same exact moved wall before and after (before hit {}, after hit {}).",
                at(before.hit),
                at(after.hit)
            ),
        ));
    }
    let gain = after.distance - before.distance;
    if gain < minimum_gain_mm || after.distance < minimum_wall_mm {
        return Err(refusal(
            "verification.wall.samples",
            format!(
                "{sample} wall before={} after={} gain={} mm misses declared sampled postcondition.",
                before.distance, after.distance, gain
            ),
        ));
    }
    Ok(ProbeDelta {
        parent_sample,
        before_mm: before.distance,
        after_mm: after.distance,
        before_hit: before.hit,
        after_hit: after.hit,
    })
}

fn clearance_delta(
    index: usize,
    parent_sample: FaceRef,
    before: Probe,
    after: Probe,
    origin: ClearanceOrigin,
    appearance: &FaceSet,
    moved: &FaceSet,
    gap: &FaceSet,
    mapping: &dyn feature::edit_carry::MembershipMap,
    minimum_gap_mm: f64,
    max_displacement_mm: f64,
) -> ModelResult<ProbeDelta> {
    let valid_target = match origin {
        ClearanceOrigin::Moving => gap.contains(before.hit),
        ClearanceOrigin::ProtectedGap => {
            appearance.contains(before.hit) || moved.contains(before.hit)
        }
    };
    let sample = format!("Sample {index} (parent {})", at(parent_sample));
    if origin == ClearanceOrigin::ProtectedGap && !equal_origin(before.origin, after.origin) {
        return Err(refusal(
            "verification.clearance.samples",
            format!("{sample} protected-gap origin changed."),
        ));
    }
    if !valid_target || mapping.map(before.hit) != Some(after.hit) {
        return Err(refusal(
            "verification.clearance.samples",
            format!(
                "{sample} did not hit the same exact declared opposite surface before and after (before hit {}, after hit {}).",
                at(before.hit),
                at(after.hit)
            ),
        ));
    }
    if after.distance < minimum_gap_mm || before.distance - after.distance > max_displacement_mm {
        return Err(refusal(
            "verification.clearance.samples",
            format!(
                "{sample} gap before={} after={} mm misses declared sampled postcondition.",
                before.distance, after.distance
            ),
        ));
    }
    Ok(ProbeDelta {
        parent_sample,
        before_mm: before.distance,
        after_mm: after.distance,
        before_hit: before.hit,
        after_hit: after.hit,
    })
}

pub fn verify(
    parent: &ModelAsset,
    candidate: &mut Candidate<'_>,
    moved: &FaceSet,
    appearance: &FaceSet,
    gap: &FaceSet,
    v: &OffsetVerification,
    params: &operations::OffsetParams,
    edit_start: Instant,
    edit_limits: &EditLimits,
) -> ModelResult<Evidence> {
    validate(v)?;
    for (i, sample) in handles(&v.wall).iter().enumerate() {
        if !appearance.contains(sample.face) {
            return Err(refusal(
                "verification.wall.samples",
                format!(
                    "Sample {i} (parent {}) is outside the pinned appearance feature.",
                    at(sample.face)
                ),
            ));
        }
    }
    for (i, sample) in handles(&v.clearance).iter().enumerate() {
        let in_declared_origin = match v.clearance_origin {
            ClearanceOrigin::Moving => moved.contains(sample.face),
            ClearanceOrigin::ProtectedGap => gap.contains(sample.face),
        };
        if !in_declared_origin {
            return Err(refusal(
                "verification.clearance.samples",
                format!(
                    "Sample {i} (parent {}) is outside the declared {:?} origin scope.",
                    at(sample.face),
                    v.clearance_origin
                ),
            ));
        }
    }
    candidate.work().check()?;
    let available = candidate.work().remaining_bytes();
    let reserved = available.min(v.measure_limits.max_bytes);
    if reserved == 0 {
        return Err(budget("max_bytes", "No room for offset measurements."));
    }
    candidate.work_mut().admit(reserved)?;
    let mut child_limits = v.measure_limits.clone();
    child_limits.max_bytes = reserved;
    child_limits.max_work_steps = child_limits.max_work_steps.min(
        candidate
            .work()
            .limits()
            .max_work_steps
            .saturating_sub(candidate.work().steps()),
    );
    child_limits.max_elapsed_ms = child_limits
        .max_elapsed_ms
        .min(remaining(edit_start, edit_limits)?)
        .min(candidate.work().remaining_ms());
    if child_limits.max_work_steps == 0 {
        return Err(budget(
            "max_work_steps",
            "No shared edit work remains for offset measurements.",
        ));
    }
    if child_limits.max_elapsed_ms == 0 {
        return Err(budget(
            "max_elapsed_ms",
            "No shared edit time remains for offset measurements.",
        ));
    }
    child_limits.cancellation = edit_limits.cancellation.clone();
    let mut work = measure::Work::new(&child_limits)?;
    let (before_wall, before_gap) = phase(
        "parent (before edit)",
        parent,
        &v.wall,
        &v.clearance,
        None,
        &v.spatial_limits,
        &mut work,
    )?;
    let (after_wall, after_gap) = phase(
        "child (after edit)",
        candidate.asset(),
        &v.wall,
        &v.clearance,
        Some(candidate.mapping()),
        &v.spatial_limits,
        &mut work,
    )?;
    let mut evidence = Evidence {
        wall: [None; MAX_PROBES],
        wall_count: handles(&v.wall).len(),
        clearance: [None; MAX_PROBES],
        clearance_count: handles(&v.clearance).len(),
        measured_work_steps: work.steps(),
        measured_peak_bytes: work.peak_bytes(),
        complete_gap_report: None,
        complete_gap_charge: 0,
    };
    for i in 0..evidence.wall_count {
        evidence.wall[i] = Some(located(
            wall_delta(
                i,
                handles(&v.wall)[i].face,
                before_wall[i].expect("full before wall coverage"),
                after_wall[i].expect("full after wall coverage"),
                moved,
                candidate.mapping(),
                v.wall.min_thickness_mm.expect("validated threshold"),
                v.minimum_wall_gain_mm,
            ),
            || "parent/child wall comparison".to_string(),
        )?);
    }
    for i in 0..evidence.clearance_count {
        evidence.clearance[i] = Some(located(
            clearance_delta(
                i,
                handles(&v.clearance)[i].face,
                before_gap[i].expect("full before clearance coverage"),
                after_gap[i].expect("full after clearance coverage"),
                v.clearance_origin,
                appearance,
                moved,
                gap,
                candidate.mapping(),
                v.clearance.min_clearance_mm.expect("validated threshold"),
                params.max_displacement_mm,
            ),
            || "parent/child clearance comparison".to_string(),
        )?);
    }
    work.check()?;
    if work.resident_bytes() != 0 {
        return Err(budget(
            "max_bytes",
            "Offset measurement retained unaccounted child buffers.",
        ));
    }
    let measured_steps = work.steps();
    drop(work);
    candidate.work_mut().step(measured_steps)?;
    candidate.work_mut().release(reserved);
    let (report, charge) = located(
        complete_gap(candidate, moved, gap, v, edit_start, edit_limits),
        || "child complete protected-gap proof".to_string(),
    )?;
    evidence.complete_gap_report = Some(report);
    evidence.complete_gap_charge = charge;
    remaining(edit_start, edit_limits)?;
    Ok(evidence)
}

fn map_set(candidate: &mut Candidate<'_>, parent: &FaceSet) -> ModelResult<FaceSet> {
    candidate.work().check()?;
    let mut faces = candidate.work_mut().vec::<FaceRef>(parent.len())?;
    let mut previous = None;
    for (i, &face) in parent.faces().iter().enumerate() {
        if i % 4096 == 0 {
            candidate.work().check()?;
            candidate
                .work_mut()
                .step((parent.len() - i).min(4096) as u64)?;
        }
        let mapped = candidate.mapping().map(face).ok_or_else(|| {
            refusal(
                "verification.gap_scope",
                "Declared gap face has no exact child mapping.",
            )
        })?;
        if previous.is_some_and(|last| last >= mapped) {
            return Err(refusal(
                "verification.gap_scope",
                "Exact mapped gap membership is not one-to-one and ordered.",
            ));
        }
        previous = Some(mapped);
        faces.push(mapped);
    }
    candidate.work().check()?;
    candidate.work_mut().step(parent.len() as u64)?; // exact face-table validation below
    FaceSet::from_sorted_unique(candidate.asset(), faces)
}

fn complete_gap(
    candidate: &mut Candidate<'_>,
    moved: &FaceSet,
    gap: &FaceSet,
    v: &OffsetVerification,
    edit_start: Instant,
    edit_limits: &EditLimits,
) -> ModelResult<(Value, u64)> {
    candidate.work().check()?;
    let current_moved = map_set(candidate, moved)?;
    let current_gap = map_set(candidate, gap)?;
    let mapped_bytes = add_bytes(
        current_moved.allocated_bytes(),
        current_gap.allocated_bytes(),
    )?;
    let reserved = candidate.work().remaining_bytes();
    if reserved == 0 {
        return Err(budget(
            "max_bytes",
            "No room for complete protected-gap proof.",
        ));
    }
    candidate.work_mut().admit(reserved)?;
    let mut limits = candidate.work().limits().clone();
    limits.max_bytes = reserved;
    limits.max_work_steps = limits
        .max_work_steps
        .saturating_sub(candidate.work().steps());
    limits.max_elapsed_ms =
        remaining(edit_start, edit_limits)?.min(candidate.work().remaining_ms());
    if limits.max_work_steps == 0 {
        return Err(budget(
            "max_work_steps",
            "No shared edit work remains for the complete gap proof.",
        ));
    }
    if limits.max_elapsed_ms == 0 {
        return Err(budget(
            "max_elapsed_ms",
            "No shared edit time remains for the complete gap proof.",
        ));
    }
    let mut work = Work::new(&limits)?;
    let options = operations::GapOptions {
        min_separation_mm: v.clearance.min_clearance_mm.expect("validated minimum"),
        margin_mm: v.gap_margin_mm,
        max_examples: limits.max_examples.min(16),
    };
    let report = operations::check_protected_gap(
        candidate.asset(),
        &current_moved,
        &current_gap,
        &options,
        &mut work,
    )?;
    operations::require_separation(&report)?;
    // The bounded report's serialization remains inside the pre-admitted child allowance.
    work.admit(128 * 1024)?;
    let value = serde_json::to_value(&report)
        .map_err(|e| error("edit_invalid", "verification.gap_scope", e.to_string(), 2))?;
    work.check()?;
    let retention = memory::json_reserve(&value, 128 * 1024)?.peak_bytes;
    if retention > reserved {
        return Err(budget(
            "max_bytes",
            "Gap report exceeds admitted retained bytes.",
        ));
    }
    let spent = work.steps();
    drop(report);
    drop(work);
    candidate.work_mut().step(spent)?;
    candidate.work_mut().release(reserved - retention);
    drop(current_moved);
    drop(current_gap);
    candidate.work_mut().release(mapped_bytes);
    Ok((value, retention))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::IDENTITY;
    use crate::modeller::operations::fixtures::{asset, mesh};

    fn face(n: usize) -> FaceRef {
        FaceRef {
            object: 0,
            mesh: 0,
            face: n,
        }
    }

    #[test]
    fn located_refusals_name_phase_set_and_sample_with_stable_code_and_field() {
        let failed: ModelResult<()> = Err(refusal(
            "verification.samples",
            "Sample 0 (parent object 0 mesh 0 face 7, probed object 0 mesh 1 face 9) is Missed.",
        ));
        let e = located(failed, || "child (after edit) wall probes".to_string()).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.field.as_deref(), e.exit_code),
            ("edit_postcondition_failed", Some("verification.samples"), 1)
        );
        assert_eq!(
            e.message,
            "child (after edit) wall probes: Sample 0 (parent object 0 mesh 0 face 7, probed object 0 mesh 1 face 9) is Missed."
        );
        assert_eq!(
            located(Ok::<u8, ModelError>(3), || -> String { unreachable!() }).unwrap(),
            3
        );
        // A budget error keeps its own code and field too.
        let spent: ModelResult<()> = Err(measure::budget("limits.max_work_steps", "spent"));
        let e = located(spent, || {
            "parent (before edit) clearance probes".to_string()
        })
        .unwrap_err();
        assert_eq!(e.code, "measure_budget_exceeded");
        assert_eq!(e.field.as_deref(), Some("limits.max_work_steps"));
        assert!(
            e.message
                .starts_with("parent (before edit) clearance probes: ")
        );
        // Comparison refusals name the declared parent sample and both actual hits.
        let source = asset(
            vec![mesh(
                "three",
                vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                vec![[0, 1, 2], [0, 1, 3], [0, 2, 3]],
            )],
            &[(0, IDENTITY)],
        );
        let mapping = operations::FaceMapping::identity(&source);
        let moved = FaceSet::from_faces(&source, [face(1)]).unwrap();
        let before = Probe {
            distance: 1.6,
            hit: face(1),
            origin: [0.25, 0.25, 0.],
        };
        let wrong = Probe {
            distance: 2.0,
            hit: face(2),
            origin: before.origin,
        };
        let e = located(
            wall_delta(0, face(0), before, wrong, &moved, &mapping, 2.0, 0.3),
            || "parent/child wall comparison".to_string(),
        )
        .unwrap_err();
        assert_eq!(e.field.as_deref(), Some("verification.wall.samples"));
        assert!(
            e.message.starts_with(
                "parent/child wall comparison: Sample 0 (parent object 0 mesh 0 face 0)"
            )
        );
        assert!(e.message.contains("before hit object 0 mesh 0 face 1"));
        assert!(e.message.contains("after hit object 0 mesh 0 face 2"));
    }
    fn options(mode: ScreenMode, face: FaceRef) -> ThicknessOptions {
        ThicknessOptions {
            mode,
            max_distance_mm: 10.0,
            agreement_tolerance_mm: 0.01,
            min_thickness_mm: if mode == ScreenMode::Thickness {
                Some(1.2)
            } else {
                None
            },
            min_clearance_mm: if mode == ScreenMode::Clearance {
                Some(0.5)
            } else {
                None
            },
            samples: Some(vec![SampleHandle {
                face,
                barycentric: Some([0.25, 0.25, 0.5]),
            }]),
            connectivity: Connectivity::ExactPosition,
            numeric_tolerance_mm: None,
            max_hits_per_ray: 64,
            max_section_checks: 4,
            max_component_queries: 8,
        }
    }
    fn verification() -> OffsetVerification {
        OffsetVerification {
            appearance_feature: "appearance".into(),
            protected_gap_feature: "neighbor".into(),
            criteria_profile: "declared-design-a".into(),
            gap_scope: GapScope::WholeFeature,
            clearance_origin: ClearanceOrigin::ProtectedGap,
            minimum_wall_gain_mm: 0.3,
            wall: options(ScreenMode::Thickness, face(0)),
            clearance: options(ScreenMode::Clearance, face(1)),
            spatial_limits: SpatialLimits::default(),
            measure_limits: MeasureLimits::default(),
            gap_margin_mm: 1e-5,
        }
    }

    #[test]
    fn strict_bound_threshold_contract_and_scope() {
        let value = serde_json::to_value(verification()).unwrap();
        let decoded: OffsetVerification = serde_json::from_value(value.clone()).unwrap();
        validate(&decoded).unwrap();
        assert_eq!(decoded.gap_scope, GapScope::WholeFeature);
        assert_eq!(
            decoded.wall.samples.as_ref().unwrap()[0].barycentric,
            Some([0.25, 0.25, 0.5])
        );
        let mut typo = value;
        typo["minumum_wall_gain_mm"] = json!(0.3);
        assert!(serde_json::from_value::<OffsetVerification>(typo).is_err());
        let mut missing = verification();
        missing.clearance.samples = Some(vec![]);
        assert_eq!(
            validate(&missing).unwrap_err().field.as_deref(),
            Some("verification.clearance.samples")
        );
        let mut sampled = verification();
        sampled.gap_scope = GapScope::SampledLocal;
        let err = validate(&sampled).unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.exit_code, err.field.as_deref()),
            (
                "edit_postcondition_unchecked",
                1,
                Some("verification.gap_scope")
            )
        );
        let mut bad = verification();
        bad.gap_margin_mm = f64::NAN;
        assert_eq!(
            validate(&bad).unwrap_err().field.as_deref(),
            Some("verification.gap_margin_mm")
        );
    }

    #[test]
    fn wall_gain_requires_pinned_origin_and_same_exact_moved_hit() {
        let source = asset(
            vec![mesh(
                "three",
                vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                vec![[0, 1, 2], [0, 1, 3], [0, 2, 3]],
            )],
            &[(0, IDENTITY)],
        );
        let mapping = operations::FaceMapping::identity(&source);
        let moved = FaceSet::from_faces(&source, [face(1)]).unwrap();
        let before = Probe {
            distance: 1.6,
            hit: face(1),
            origin: [0.25, 0.25, 0.],
        };
        let after = Probe {
            distance: 2.0,
            hit: face(1),
            origin: before.origin,
        };
        let row = wall_delta(0, face(0), before, after, &moved, &mapping, 2.0, 0.3).unwrap();
        assert_eq!(
            (row.before_mm, row.after_mm, row.after_hit),
            (1.6, 2.0, face(1))
        );
        let wrong_wall = Probe {
            hit: face(2),
            ..after
        };
        assert_eq!(
            wall_delta(0, face(0), before, wrong_wall, &moved, &mapping, 2.0, 0.3)
                .unwrap_err()
                .code,
            "edit_postcondition_failed"
        );
        let moved_origin = Probe {
            origin: [0.25, 0.25, 0.01],
            ..after
        };
        assert!(wall_delta(0, face(0), before, moved_origin, &moved, &mapping, 2.0, 0.3).is_err());
        let insufficient = Probe {
            distance: 1.99,
            ..after
        };
        assert!(wall_delta(0, face(0), before, insufficient, &moved, &mapping, 2.0, 0.3).is_err());
    }

    #[test]
    fn pinned_gap_origin_preserves_figure_to_appearance_ray_and_rejects_wrong_role() {
        let source = asset(
            vec![mesh(
                "three",
                vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                vec![[0, 1, 2], [0, 1, 3], [0, 2, 3]],
            )],
            &[(0, IDENTITY)],
        );
        let mapping = operations::FaceMapping::identity(&source);
        let appearance = FaceSet::from_faces(&source, [face(0)]).unwrap();
        let moved = FaceSet::from_faces(&source, [face(1)]).unwrap();
        let gap = FaceSet::from_faces(&source, [face(2)]).unwrap();
        // Independent analytical oracle: a pinned figure-side origin, aimed at the
        // unchanged appearance/plaque face. This tests the transaction's role/target
        // gate; FM09's actual ray geometry is separately required at runtime.
        let before = Probe {
            distance: 0.9,
            hit: face(0),
            origin: [0.25, 0.25, 0.],
        };
        let after = Probe {
            distance: 0.9,
            hit: face(0),
            origin: before.origin,
        };
        let row = clearance_delta(
            0,
            face(2),
            before,
            after,
            ClearanceOrigin::ProtectedGap,
            &appearance,
            &moved,
            &gap,
            &mapping,
            0.5,
            0.4,
        )
        .unwrap();
        assert_eq!(
            (row.parent_sample, row.before_hit, row.after_hit),
            (face(2), face(0), face(0))
        );
        // Treating the same figure->plaque ray as a moving-origin probe must refuse.
        assert!(
            clearance_delta(
                0,
                face(2),
                before,
                after,
                ClearanceOrigin::Moving,
                &appearance,
                &moved,
                &gap,
                &mapping,
                0.5,
                0.4
            )
            .is_err()
        );
        let shifted_origin = Probe {
            origin: [0.25, 0.25, 0.01],
            ..after
        };
        assert!(
            clearance_delta(
                0,
                face(2),
                before,
                shifted_origin,
                ClearanceOrigin::ProtectedGap,
                &appearance,
                &moved,
                &gap,
                &mapping,
                0.5,
                0.4
            )
            .is_err()
        );
        let wrong_target = Probe {
            hit: face(2),
            ..before
        };
        assert!(
            clearance_delta(
                0,
                face(2),
                wrong_target,
                wrong_target,
                ClearanceOrigin::ProtectedGap,
                &appearance,
                &moved,
                &gap,
                &mapping,
                0.5,
                0.4
            )
            .is_err()
        );
        let near = Probe {
            distance: 0.49,
            ..after
        };
        assert!(
            clearance_delta(
                0,
                face(2),
                before,
                near,
                ClearanceOrigin::ProtectedGap,
                &appearance,
                &moved,
                &gap,
                &mapping,
                0.5,
                0.4
            )
            .is_err()
        );
    }

    #[test]
    fn moving_origin_requires_actual_protected_gap_hit() {
        let source = asset(
            vec![mesh(
                "three",
                vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                vec![[0, 1, 2], [0, 1, 3], [0, 2, 3]],
            )],
            &[(0, IDENTITY)],
        );
        let mapping = operations::FaceMapping::identity(&source);
        let appearance = FaceSet::from_faces(&source, [face(0)]).unwrap();
        let moved = FaceSet::from_faces(&source, [face(1)]).unwrap();
        let gap = FaceSet::from_faces(&source, [face(2)]).unwrap();
        let before = Probe {
            distance: 0.9,
            hit: face(2),
            origin: [0.25, 0.25, 0.],
        };
        let after = Probe {
            distance: 0.6,
            hit: face(2),
            origin: [0.25, 0.25, 0.3],
        };
        assert!(
            clearance_delta(
                0,
                face(1),
                before,
                after,
                ClearanceOrigin::Moving,
                &appearance,
                &moved,
                &gap,
                &mapping,
                0.5,
                0.31
            )
            .is_ok()
        );
        let wrong_target = Probe {
            hit: face(0),
            ..before
        };
        assert!(
            clearance_delta(
                0,
                face(1),
                wrong_target,
                after,
                ClearanceOrigin::Moving,
                &appearance,
                &moved,
                &gap,
                &mapping,
                0.5,
                0.31
            )
            .is_err()
        );
    }

    #[test]
    fn mapped_gap_scope_uses_actual_candidate_face_table_and_budget() {
        let source = asset(
            vec![mesh(
                "two",
                vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                vec![[0, 1, 2], [0, 1, 3]],
            )],
            &[(0, IDENTITY)],
        );
        let input = FaceSet::from_faces(&source, [face(0), face(1)]).unwrap();
        let mut candidate =
            Candidate::new(&source, FaceSet::default(), &EditLimits::default()).unwrap();
        let mapped = map_set(&mut candidate, &input).unwrap();
        assert_eq!(mapped.faces(), input.faces());
        assert_eq!(mapped.membership_sha256(), input.membership_sha256());
        candidate.work_mut().release(mapped.allocated_bytes());
        let mut small =
            Candidate::new(&source, FaceSet::default(), &EditLimits::default()).unwrap();
        let room = small.work().remaining_bytes();
        // map_set admits exactly len FaceRefs. The input's allocation can have
        // spare capacity and is not the mapped output's required allocation.
        let mapped_bytes = (input.len() * size_of::<FaceRef>()) as u64;
        small.work_mut().admit(room - mapped_bytes + 1).unwrap();
        assert_eq!(
            map_set(&mut small, &input).unwrap_err().code,
            "edit_budget_exceeded"
        );
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut limits = EditLimits::default();
        limits.cancellation = Some(cancelled.clone());
        let mut stopped = Candidate::new(&source, FaceSet::default(), &limits).unwrap();
        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(map_set(&mut stopped, &input).unwrap_err().exit_code, 130);
    }
}
