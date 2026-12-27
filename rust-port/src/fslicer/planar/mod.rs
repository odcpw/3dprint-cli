//! FS04 native, strict mesh sections. Geometry qualification is not print qualification.
//! Source edges are joined only by exact coordinates; repairs require a new source.
mod budget;
mod contact_layers;
mod generated;
mod layers;
mod mesh;
mod numeric;
mod orientation;
mod polygon;
mod section;

pub use contact_layers::{ContactLayerRecipe, ContactPlaneProof, SectionPolicy};
/// Generated-output normalization for callers outside `planar`: strict, then
/// the recorded tolerant assembly on a tolerable refusal (I5).
pub(crate) use polygon::normalize_generated_rings_tolerant as normalize_generated_rings;
pub use generated::{
    GeneratedCandidateAttempt, GeneratedCandidateMethod, GeneratedOrientationCorrection,
    GeneratedSnap, GeneratedTopology,
};
pub use layers::{
    FinalLayerAction, ProfiledSlabs, ResolvedLayerPolicy, profiled_slabs, resolve_layer_policy,
};
pub use budget::WorkBudget;
pub use mesh::{
    Admission, FeatureReference, MeshAdmission, MeshDefect, SurfaceMesh, load_object,
    load_object_with,
};
pub use numeric::{AccuracyPolicy, Quantizer};
pub use orientation::{
    OrientationCandidateRecord, PreparedOrientationCandidate,
    prepare_inward_convex_shell_candidate, verify_orientation_candidate,
};
pub use polygon::{BooleanOp, OffsetJoin, PolygonOperation, PolygonSet, Region, Ring};
pub use section::{
    AttributedSegment, DONOR_RESOLUTION_MM, LayerSection, LayerSlab, RingLink, SectionOptions,
    SectionProfile, SectionRepair, SectionReport, SimplificationSummary, fixed_slabs, section_mesh,
    section_mesh_with,
};

use crate::manufacturing::{FrozenPlan, ProfileIdentity};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImplementationIdentity {
    pub name: String,
    pub sources_sha256: BTreeMap<String, String>,
    pub cargo_manifest_sha256: String,
    pub cargo_lock_sha256: String,
    pub compiler_sha256: String,
    pub rustc_version: String,
    pub target: String,
}
/// Crate version identity of the sectioning stage plus the build facts that
/// bound the compiled polygon backend: the vendored backend sources, the
/// toolchain and target, the crate manifest and the dependency lock. No
/// source text of this crate is hashed, so sections and their hashes are
/// comparable across builds of one version.
pub fn implementation_identity() -> ImplementationIdentity {
    let mut sources_sha256 = BTreeMap::new();
    sources_sha256.insert(
        "crate".into(),
        crate::evidence::implementation_identity("planar"),
    );
    sources_sha256.insert(
        "vendor/clipper2-rust".into(),
        env!("THREEDP_POLYGON_BACKEND_SHA256").into(),
    );
    ImplementationIdentity {
        name: "fs04-strict-1".into(),
        sources_sha256,
        cargo_manifest_sha256: crate::evidence::digest_bytes(include_bytes!("../../../Cargo.toml")),
        cargo_lock_sha256: crate::evidence::digest_bytes(include_bytes!("../../../Cargo.lock")),
        compiler_sha256: env!("THREEDP_POLYGON_COMPILER_SHA256").into(),
        rustc_version: env!("THREEDP_POLYGON_RUSTC").into(),
        target: env!("THREEDP_POLYGON_TARGET").into(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanarError {
    pub code: String,
    pub message: String,
    pub object_id: Option<String>,
    pub faces: Vec<u64>,
}
impl std::fmt::Display for PlanarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for PlanarError {}
pub type Result<T> = std::result::Result<T, PlanarError>;
pub(crate) fn error(code: &str, message: impl Into<String>) -> PlanarError {
    PlanarError {
        code: code.into(),
        message: message.into(),
        object_id: None,
        faces: vec![],
    }
}
pub(crate) fn located(
    code: &str,
    message: impl Into<String>,
    object: &str,
    faces: &[usize],
) -> PlanarError {
    PlanarError {
        code: code.into(),
        message: message.into(),
        object_id: Some(object.into()),
        faces: faces.iter().map(|&x| x as u64).collect(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Point {
    pub x: i64,
    pub y: i64,
}

/// Exact per-object source top before any common profile schedule handling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SectionSourceExtent {
    pub object_id: String,
    pub source_sha256: String,
    pub top_mm: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SectionedPlan {
    pub schema: &'static str,
    pub implementation: ImplementationIdentity,
    pub request_sha256: String,
    pub candidate_sha256: String,
    pub process: ProfileIdentity,
    pub accuracy: AccuracyPolicy,
    pub slabs: Vec<LayerSlab>,
    pub source_extents: Vec<SectionSourceExtent>,
    /// None means geometry sampling only, never executable layer qualification.
    pub layer_policy: Option<ResolvedLayerPolicy>,
    pub final_layer_action: Option<FinalLayerAction>,
    pub section_policy: SectionPolicy,
    pub contact_layer_recipe: Option<ContactLayerRecipe>,
    pub layer_status: &'static str,
    /// Object boundaries and sacrificial roles remain separate. No implicit union.
    pub objects: Vec<Vec<LayerSection>>,
    /// Per object: tolerant mesh admission counts and located defects.
    pub mesh_admission: Vec<MeshAdmission>,
    /// Every located sectioning repair (joins, gap closes, unions, fallbacks).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub section_repairs: Vec<SectionRepair>,
    /// Per object: section simplification summary (requested and measured).
    pub section_simplification: Vec<SimplificationSummary>,
    /// Per object: ring continuity between consecutive layers.
    pub ring_continuity: Vec<Vec<RingLink>>,
}

/// Same-operation FS04 authority. Only the verified producers below can create
/// this value. The public SectionedPlan remains inspectable/mutable evidence;
/// it cannot be converted back into this immutable source-derived product.
/// No Deserialize, mutable accessor or public constructor is provided.
pub(crate) struct SourceSections {
    sections: SectionedPlan,
}
impl SourceSections {
    pub(crate) fn sections(&self) -> &SectionedPlan {
        &self.sections
    }
    pub(crate) fn into_sections(self) -> SectionedPlan {
        self.sections
    }
}

pub fn section_plan(
    plan: &FrozenPlan,
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<SectionedPlan> {
    section_plan_with_policy(plan, policy, SectionPolicy::Profile, budget)
}

/// Explicit source-derived refinement, retaining the same frozen request and
/// original source/profile bytes. The policy carries no caller-authored planes.
pub fn section_plan_with_policy(
    plan: &FrozenPlan,
    policy: &AccuracyPolicy,
    section_policy: SectionPolicy,
    budget: &mut WorkBudget,
) -> Result<SectionedPlan> {
    section_plan_source_with_policy(plan, policy, section_policy, budget)
        .map(SourceSections::into_sections)
}

pub(crate) fn section_plan_source_with_policy(
    plan: &FrozenPlan,
    policy: &AccuracyPolicy,
    section_policy: SectionPolicy,
    budget: &mut WorkBudget,
) -> Result<SourceSections> {
    budget.checkpoint()?;
    // Verify source documents in their own arena, before mesh/section storage.
    // An auxiliary replay's enclosing allowance remains cumulative across this
    // stage and earlier native validation; it cannot reset through sectioning.
    crate::manufacturing::validation_reads::with_budget(
        plan.request().declaration().resources.max_input_bytes,
        budget,
        |b| {
            crate::manufacturing::validation_reads::source_stage(plan, b, || {
                plan.verify()
                    .map_err(|e| error("request_changed", format!("{e:?}")))
            })?;
            crate::manufacturing::validation_reads::without_source_reads(|| {
                section_plan_source_policy_verified(plan, policy, section_policy, b)
            })
        },
    )
}

/// Internal geometry stage. Caller must verify the same FrozenPlan in its
/// current operation before entry. No FS01 source parser is invoked here;
/// mesh/profile readers continue to charge actual input and retained geometry.
pub(crate) fn section_plan_verified(
    plan: &FrozenPlan,
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<SectionedPlan> {
    section_plan_policy_verified(plan, policy, SectionPolicy::Profile, budget)
}

pub(crate) fn section_plan_policy_verified(
    plan: &FrozenPlan,
    policy: &AccuracyPolicy,
    section_policy: SectionPolicy,
    budget: &mut WorkBudget,
) -> Result<SectionedPlan> {
    section_plan_source_policy_verified(plan, policy, section_policy, budget)
        .map(SourceSections::into_sections)
}

/// Construct authority only after this operation verified the same FrozenPlan;
/// retain the existing B1 guard and actual bounded mesh/profile reads.
pub(crate) fn section_plan_source_policy_verified(
    plan: &FrozenPlan,
    policy: &AccuracyPolicy,
    section_policy: SectionPolicy,
    budget: &mut WorkBudget,
) -> Result<SourceSections> {
    budget.checkpoint()?;
    crate::manufacturing::validation_reads::require_zero_read_guard()?;
    // Opt-in stage counter (FSLICER_PROFILE_MESH): one line per full mesh
    // sectioning of a plan, so a run can prove it sectioned exactly once.
    if std::env::var_os("FSLICER_PROFILE_MESH").is_some() {
        eprintln!(
            "fslicer_stage_event {}",
            serde_json::json!({"event":"mesh_sectioning","request_sha256":plan.request_sha256(),"section_policy":section_policy})
        );
    }
    let request = plan.request().declaration();
    let mut meshes = Vec::new();
    for object in plan.candidate().objects() {
        meshes.push(load_object_with(
            object,
            &request.features,
            policy,
            Admission::Tolerant,
            budget,
        )?);
    }
    crate::native_support::verify_source_product(plan, policy, &meshes, budget)?;
    let top = meshes
        .iter()
        .map(|m| m.bounds_mm[1][2])
        .fold(f64::NEG_INFINITY, f64::max);
    if meshes
        .iter()
        .any(|m| m.bounds_mm[0][2] < request.slabs.origin_z_mm)
    {
        return Err(error(
            "below_slab_origin",
            "Source extends below the declared slab origin; no automatic bed drop.",
        ));
    }
    let (slabs, layer_policy, final_layer_action, layer_status) = if let Some(references) =
        &request.layer_policy
    {
        let resolved =
            resolve_layer_policy(&request.machine, &request.process, references, budget)?;
        let schedule = profiled_slabs(&request.slabs, top, &resolved, policy, budget)?;
        (
            schedule.slabs,
            Some(schedule.policy),
            Some(schedule.final_action),
            "profile_resolved_geometry; physical and downstream toolpath qualification remain separate",
        )
    } else {
        (
            fixed_slabs(&request.slabs, top, policy, budget)?,
            None,
            None,
            "geometry_only_uniform_request; not executable layer qualification",
        )
    };
    let (slabs, contact_layer_recipe) = match section_policy {
        SectionPolicy::Profile => (slabs, None),
        SectionPolicy::DeclaredPinContacts => {
            contact_layers::refine(plan, &meshes, slabs, layer_policy.as_ref(), policy, budget)?
        }
    };
    budget.charge(meshes.len() as u64 * 256, meshes.len() as u64)?;
    let mut source_extents = Vec::with_capacity(meshes.len());
    for mesh in &meshes {
        budget.metadata(&(&mesh.object.id, &mesh.object.geometry.artifact.sha256))?;
        source_extents.push(SectionSourceExtent {
            object_id: mesh.object.id.clone(),
            source_sha256: mesh.object.geometry.artifact.sha256.clone(),
            top_mm: mesh.bounds_mm[1][2],
        });
    }
    let options = SectionOptions::for_policy(policy);
    let mut objects = Vec::with_capacity(meshes.len());
    let mut section_repairs = Vec::new();
    let mut section_simplification = Vec::with_capacity(meshes.len());
    let mut ring_continuity = Vec::with_capacity(meshes.len());
    for mesh in &meshes {
        let report = section_mesh_with(mesh, &slabs, policy, &options, budget)?;
        objects.push(report.layers);
        section_repairs.extend(report.repairs);
        section_simplification.push(report.simplification);
        ring_continuity.push(report.continuity);
    }
    let mesh_admission = meshes.iter().map(|m| m.admission.clone()).collect();
    budget.checkpoint()?;
    Ok(SourceSections {
        sections: SectionedPlan {
            schema: "3dp/planar-sections/1",
            implementation: implementation_identity(),
            request_sha256: plan.request_sha256().into(),
            candidate_sha256: plan.candidate_sha256().into(),
            process: request.process.clone(),
            accuracy: policy.clone(),
            slabs,
            source_extents,
            layer_policy,
            final_layer_action,
            section_policy,
            contact_layer_recipe,
            layer_status,
            objects,
            mesh_admission,
            section_repairs,
            section_simplification,
            ring_continuity,
        },
    })
}

#[cfg(test)]
mod source_sections_tests;
