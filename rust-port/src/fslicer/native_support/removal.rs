//! Conditional geometric extraction of independent, single-contact box pins.
//! All source fragments, including extracted ones at their terminal poses, stay
//! collision obstacles. No cut, bond release, gripping force, restraint, print
//! completion or physical removal result is inferred from a nominal mesh gap.
use super::{err, grid, manufacturing, mesh_box, read_bytes};
use crate::{
    evidence::{self, Artifact},
    manufacturing as m,
    native_schedule::{BoxMm, swept_box_intersects},
    planar as p,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

const SCOPE: &str = "conditional_geometric_extraction_only; source boxes held rigid; each pin/bed bond already released; finite declared gripper can engage/release; all other fragments restrained at recorded poses; external surroundings unknown; physical severability/force/stability/restraint unmeasured; not support-removal-review/1, printability or whole-slice acceptance";

/// Source-bound cooperative deadline, in addition to the caller's existing
/// deadline/cancellation. Each bounded IO/authentication phase is checked before
/// and after work; every geometry loop/route leg checks before more work. This
/// does not preempt a filesystem syscall or the inside of an FS01 validator.
/// No caller allowance or cancellation flag is replaced or reset.
struct SourceDeadline {
    expires: Instant,
}
impl SourceDeadline {
    fn new(started: Instant, seconds: u64) -> p::Result<Self> {
        let expires = started
            .checked_add(Duration::from_secs(seconds))
            .ok_or_else(|| {
                err(
                    "resource_budget",
                    "Original extraction source deadline exceeds host clock range",
                )
            })?;
        Ok(Self { expires })
    }
    fn checkpoint(&self, b: &p::WorkBudget) -> p::Result<()> {
        b.checkpoint()?;
        if Instant::now() >= self.expires {
            return Err(err(
                "resource_budget",
                "Original extraction source wall-time cap exhausted",
            ));
        }
        Ok(())
    }
    fn stage<T>(
        &self,
        b: &mut p::WorkBudget,
        operation: impl FnOnce(&mut p::WorkBudget) -> p::Result<T>,
    ) -> p::Result<T> {
        self.checkpoint(b)?;
        let result = operation(b);
        self.checkpoint(b)?;
        result
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoxPinExtractionPolicy {
    pub accuracy: p::AccuracyPolicy,
    /// Complete occupied rigid tool box in its translating local frame. No
    /// centreline-only access, articulated jaws, rotation or inferred tool data.
    pub tool: BoxMm,
    pub park_mm: [f64; 3],
    /// Initial complete source must fit this cell. Exit is its +X face; all
    /// motion remains within the cell's Y/Z range and above the frozen source's
    /// slab-origin bed plane, even if this cell extends below that plane.
    pub workcell: BoxMm,
    /// Additional nominal clearance. Source numerical bounds are added, never
    /// subtracted from this value. Physical material/tool uncertainty unknown.
    pub clearance_mm: f64,
    pub protected_features: Vec<String>,
    /// One explicit route for EVERY pin, in order. No caller-supplied state,
    /// obstacle subset, shared group, cut graph or alternative search authority.
    pub steps: Vec<BoxPinExtractionStep>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoxPinExtractionStep {
    pub pin_object: String,
    /// Axis-aligned waypoints from the previous tool pose (initially park).
    /// Last point is the grasp pose. At most eight waypoints per phase.
    pub approach_mm: Vec<[f64; 3]>,
    /// Source plate-frame grasp region, contained in the pin's +X shaft face
    /// strip, away from bed and contact tip. Only this material may meet tool.
    pub engagement: BoxMm,
    /// Straight +X translation of both pin and tool; pin must FULLY clear exit.
    pub pull_distance_mm: f64,
    /// After release at the terminal pose, axis-aligned tool withdrawal and
    /// return to park. The extracted fragment remains a complete obstacle.
    pub withdrawal_mm: Vec<[f64; 3]>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractionFragment {
    pub object_id: String,
    pub role: m::ObjectRole,
    pub mesh: Artifact,
    pub source_bounds: BoxMm,
    pub numerical_error_bound_mm: f64,
    pub contact: Option<m::PinContact>,
    /// Single source-bound contact group. A generated pin also records the
    /// original template and complete generation ancestry, not a free group ID.
    pub generated_from_template: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FragmentPose {
    pub object_id: String,
    pub translation_mm: [f64; 3],
    /// Means wholly past +X exit ONLY. Still retained as a collision obstacle.
    pub outside_exit: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractionState {
    pub tool_pose_mm: [f64; 3],
    pub fragments: Vec<FragmentPose>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractionMotion {
    pub step: usize,
    pub phase: String,
    pub start_mm: [f64; 3],
    pub end_mm: [f64; 3],
    pub moving_fragment: Option<String>,
    /// Includes every nonmoving fragment, even those already beyond the exit.
    pub obstacles: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractionProtectedRegion {
    pub feature_id: String,
    pub bounds: BoxMm,
    pub minimum_clearance_mm: f64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoxPinExtractionPlan {
    pub schema: String,
    pub sha256: String,
    pub implementation_sha256: String,
    pub frozen: Artifact,
    pub request_sha256: String,
    pub candidate_sha256: String,
    pub target_sha256: String,
    pub generated_origin_sha256: String,
    /// Consumer artifact/geometry counter only, including both mesh hash
    /// admission and the subsequent FS04 load. FS01 source documents use a
    /// SEPARATE counter; each is independently capped at original max_input_bytes.
    /// This is not total operation IO; total reads may exceed either single cap.
    pub input_bytes: u64,
    /// Actual frozen slab origin; a caller workcell cannot redefine the bed.
    pub bed_plane_mm: f64,
    pub policy: BoxPinExtractionPolicy,
    pub fragments: Vec<ExtractionFragment>,
    pub protected: Vec<ExtractionProtectedRegion>,
    /// Initial state followed by exactly one derived state per complete step.
    pub states: Vec<ExtractionState>,
    pub motions: Vec<ExtractionMotion>,
    pub scope: String,
}

/// Opens the actual published child; verifies FS01 and pure FS04 generation
/// replay against all freshly admitted meshes. Full original intent/foundation
/// bytes are read/hash-checked/charged, in addition to ordinary source-document
/// accounting. No borrowed FrozenPlan or trusted mesh overload exists.
pub fn plan_independent_box_pin_extraction(
    frozen: &Artifact,
    policy: &BoxPinExtractionPolicy,
    budget: &mut p::WorkBudget,
) -> p::Result<BoxPinExtractionPlan> {
    let started = Instant::now();
    budget.temporary(|b| {
        let initial_memory = b.available_bytes()?;
        let raw = read_bytes(frozen, initial_memory, b)?;
        let source: m::FrozenPlan =
            serde_json::from_slice(&raw).map_err(|e| err("extraction_source", e.to_string()))?;
        let resources = &source.request().declaration().resources;
        // Include initial child read/decode time once its original limit is known.
        let deadline = SourceDeadline::new(started, resources.wall_time_seconds)?;
        deadline.checkpoint(b)?;
        // Tighten the caller's current memory allowance to the source's original
        // ceiling, without constructing/resetting a WorkBudget or refunding IO.
        b.charge(initial_memory.saturating_sub(resources.memory_bytes), 0)?;
        let origin = source.request().generated_support().ok_or_else(|| {
            err(
                "extraction_scope",
                "An actually published native generated child is required",
            )
        })?;
        super::precheck_origin(origin).map_err(manufacturing)?;
        // Cheap unsupported-source refusal, before costly replay. This never
        // admits an object; all positive paths still require full authentication.
        if source
            .request()
            .declaration()
            .objects
            .iter()
            .any(|o| o.role == m::ObjectRole::SacrificialPin && o.pin_contacts.len() != 1)
        {
            return Err(err(
                "extraction_contact_scope",
                "Multiple-contact fragments require an unsupported shared/cut model",
            ));
        }
        if policy.accuracy != origin.policy.accuracy {
            return Err(err(
                "extraction_scope",
                "Use the unchanged generated-source accuracy",
            ));
        }
        // This bounded consumer admits STL boxes only: no hidden expanded XML
        // input that could evade the original source ceiling. FS01 still reads
        // and authenticates every ordinary source/profile/ancestor reference.
        let mut input = raw.len() as u64;
        for (a, copies) in [
            (&origin.original_intent, 1),
            (&origin.original_foundation, 1),
        ]
        .into_iter()
        .chain(
            source
                .candidate()
                .objects()
                .iter()
                .map(|o| (&o.geometry.artifact, 2)),
        ) {
            let meta = deadline.stage(b, |_| {
                crate::native_slice::resolver::metadata(&a.path)
                    .map_err(|e| err("extraction_source", e.to_string()))
            })?;
            input =
                input
                    .checked_add(meta.len().checked_mul(copies).ok_or_else(|| {
                        err("resource_budget", "Extraction input length overflow")
                    })?)
                    .ok_or_else(|| err("resource_budget", "Extraction input length overflow"))?;
            if !meta.is_file() || input > resources.max_input_bytes {
                return Err(err(
                    "resource_budget",
                    "Complete extraction source exceeds original input cap",
                ));
            }
        }
        if source.candidate().objects().iter().any(|o| {
            o.geometry
                .artifact
                .path
                .extension()
                .and_then(|s| s.to_str())
                != Some("stl")
        }) {
            return Err(err(
                "extraction_scope",
                "This consumer requires complete source STL boxes",
            ));
        }
        b.metadata(policy)?;
        check_policy(policy)?;
        let mut plan = deadline.stage(b, |b| {
            m::validation_reads::with_budget(resources.max_input_bytes, b, |b| {
                deadline.stage(b, |b| {
                    m::validation_reads::source_stage(&source, b, || {
                        source.verify().map_err(manufacturing)
                    })
                })?;
                // Complete original documents, not selected demand ranges or trusted
                // deserialized objects. They die before geometric allocations.
                let input_bytes = b.temporary(|b| {
                    let mut remaining = resources
                        .max_input_bytes
                        .checked_sub(raw.len() as u64)
                        .ok_or_else(|| {
                            err("resource_budget", "Frozen child exceeds original input cap")
                        })?;
                    for a in [&origin.original_intent, &origin.original_foundation] {
                        let bytes = deadline.stage(b, |b| read_bytes(a, remaining, b))?;
                        remaining -= bytes.len() as u64;
                    }
                    // Authenticate actual lengths rather than trusting the cheap
                    // metadata preflight across a file replacement. Both this read
                    // and FS04's independent read are charged; the latter must hash
                    // to these same complete bytes. STL has no expanded XML input.
                    for object in source.candidate().objects() {
                        let bytes = deadline.stage(b, |b| {
                            read_bytes(&object.geometry.artifact, remaining / 2, b)
                        })?;
                        remaining -= 2 * bytes.len() as u64;
                    }
                    Ok((resources.max_input_bytes - remaining, 0))
                })?;
                m::validation_reads::without_source_reads(|| {
                    let mut meshes = Vec::new();
                    b.charge(source.candidate().objects().len() as u64 * 2048, 1)?;
                    for object in source.candidate().objects() {
                        meshes.push(deadline.stage(b, |b| {
                            p::load_object(
                                object,
                                &source.request().declaration().features,
                                &policy.accuracy,
                                b,
                            )
                        })?);
                    }
                    deadline.stage(b, |b| {
                        super::verify_source_product(&source, &policy.accuracy, &meshes, b)
                    })?;
                    derive(frozen, &source, &meshes, policy, input_bytes, &deadline, b)
                })
            })
        })?;
        plan.sha256 = deadline.stage(b, |b| hash(&plan, b))?;
        // Temporary raw/source/geometry reservations die here; retain a full
        // conservative allocation reservation for the escaping typed result.
        let before = b.available_bytes()?;
        deadline.stage(b, |b| b.metadata(&plan))?;
        Ok((plan, before - b.available_bytes()?))
    })
}

/// Reopens the same Artifact and independently derives every field. Rehashing
/// invented removed states, omitted obstacles or changed preconditions cannot
/// turn a caller-authored receipt into geometric authority.
pub fn verify_independent_box_pin_extraction(
    plan: &BoxPinExtractionPlan,
    budget: &mut p::WorkBudget,
) -> p::Result<()> {
    budget.temporary(|b| {
        if plan.schema != "3dp/independent-box-pin-extraction/1" || hash(plan, b)? != plan.sha256 {
            return Err(err(
                "extraction_changed",
                "Extraction receipt identity changed",
            ));
        }
        let actual = plan_independent_box_pin_extraction(&plan.frozen, &plan.policy, b)?;
        if &actual != plan {
            return Err(err(
                "extraction_changed",
                "Extraction differs from complete-source route replay",
            ));
        }
        Ok(((), 0))
    })
}
fn hash(plan: &BoxPinExtractionPlan, b: &mut p::WorkBudget) -> p::Result<String> {
    b.temporary(|b| {
        b.metadata(plan)?;
        b.canonical_json_scratch(plan)?;
        let mut value = plan.clone();
        value.sha256.clear();
        let digest = m::canonical_hash(&value).map_err(manufacturing)?;
        Ok((digest, 64))
    })
}
fn check_policy(policy: &BoxPinExtractionPolicy) -> p::Result<()> {
    if !policy.tool.valid()
        || !policy.workcell.valid()
        || !policy.clearance_mm.is_finite()
        || policy.clearance_mm < 0.
        || policy.steps.is_empty()
        || policy.steps.len() > 128
        || policy.protected_features.len() > 128
    {
        return Err(err(
            "extraction_policy",
            "Finite complete tool/cell, clearance and bounded explicit route required",
        ));
    }
    for step in &policy.steps {
        if step.approach_mm.is_empty()
            || step.approach_mm.len() > 8
            || step.withdrawal_mm.is_empty()
            || step.withdrawal_mm.len() > 8
            || step.withdrawal_mm.last() != Some(&policy.park_mm)
            || !step.engagement.valid()
            || !step.pull_distance_mm.is_finite()
            || step.pull_distance_mm <= 0.
        {
            return Err(err(
                "extraction_policy",
                "Bounded approach, positive +X pull and complete return to park required",
            ));
        }
    }
    Ok(())
}
fn mm_box(q: &p::Quantizer, bb: super::Box3) -> BoxMm {
    BoxMm {
        min: bb[0].map(|v| q.mm(v)),
        max: bb[1].map(|v| q.mm(v)),
    }
}
fn contains(outer: &BoxMm, inner: &BoxMm) -> bool {
    (0..3).all(|a| outer.min[a] <= inner.min[a] && inner.max[a] <= outer.max[a])
}
fn intersection(a: &BoxMm, b: &BoxMm) -> Option<BoxMm> {
    let out = BoxMm {
        min: std::array::from_fn(|i| a.min[i].max(b.min[i])),
        max: std::array::from_fn(|i| a.max[i].min(b.max[i])),
    };
    out.valid().then_some(out)
}
// Outward rounding is mandatory even for translated/expanded boxes on the
// policy grid. Existing swept_box_intersects retains its directed intervals.
fn placed(bb: &BoxMm, pose: [f64; 3], margin: f64) -> BoxMm {
    BoxMm {
        min: std::array::from_fn(|i| ((bb.min[i] + pose[i]).next_down() - margin).next_down()),
        max: std::array::from_fn(|i| ((bb.max[i] + pose[i]).next_up() + margin).next_up()),
    }
}
fn margin(parts: &[f64]) -> f64 {
    parts.iter().fold(0., |sum, part| (sum + part).next_up())
}
fn point(q: &p::Quantizer, v: [f64; 3]) -> p::Result<()> {
    for x in v {
        grid(q, x)?;
    }
    Ok(())
}
fn exact_box(q: &p::Quantizer, bb: &BoxMm) -> p::Result<()> {
    if !bb.valid() {
        return Err(err("extraction_geometry", "Positive finite box required"));
    }
    point(q, bb.min)?;
    point(q, bb.max)
}
fn feature_box(source: &m::FrozenPlan, id: &str, q: &p::Quantizer) -> p::Result<BoxMm> {
    let bound = source
        .request()
        .mapped_bounds()
        .iter()
        .find(|f| f.feature_id == id)
        .ok_or_else(|| {
            err(
                "extraction_feature",
                format!("{id}: source-bound box selector required"),
            )
        })?;
    let bb = BoxMm {
        min: std::array::from_fn(|i| {
            bound
                .plate_corners_mm
                .iter()
                .map(|v| v[i])
                .fold(f64::INFINITY, f64::min)
        }),
        max: std::array::from_fn(|i| {
            bound
                .plate_corners_mm
                .iter()
                .map(|v| v[i])
                .fold(f64::NEG_INFINITY, f64::max)
        }),
    };
    exact_box(q, &bb)?;
    if bound
        .plate_corners_mm
        .iter()
        .any(|v| (0..3).any(|a| v[a] != bb.min[a] && v[a] != bb.max[a]))
    {
        return Err(err(
            "extraction_feature",
            format!("{id}: axis-aligned selector required"),
        ));
    }
    Ok(bb)
}
fn box_mesh(mesh: &p::SurfaceMesh, q: &p::Quantizer) -> p::Result<BoxMm> {
    let bb = mm_box(q, mesh_box(mesh, q)?);
    if !bb.valid()
        || mesh.vertices().len() != 8
        || mesh.triangles().len() != 12
        || mesh.component_ids().iter().any(|c| *c != 0)
        || mesh
            .vertices()
            .iter()
            .any(|v| (0..3).any(|a| v[a] != bb.min[a] && v[a] != bb.max[a]))
        || mesh.triangles().iter().any(|face| {
            (0..3)
                .filter(|&a| {
                    face.iter()
                        .all(|&v| mesh.vertices()[v][a] == mesh.vertices()[face[0]][a])
                })
                .count()
                != 1
        })
    {
        return Err(err(
            "extraction_scope",
            format!(
                "{}: one complete closed axis-aligned box required",
                mesh.object.id
            ),
        ));
    }
    Ok(bb)
}
// Six disjoint volumes cover the ENTIRE target outside the declared engagement
// box. A tool may touch target only there, through approach/carry/withdrawal.
fn complement(body: &BoxMm, grasp: &BoxMm) -> Vec<BoxMm> {
    let mut out = Vec::with_capacity(6);
    let mut middle = body.clone();
    for axis in 0..3 {
        let mut low = middle.clone();
        low.max[axis] = grasp.min[axis];
        if low.valid() {
            out.push(low);
        }
        let mut high = middle.clone();
        high.min[axis] = grasp.max[axis];
        if high.valid() {
            out.push(high);
        }
        middle.min[axis] = grasp.min[axis];
        middle.max[axis] = grasp.max[axis];
    }
    out
}
fn failure(code: &str, step: usize, phase: &str, moving: &str, obstacle: &str) -> p::PlanarError {
    let mut out = err(
        code,
        format!("step {step} {phase}: {moving} intersects {obstacle}"),
    );
    out.object_id = Some(obstacle.into());
    out
}

fn derive(
    frozen: &Artifact,
    source: &m::FrozenPlan,
    meshes: &[p::SurfaceMesh],
    policy: &BoxPinExtractionPolicy,
    input_bytes: u64,
    deadline: &SourceDeadline,
    b: &mut p::WorkBudget,
) -> p::Result<BoxPinExtractionPlan> {
    deadline.checkpoint(b)?;
    let q = p::Quantizer::new(&policy.accuracy)?;
    let request = source.request().declaration();
    let bed_plane_mm = q.mm(grid(&q, request.slabs.origin_z_mm)?);
    exact_box(&q, &policy.tool)?;
    exact_box(&q, &policy.workcell)?;
    point(&q, policy.park_mm)?;
    grid(&q, policy.clearance_mm)?;
    check_tool_cell(policy, &q, bed_plane_mm, policy.park_mm)?;
    if placed(&policy.tool, policy.park_mm, policy.clearance_mm).min[0] <= policy.workcell.max[0] {
        return Err(err(
            "extraction_workcell",
            "Initial complete tool must start outside the +X exit",
        ));
    }
    let model = super::source_model(request)?;
    let origin = source.request().generated_support().unwrap(); // authenticated by caller
    let mut fragments = Vec::new();
    b.charge(meshes.len() as u64 * 4096, 1)?;
    for mesh in meshes {
        deadline.checkpoint(b)?;
        b.metadata(&mesh.object)?;
        let bounds = box_mesh(mesh, &q)?;
        if !contains(&policy.workcell, &bounds) {
            return Err(err(
                "extraction_workcell",
                format!(
                    "{}: complete source lies outside declared workcell",
                    mesh.object.id
                ),
            ));
        }
        let contact = match mesh.object.role {
            m::ObjectRole::FinishedModel if mesh.object.pin_contacts.is_empty() => None,
            m::ObjectRole::SacrificialPin if mesh.object.pin_contacts.len() == 1 => {
                Some(mesh.object.pin_contacts[0].clone())
            }
            _ => {
                return Err(err(
                    "extraction_contact_scope",
                    "Only independent single-contact pins and one contact-free model are admitted",
                ));
            }
        };
        fragments.push(ExtractionFragment {
            object_id: mesh.object.id.clone(),
            role: mesh.object.role,
            mesh: mesh.object.geometry.artifact.clone(),
            source_bounds: bounds,
            numerical_error_bound_mm: mesh.numerical_error_bound_mm,
            contact,
            generated_from_template: origin
                .generated_objects
                .iter()
                .any(|o| o.id == mesh.object.id)
                .then(|| origin.policy.template_object.clone()),
        });
    }
    let model_box = &fragments
        .iter()
        .find(|f| f.object_id == model.id)
        .unwrap()
        .source_bounds;
    let mut contacts = BTreeSet::new();
    for pin in fragments.iter().filter(|f| f.contact.is_some()) {
        deadline.checkpoint(b)?;
        b.charge(512, 1)?;
        let contact = pin.contact.as_ref().unwrap();
        let pb = &pin.source_bounds;
        let owns_feature = |id: &str, object: &str| {
            request
                .features
                .iter()
                .any(|f| f.id == id && f.object_id == object)
        };
        if !owns_feature(&contact.model_feature, &model.id)
            || !owns_feature(&contact.pin_feature, &pin.object_id)
            || !contacts.insert(contact.model_feature.clone())
            || !contacts.insert(contact.pin_feature.clone())
            || contact.removal_stage != m::AcceptanceStage::AfterRemoval
            || grid(&q, contact.gap_mm)? <= 0
            || grid(&q, pb.max[2])? + grid(&q, contact.gap_mm)? != grid(&q, model_box.min[2])?
            || grid(&q, pb.min[2])? != grid(&q, bed_plane_mm)?
            || (0..2).any(|a| pb.min[a] < model_box.min[a] || pb.max[a] > model_box.max[a])
        {
            return Err(err(
                "extraction_contact_scope",
                format!(
                    "{}: distinct source-bound bed pin and exact positive underside gap required",
                    pin.object_id
                ),
            ));
        }
        for (id, height) in [
            (&contact.model_feature, model_box.min[2]),
            (&contact.pin_feature, pb.max[2]),
        ] {
            let fb = feature_box(source, id, &q)?;
            if fb.min[2] > height
                || fb.max[2] < height
                || (0..2).any(|a| fb.min[a] > pb.min[a] || fb.max[a] < pb.max[a])
            {
                return Err(err(
                    "extraction_contact_scope",
                    format!("{id}: one entire pin contact footprint required"),
                ));
            }
        }
    }
    for (i, a) in fragments.iter().enumerate() {
        for z in &fragments[i + 1..] {
            deadline.checkpoint(b)?;
            b.charge(0, 1)?;
            let margin = margin(&[
                policy.clearance_mm,
                a.numerical_error_bound_mm,
                z.numerical_error_bound_mm,
            ]);
            if swept_box_intersects(
                &a.source_bounds,
                [0.; 3],
                [0.; 3],
                &placed(&z.source_bounds, [0.; 3], margin),
            ) {
                return Err(failure(
                    "extraction_contact_scope",
                    0,
                    "initial occupancy",
                    &a.object_id,
                    &z.object_id,
                ));
            }
        }
    }
    let mut selected = BTreeSet::new();
    b.metadata(&policy.steps)?;
    if policy.steps.len() + 1 != fragments.len()
        || policy.steps.iter().any(|s| {
            !selected.insert(s.pin_object.clone())
                || !fragments
                    .iter()
                    .any(|f| f.object_id == s.pin_object && f.contact.is_some())
        })
    {
        return Err(err(
            "extraction_contact_scope",
            "Exactly one separate complete step for every pin; no omissions/shared groups/repeats",
        ));
    }
    let mut protected = Vec::new();
    b.metadata(&(&policy.protected_features, &request.requirements))?;
    let mut feature_ids: BTreeSet<String> = policy.protected_features.iter().cloned().collect();
    for r in &request.requirements {
        deadline.checkpoint(b)?;
        if matches!(r.criterion, m::Criterion::PreserveOpening { .. }) {
            feature_ids.extend(r.feature_ids.iter().cloned());
        }
    }
    for id in feature_ids {
        deadline.checkpoint(b)?;
        b.charge(1024 + id.len() as u64, 1)?;
        let bounds = feature_box(source, &id, &q)?;
        let clearance = request
            .requirements
            .iter()
            .filter(|r| r.feature_ids.contains(&id))
            .filter_map(|r| {
                if let m::Criterion::PreserveOpening {
                    minimum_clearance_mm,
                } = r.criterion
                {
                    Some(minimum_clearance_mm)
                } else {
                    None
                }
            })
            .fold(policy.clearance_mm, f64::max);
        if !clearance.is_finite() || clearance < 0. {
            return Err(err("extraction_feature", "Invalid protected clearance"));
        }
        protected.push(ExtractionProtectedRegion {
            feature_id: id,
            bounds,
            minimum_clearance_mm: clearance,
        });
    }
    b.metadata(&fragments)?;
    let state = ExtractionState {
        tool_pose_mm: policy.park_mm,
        fragments: fragments
            .iter()
            .map(|f| FragmentPose {
                object_id: f.object_id.clone(),
                translation_mm: [0.; 3],
                outside_exit: false,
            })
            .collect(),
    };
    b.metadata(&state)?;
    let mut states = vec![state];
    let mut motions = Vec::new();
    check_sweep(
        0,
        "initial park",
        &policy.tool,
        policy.park_mm,
        policy.park_mm,
        0.,
        policy,
        &fragments,
        &protected,
        &states[0],
        None,
        deadline,
        b,
    )?;
    for (index, step) in policy.steps.iter().enumerate() {
        deadline.checkpoint(b)?;
        b.metadata(states.last().unwrap())?;
        let mut state = states.last().unwrap().clone();
        let target = fragments
            .iter()
            .position(|f| f.object_id == step.pin_object)
            .unwrap();
        let fragment = &fragments[target];
        let body = &fragment.source_bounds;
        exact_box(&q, &step.engagement)?;
        let grasp = &step.engagement;
        if !contains(body, grasp)
            || grasp.max[0] != body.max[0]
            || grasp.max[0] - grasp.min[0] > (body.max[0] - body.min[0]) / 4.
            || grasp.min[2] <= body.min[2]
            || grasp.max[2] >= body.max[2]
        {
            return Err(err(
                "extraction_engagement",
                format!(
                    "{}: bounded front-face shaft grasp required; no whole-target waiver",
                    fragment.object_id
                ),
            ));
        }
        b.charge(6 * 128, 1)?;
        let remainder = complement(body, grasp);
        for end in &step.approach_mm {
            deadline.checkpoint(b)?;
            check_tool(
                index,
                "approach",
                policy,
                &q,
                bed_plane_mm,
                &fragments,
                &protected,
                &state,
                target,
                &remainder,
                *end,
                deadline,
                b,
            )?;
            record_motion(
                index,
                "approach",
                state.tool_pose_mm,
                *end,
                None,
                &fragments,
                &mut motions,
                b,
            )?;
            state.tool_pose_mm = *end;
        }
        let tool_at_grasp = placed(&policy.tool, state.tool_pose_mm, 0.);
        if !intersection(body, &tool_at_grasp).is_some_and(|overlap| contains(grasp, &overlap)) {
            return Err(err(
                "extraction_engagement",
                "Tool needs actual positive engagement confined to the declared shaft region",
            ));
        }
        let distance = grid(&q, step.pull_distance_mm)?;
        let delta = [q.mm(distance), 0., 0.];
        let end = [
            q.mm(grid(&q, state.tool_pose_mm[0])? + distance),
            state.tool_pose_mm[1],
            state.tool_pose_mm[2],
        ];
        point(&q, end)?;
        let final_body = placed(body, delta, fragment.numerical_error_bound_mm);
        if !final_body.valid() || final_body.min[0] <= policy.workcell.max[0] {
            return Err(err(
                "extraction_exit",
                format!(
                    "{}: entire fragment including source bound must clear +X exit",
                    fragment.object_id
                ),
            ));
        }
        // No other fragment is excluded, even after its outside_exit transition.
        check_sweep(
            index,
            "pull fragment",
            body,
            [0.; 3],
            delta,
            fragment.numerical_error_bound_mm,
            policy,
            &fragments,
            &protected,
            &state,
            Some(target),
            deadline,
            b,
        )?;
        // Relative tool/engagement pose stays fixed during the rigid carry.
        check_sweep(
            index,
            "pull tool",
            &policy.tool,
            state.tool_pose_mm,
            end,
            0.,
            policy,
            &fragments,
            &protected,
            &state,
            Some(target),
            deadline,
            b,
        )?;
        check_tool_cell(policy, &q, bed_plane_mm, end)?;
        record_motion(
            index,
            "pull",
            state.tool_pose_mm,
            end,
            Some(&fragment.object_id),
            &fragments,
            &mut motions,
            b,
        )?;
        state.tool_pose_mm = end;
        state.fragments[target].translation_mm = delta;
        state.fragments[target].outside_exit = true;
        for end in &step.withdrawal_mm {
            deadline.checkpoint(b)?;
            check_tool(
                index,
                "withdrawal",
                policy,
                &q,
                bed_plane_mm,
                &fragments,
                &protected,
                &state,
                target,
                &remainder,
                *end,
                deadline,
                b,
            )?;
            record_motion(
                index,
                "withdrawal",
                state.tool_pose_mm,
                *end,
                None,
                &fragments,
                &mut motions,
                b,
            )?;
            state.tool_pose_mm = *end;
        }
        // A grasp waiver cannot hide a tool still embedded at the last park.
        // The complete target is an obstacle again after release/withdrawal.
        check_sweep(
            index,
            "park after release",
            &policy.tool,
            state.tool_pose_mm,
            state.tool_pose_mm,
            0.,
            policy,
            &fragments,
            &protected,
            &state,
            None,
            deadline,
            b,
        )?;
        b.metadata(&state)?;
        states.push(state);
    }
    deadline.checkpoint(b)?;
    b.metadata(&(frozen, policy, &fragments, &protected, &states, &motions))?;
    b.canonical_json_scratch(origin)?;
    Ok(BoxPinExtractionPlan {
        schema: "3dp/independent-box-pin-extraction/1".into(),
        sha256: String::new(),
        implementation_sha256: evidence::implementation_identity("native_support_removal"),
        frozen: frozen.clone(),
        request_sha256: source.request_sha256().into(),
        candidate_sha256: source.candidate_sha256().into(),
        target_sha256: source.plan().target_sha256().into(),
        generated_origin_sha256: m::canonical_hash(origin).map_err(manufacturing)?,
        input_bytes,
        bed_plane_mm,
        policy: policy.clone(),
        fragments,
        protected,
        states,
        motions,
        scope: format!(
            "{SCOPE}; input accounting: two independently {}-byte-bounded read counters (consumer artifact/geometry and FS01 source documents); input_bytes is consumer only, not total operation IO",
            request.resources.max_input_bytes
        ),
    })
}
fn check_tool_cell(
    policy: &BoxPinExtractionPolicy,
    q: &p::Quantizer,
    bed_plane_mm: f64,
    pose: [f64; 3],
) -> p::Result<()> {
    point(q, pose)?;
    let bounds = placed(&policy.tool, pose, policy.clearance_mm);
    if bounds.min[2] < bed_plane_mm {
        return Err(err(
            "extraction_bed_plane",
            "Complete tool crosses the frozen source slab-origin bed plane",
        ));
    }
    if !bounds.valid()
        || bounds.min[0] < policy.workcell.min[0]
        || (1..3).any(|a| {
            bounds.min[a] < policy.workcell.min[a] || bounds.max[a] > policy.workcell.max[a]
        })
    {
        return Err(err(
            "extraction_workcell",
            "Complete tool exceeds allowed cell/positive-X corridor",
        ));
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
fn check_tool(
    step: usize,
    phase: &str,
    policy: &BoxPinExtractionPolicy,
    q: &p::Quantizer,
    bed_plane_mm: f64,
    fragments: &[ExtractionFragment],
    protected: &[ExtractionProtectedRegion],
    state: &ExtractionState,
    target: usize,
    remainder: &[BoxMm],
    end: [f64; 3],
    deadline: &SourceDeadline,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    check_tool_cell(policy, q, bed_plane_mm, state.tool_pose_mm)?;
    check_tool_cell(policy, q, bed_plane_mm, end)?;
    if (0..3).filter(|&a| state.tool_pose_mm[a] != end[a]).count() != 1 {
        return Err(err(
            "extraction_policy",
            "Every tool leg must change exactly one axis",
        ));
    }
    check_sweep(
        step,
        phase,
        &policy.tool,
        state.tool_pose_mm,
        end,
        0.,
        policy,
        fragments,
        protected,
        state,
        Some(target),
        deadline,
        b,
    )?;
    for rest in remainder {
        deadline.checkpoint(b)?;
        b.charge(0, 1)?;
        if swept_box_intersects(
            &policy.tool,
            state.tool_pose_mm,
            end,
            &placed(
                rest,
                state.fragments[target].translation_mm,
                margin(&[
                    policy.clearance_mm,
                    fragments[target].numerical_error_bound_mm,
                ]),
            ),
        ) {
            return Err(failure(
                "extraction_engagement",
                step,
                phase,
                "tool outside grasp",
                &fragments[target].object_id,
            ));
        }
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
fn check_sweep(
    step: usize,
    phase: &str,
    moving: &BoxMm,
    start: [f64; 3],
    end: [f64; 3],
    moving_error: f64,
    policy: &BoxPinExtractionPolicy,
    fragments: &[ExtractionFragment],
    protected: &[ExtractionProtectedRegion],
    state: &ExtractionState,
    excluded: Option<usize>,
    deadline: &SourceDeadline,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    deadline.checkpoint(b)?;
    for (index, other) in fragments.iter().enumerate() {
        deadline.checkpoint(b)?;
        if Some(index) == excluded {
            continue;
        }
        b.charge(0, 1)?;
        let obstacle = placed(
            &other.source_bounds,
            state.fragments[index].translation_mm,
            margin(&[
                policy.clearance_mm,
                moving_error,
                other.numerical_error_bound_mm,
            ]),
        );
        if swept_box_intersects(moving, start, end, &obstacle) {
            return Err(failure(
                "extraction_collision",
                step,
                phase,
                "moving occupancy",
                &other.object_id,
            ));
        }
    }
    for region in protected {
        deadline.checkpoint(b)?;
        b.charge(0, 1)?;
        if swept_box_intersects(
            moving,
            start,
            end,
            &placed(
                &region.bounds,
                [0.; 3],
                margin(&[region.minimum_clearance_mm, moving_error]),
            ),
        ) {
            return Err(failure(
                "extraction_protected",
                step,
                phase,
                "moving occupancy",
                &region.feature_id,
            ));
        }
    }
    Ok(())
}
fn record_motion(
    step: usize,
    phase: &str,
    start: [f64; 3],
    end: [f64; 3],
    moving: Option<&str>,
    fragments: &[ExtractionFragment],
    motions: &mut Vec<ExtractionMotion>,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    b.metadata(&fragments)?;
    b.charge(512, 1)?;
    motions.push(ExtractionMotion {
        step,
        phase: phase.into(),
        start_mm: start,
        end_mm: end,
        moving_fragment: moving.map(str::to_owned),
        obstacles: fragments
            .iter()
            .filter(|f| moving != Some(f.object_id.as_str()))
            .map(|f| f.object_id.clone())
            .collect(),
    });
    Ok(())
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn generation_identity_is_the_support_stage_not_the_extraction_consumer() {
        assert_eq!(
            super::super::identity(),
            evidence::implementation_identity("native_support")
        );
        assert_ne!(
            super::super::identity(),
            evidence::implementation_identity("native_support_removal")
        );
    }

    #[test]
    fn source_deadline_stops_next_stage_without_resetting_caller_work_or_input() {
        let source_seconds = 120;
        let resources = m::ResourceBudget {
            memory_bytes: 1024 * 1024,
            max_input_bytes: 16,
            wall_time_seconds: 240,
            max_candidates: 1,
        };
        let mut b = p::WorkBudget::with_work_limit(&resources, 100).unwrap();
        let live = SourceDeadline::new(Instant::now(), source_seconds).unwrap();
        live.stage(&mut b, |b| b.input(13)).unwrap();
        // Deterministic elapsed source time; no sleep, timing race, source-limit
        // change or fresh/reset caller budget. The caller is still unexpired.
        let expired = SourceDeadline {
            expires: Instant::now(),
        };
        let remaining_work = b.backend_allowance().0;
        let mut entered_next_stage = false;
        let error = expired
            .stage(&mut b, |b| {
                entered_next_stage = true;
                b.input(1)
            })
            .unwrap_err();
        assert_eq!(error.code, "resource_budget");
        assert_eq!(
            error.message,
            "Original extraction source wall-time cap exhausted"
        );
        assert!(!entered_next_stage);
        b.checkpoint().unwrap();
        assert_eq!(b.backend_allowance().0, remaining_work);
        let error = b.input(4).unwrap_err();
        assert_eq!(
            error.message,
            "Geometry input/expanded XML exceeds remaining byte allowance."
        );
        // Source expiry cannot mask explicit caller cancellation either.
        b.cancel();
        assert_eq!(expired.checkpoint(&b).unwrap_err().code, "cancelled");
    }
}
