//! Bounded native edits: derive one candidate, verify, then publish one revision.
#[path = "transaction_blend.rs"]
mod transaction_blend;
#[path = "transaction_construct.rs"]
mod transaction_construct;
#[path = "transaction_cut.rs"]
mod transaction_cut;
#[path = "transaction_offset.rs"]
mod transaction_offset;
#[path = "transaction_repair.rs"]
mod transaction_repair;
#[path = "transaction_text.rs"]
pub mod transaction_text;
pub use transaction_construct::ConstructParams;
pub use transaction_offset::{ClearanceOrigin, GapScope, OffsetVerification};

use super::adapters::blender::{self as blender_adapter, AttemptHandle, BlenderCandidate, BlenderParams};
use super::check::{CheckName, CheckOptions, CheckStatus, ShellScope};
use super::spatial::FaceRef;
use super::construct_candidate::ConstructCandidate;
use super::cut_candidate::{self, CutCandidate};
use super::feature::{self, FeatureLimits, Resolution, ResolvedFeature};
use super::intent::IntentLimits;
use super::intersection::IntersectionScope;
use super::lineage_store::{self, LineageStoreLimits};
use super::mesh::{ImportLimits, ModelAsset, ModelError, ModelResult};
use super::observation::ModelBinding;
use super::operations::{
    self, Candidate, CutParams, EditLimits, InflateParams, OffsetParams, PlaceParams,
    RepairParams, TaubinParams, TransformParams, Work,
};
use super::repair_candidate::RepairCandidate;
use super::select::{Connectivity, FaceSet};
use super::select_store::{self, SelectionRef, SelectionStoreLimits};
use super::transaction_store::{
    self as publication, EditMode, EditTrace, Publication, PublicationLimits, RequestKey,
};
use super::{requests, store, transaction_budget as memory};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;

pub const EDIT_SCHEMA: &str = "3dp/model-edit-request/1";
pub const ACCEPT_SCHEMA: &str = "3dp/model-accept-request/1";
pub const UNDO_SCHEMA: &str = "3dp/model-undo-request/1";
const MAX_OPERATIONS: usize = 64;

#[derive(Serialize)]
struct OperationTrace<'a> {
    id: &'a str,
    source: &'a Value,
    source_membership_sha256: &'a str,
    source_faces: usize,
    effect: &'a operations::Effect,
}

/// The cut's geometry and lineage reports are compact counts/loop summaries. The dense
/// per-face origins, corner traces and CSR stay in typed binary buffers, never effects JSON.
#[derive(Serialize)]
struct CutOperationTrace<'a> {
    id: &'a str,
    source: &'a Value,
    source_membership_sha256: &'a str,
    source_faces: usize,
    effect: &'a operations::Effect,
    cut: &'a cut_candidate::CutCandidateSummary,
    report: &'a operations::CutReport,
    semantics: &'a Option<super::cut_semantics::CutSemanticsProof>,
}

#[derive(Serialize)]
struct RepairOperationTrace<'a> {
    id: &'a str,
    source: &'a Value,
    source_membership_sha256: &'a str,
    source_faces: usize,
    effect: &'a operations::Effect,
    repair: &'a cut_candidate::CutCandidateSummary,
    report: &'a operations::repair_stitch::StitchBatchReport,
}

#[derive(Serialize)]
struct BlenderOperationTrace<'a> {
    id: &'a str,
    source: &'a Value,
    source_membership_sha256: &'a str,
    source_faces: usize,
    effect: &'a operations::Effect,
    installed: &'a cut_candidate::CutCandidateSummary,
    blender: &'a blender_adapter::AdapterReport,
}

#[derive(Serialize)]
struct ConstructOperationTrace<'a> {
    id: &'a str,
    source: &'a Value,
    source_membership_sha256: &'a str,
    source_faces: usize,
    effect: &'a operations::Effect,
    construct: &'a cut_candidate::CutCandidateSummary,
    report: &'a operations::construct_kernel::ConstructReport,
}

enum ActiveCandidate<'a> {
    Regular(Candidate<'a>),
    Cut {
        result: CutCandidate,
        work: Work,
    },
    Repair {
        result: RepairCandidate,
        work: Work,
    },
    Construct {
        result: ConstructCandidate,
        work: Work,
    },
    Blender {
        result: BlenderCandidate,
        work: Work,
    },
}

impl ActiveCandidate<'_> {
    fn asset(&self) -> &ModelAsset {
        match self {
            Self::Regular(candidate) => candidate.asset(),
            Self::Cut { result, .. } => &result.asset,
            Self::Repair { result, .. } => &result.asset,
            Self::Construct { result, .. } => &result.asset,
            Self::Blender { result, .. } => &result.asset,
        }
    }
    fn mapping(&self) -> &dyn feature::edit_carry::MembershipMap {
        match self {
            Self::Regular(candidate) => candidate.mapping(),
            Self::Cut { result, .. } => &result.mapping,
            Self::Repair { result, .. } => &result.mapping,
            Self::Construct { result, .. } => &result.mapping,
            Self::Blender { result, .. } => &result.mapping,
        }
    }
    fn work(&self) -> &Work {
        match self {
            Self::Regular(candidate) => candidate.work(),
            Self::Cut { work, .. }
            | Self::Repair { work, .. }
            | Self::Construct { work, .. }
            | Self::Blender { work, .. } => work,
        }
    }
    fn work_mut(&mut self) -> &mut Work {
        match self {
            Self::Regular(candidate) => candidate.work_mut(),
            Self::Cut { work, .. }
            | Self::Repair { work, .. }
            | Self::Construct { work, .. }
            | Self::Blender { work, .. } => work,
        }
    }
    fn verify_preservation(&mut self) -> ModelResult<operations::PreservationReport> {
        match self {
            Self::Regular(candidate) => candidate.verify_preservation(),
            Self::Cut { result, work } => {
                work.check()?;
                // The adapter compared every selected unchanged row/corner and each
                // protected face. Other objects are exact source clones, but they do not
                // inflate a counter named `kept_faces_compared` without that scan.
                let kept = result.summary.unchanged_faces;
                Ok(operations::PreservationReport {
                    objects: result.asset.objects.len() as u64,
                    kept_faces_compared: kept,
                    corners_compared: kept.saturating_mul(3),
                    removed_faces: result.summary.removed_parent_faces,
                    changed_corners: 0,
                    transforms_changed: 0,
                })
            }
            Self::Repair { result, work } => {
                work.check()?;
                // The repair adapter compared every selected unchanged row/corner and each
                // protected face. Other objects are exact source clones, but they do not
                // inflate a counter named `kept_faces_compared` without that scan.
                let kept = result.summary.unchanged_faces;
                Ok(operations::PreservationReport {
                    objects: result.asset.objects.len() as u64,
                    kept_faces_compared: kept,
                    corners_compared: kept.saturating_mul(3),
                    removed_faces: result.summary.removed_parent_faces,
                    changed_corners: 0,
                    transforms_changed: 0,
                })
            }
            Self::Construct { result, work } => {
                work.check()?;
                // The construct adapter compared every selected unchanged row/corner and each
                // protected face. Other objects are exact source clones, but they do not
                // inflate a counter named `kept_faces_compared` without that scan.
                let kept = result.summary.unchanged_faces;
                Ok(operations::PreservationReport {
                    objects: result.asset.objects.len() as u64,
                    kept_faces_compared: kept,
                    corners_compared: kept.saturating_mul(3),
                    removed_faces: result.summary.removed_parent_faces,
                    changed_corners: 0,
                    transforms_changed: 0,
                })
            }
            Self::Blender { result, work } => {
                work.check()?;
                // install_local compared every unchanged row/corner of the selected object
                // and each protected face; other objects are exact source clones.
                let kept = result.summary.unchanged_faces;
                Ok(operations::PreservationReport {
                    objects: result.asset.objects.len() as u64,
                    kept_faces_compared: kept,
                    corners_compared: kept.saturating_mul(3),
                    removed_faces: result.summary.removed_parent_faces,
                    changed_corners: 0,
                    transforms_changed: 0,
                })
            }
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum ChecksTrace<'a> {
    Completed(&'a super::check::CheckReport),
    Unchecked {
        intersections: &'static str,
        reason: &'static str,
    },
}

#[derive(Serialize)]
struct EffectsTrace<'a> {
    operations: &'a [Value],
    preservation: &'a operations::PreservationReport,
    features: &'a feature::edit_carry::CarrySummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    lineage: Option<&'a super::lineage::LineageReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lineage_validator_step_reservation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lineage_admitted_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lineage_raw_bytes: Option<u64>,
    checks: ChecksTrace<'a>,
    /// Sections that passed only because every remaining finding is a tolerated parent finding.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tolerated: Vec<Value>,
    implementation_sha256: &'a str,
    work_steps: u64,
    peak_admitted_bytes: u64,
    geometry_scope: &'static str,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditSelection {
    Stored { selection: SelectionRef },
    Feature { name: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Smooth {
        parameters: TaubinParams,
    },
    Transform {
        parameters: TransformParams,
    },
    Place {
        parameters: PlaceParams,
    },
    /// One declared whole-object similarity (uniform scale + translation), baked by default.
    /// Protected faces move only through its recorded, re-verified mapping.
    Similarity {
        parameters: operations::SimilarityParams,
    },
    RemoveComponents {
        connectivity: Connectivity,
    },
    Cut {
        parameters: CutParams,
    },
    Construct {
        parameters: ConstructParams,
    },
    Repair {
        parameters: RepairParams,
    },
    OffsetThicken {
        parameters: OffsetParams,
        verification: OffsetVerification,
    },
    /// A pinned headless-Blender script through the declared adapter (non-native backend).
    Blender {
        parameters: BlenderParams,
    },
    /// A rolling-ball fillet confined to a natively computed band around the join of an
    /// attached base, produced by the declared Blender adapter (non-native backend).
    Blend {
        parameters: transaction_blend::BlendParams,
    },
    /// Free-standing local thickening to a declared minimum wall (no facing gap needed).
    Inflate {
        parameters: InflateParams,
    },
    /// Exact attached text (emboss or engrave) from a declared font, built by the declared
    /// Blender adapter in whole mode and re-verified natively (non-native backend).
    Text {
        parameters: transaction_text::TextParams,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedOperation {
    pub id: String,
    pub selection: EditSelection,
    pub edit: Operation,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequiredChecks {
    pub checks: Vec<CheckName>,
    #[serde(default)]
    pub options: CheckOptions,
    /// Blender adapter edits only: parent findings the result may still contain, exactly. A
    /// section then passes when its coverage is complete, every finding is located, and each
    /// located finding lies wholly on unchanged faces that formed the same finding in the
    /// parent. Anything new, anything on a changed or generated face, refuses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tolerate: Vec<ToleratedFinding>,
}

/// One parent finding by check, kind and sorted parent faces.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToleratedFinding {
    pub check: CheckName,
    pub kind: String,
    pub faces: Vec<FaceRef>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditObservation {
    pub output: PathBuf,
    pub request: requests::ObserveRequest,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditRequest {
    pub schema: String,
    pub request_id: String,
    pub expected_parent: ModelBinding,
    pub operations: Vec<NamedOperation>,
    /// Additional existing features to protect for this request. Declared
    /// protected features are always protected, regardless of this list.
    #[serde(default)]
    pub protect: Vec<String>,
    #[serde(default)]
    pub propose: bool,
    #[serde(default)]
    pub limits: EditLimits,
    #[serde(default)]
    pub selection_limits: SelectionStoreLimits,
    #[serde(default)]
    pub feature_limits: FeatureLimits,
    #[serde(default)]
    pub publication_limits: PublicationLimits,
    #[serde(default)]
    pub require: Option<RequiredChecks>,
    /// Images are a post-commit view of the exact result. An image failure is
    /// explicitly nonfatal and never hides a committed geometry revision.
    #[serde(default)]
    pub observation: Option<EditObservation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptRequest {
    pub schema: String,
    pub request_id: String,
    pub expected_parent: ModelBinding,
    pub proposal: ModelBinding,
    #[serde(default)]
    pub limits: PublicationLimits,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UndoRequest {
    pub schema: String,
    pub request_id: String,
    pub expected_parent: ModelBinding,
    #[serde(default)]
    pub limits: PublicationLimits,
}

pub fn accept(document: &Path, request: &AcceptRequest) -> ModelResult<Publication> {
    requests::require_schema(&request.schema, ACCEPT_SCHEMA)?;
    let key = RequestKey {
        id: request.request_id.clone(),
        sha256: publication::digest_request(request, &request.limits)?,
    };
    publication::accept_proposal(
        document,
        &request.expected_parent,
        &request.proposal,
        &key,
        &request.limits,
    )
}

pub fn undo(document: &Path, request: &UndoRequest) -> ModelResult<Publication> {
    requests::require_schema(&request.schema, UNDO_SCHEMA)?;
    let key = RequestKey {
        id: request.request_id.clone(),
        sha256: publication::digest_request(request, &request.limits)?,
    };
    let canonical = serde_json::to_value(request)
        .map_err(|e| error("edit_invalid", "request", e.to_string(), 2))?;
    publication::undo_one(
        document,
        &request.expected_parent,
        &key,
        canonical,
        &request.limits,
    )
}

fn publication_value(published: Publication) -> Value {
    json!({"model":published.resulting,"current_head":published.current_head,
        "edit":published,"manufacturing_checks":"unchecked"})
}

pub fn accept_from_request(document: &Path, path: &Path) -> ModelResult<Value> {
    let request: AcceptRequest = requests::read_request(path)?;
    Ok(publication_value(accept(document, &request)?))
}

pub fn undo_from_request(document: &Path, path: &Path) -> ModelResult<Value> {
    let request: UndoRequest = requests::read_request(path)?;
    Ok(publication_value(undo(document, &request)?))
}

pub fn contract() -> Value {
    json!({
        "edit_schema":EDIT_SCHEMA,"accept_schema":ACCEPT_SCHEMA,"undo_schema":UNDO_SCHEMA,
        "default_limits":EditLimits::default(),
        "default_publication_limits":PublicationLimits::default(),
        "operations":["smooth","transform","place","similarity","remove_components","cut","construct","offset_thicken","inflate","repair","blender","blend","text"],
        "similarity":"One whole-object similarity: {uniform_scale, pivot_mm, translate_mm, store: bake|instance}. bake (default) writes world(total, p) into mesh-local positions and sets the object transform to identity (needs a pure uniform-scale total, no rotation); instance changes only the object transform. Protected faces move only through this recorded mapping: the candidate is re-verified bit-for-bit against it and each protected feature's carried state records it.",
        "blender":blender_adapter::contract(),
        "blend":transaction_blend::contract(),
        "text":transaction_text::contract(),
        "selection":"Exact parent SelectionRef, or an exact feature name resolved on that parent; arbitrary anatomy inference is outside the kernel.",
        "construct":{"operations":["union","difference","intersection"],"primitives":["box","elliptic_cylinder","elliptic_profile","polygon_prism","elliptic_revolve"],"elliptic_revolve":{"segments":"4..4096, divisible by four","profile_rz":"3..128 finite normalized [radius_fraction,height_fraction] points in [0,1]^2; maximum radius1 and full height0..1; omit repeated closing point","axis":"No axis contact, or exactly two adjacent axis endpoints joined along the axis; single/separated contacts and pinches refuse","dimensions":"width_mm and depth_mm are the full maximum footprint at center_xy_mm; height_mm spans z_min_mm to z_min_mm+height_mm","winding":"Either direction accepted; normalized deterministically","surface":"Simple closed meridian rotated around z; supports bores, horizontal ledges and welded axis tips; piecewise-linear profile, no curved fillet"},"polygon_prism":{"outline_uv":"3..4096 finite points in [0,1]^2, attaining both extrema on each axis; omit repeated closing vertex","dimensions":"width_mm and depth_mm scale the outline bounding box at center_xy_mm; height_mm extrudes vertically from z_min_mm","winding":"Either direction accepted; clockwise input becomes counterclockwise deterministically","surface":"One simple outline, flat caps respecting concavity, vertical walls; no disjoint outlines","holes":"Optional 0..32 holes in world mm: circle (circumscribes diameter_mm, 3..1024 segments) or polygon (3..1024 points); no depth_mm = through hole, depth_mm + open_at bottom|top = blind recess. Requires min_wall_mm: every hole keeps at least that much material to the outline, to every other hole and beyond a recess; closer refuses with edit_construct_hole_wall_below_minimum (exit 1). Caps with holes use manifold-rust's keyhole ear clipper, verified natively (orientation, count, area, edge pairing)"},"elliptic_profile":{"segments":"4..4096, divisible by four","rings":"2..64; height_fraction strictly increases from 0 to 1; radial_scale is in (0,1] with at least one 1","dimensions":"width_mm and depth_mm are maximum footprint; height_mm is full profile height","surface":"Closed flat caps with piecewise-linear walls; no apex or annular profiles"},"parameters":["operation","primitive","limits"],"default_kernel_limits":operations::KernelLimits::default(),"scope":"One whole identity-placed object, explicit millimetres. Independent all-eight world/all-object checks on input and output. Union must retain both source and generated surface and form one connected solid. Declared opening/boundary semantics require a clearance proof not implemented by this increment and refuse.","worker":"Requires bounded fmodeller-worker companion (sibling or FMODELLER_WORKER_BIN) and private per-attempt temporary storage (override root with FMODELLER_WORKER_SCRATCH). Child ceiling 2 GiB; reservation shares the edit budget. No unbounded fallback."},
        "repair":"Exact_cleanup removes selected zero-area or compatible exact duplicates. Local_stitch performs 1..16 explicit collinear seam splits and optional validated surplus-flap removals atomically. Selection must exactly name changed faces; protected faces and edges stay exact. Both require all eight world/all-object geometry checks before publication. No arbitrary hole filling or epsilon welding.",
        "batch":"1..64 uniquely named operations, one candidate, one expected-parent publication. Cut, construct, offset_thicken, inflate, repair and blender each require exactly one operation. A failed operation publishes no accepted revision.",
        "proposals":"Set propose in the edit request or pass --propose. Accept the returned exact proposal with model accept and a separate request_id.",
        "retry":"A document-wide request_id binds the complete effective request. Identical retry returns its recorded result and current head, even after undo; changed content under the same ID is a conflict.",
        "protection":"Declared protected features and request.protect names are exact constraints. Unselected positions and retained corner attributes remain exact; moved authored normals are reported stale.",
        "smoothing":"Uniform Taubin lambda=0.5, mu=-0.53. Borders, unselected/protected, invalid fans, and the initial bed band are pinned. Displacement and local foldover/below-bed gates refuse rather than clamp.",
        "transforms":"Whole objects or complete components only; partial attached patches are refused. Geometry is expressed in world millimetres. A protected object may be translated, rotated or uniformly scaled as a whole: its local bytes stay identical and the declared mapping is recorded (effect.mappings) and carried; any other change to protected faces refuses.",
        "cut":"A saved or feature selection must cover exactly one whole object. Require all eight FM04 check sections completed with zero findings/inconclusive; split/removed feature members have no direct carry. Opening/boundary semantics carry only when their members are on other unchanged objects and an unsnapped cap removes material from a checked closed parent; selected-object semantics and plinths with such declarations refuse.",
        "offset_thicken":"One explicit world-direction local offset with pinned declared appearance and protected gap features. Requires exact sampled wall gain and clearance evidence and complete all-objects FM04 checks. whole_feature is mandatory and proves every moved x declared protected-gap triangle pair meets the requested separation; sampled_local refuses, and sampled probes never certify a global wall or gap minimum.",
        "inflate":"Thicken one object's selected thin region with no facing gap: free vertex groups move outward along smoothed world normals by the measured deficit to min_wall_mm (half each side when the opposite wall is also selected), with a smoothstep geodesic falloff_mm to the pinned selection boundary, capped by max_displacement_mm. Thickness is one ray per free group along the inward normal (local estimate, probe 2x min_wall_mm), measured before and after on the same groups; a qualified full-weight core sample below min_wall_mm - tolerance_mm refuses with the measured shortfall. Protected faces may not be selected unless parameters.permit names the feature with its own max_displacement_mm; the permit and measured travel are recorded. Optional min_wall_source binds min_wall_mm to a hash-bound slicer profile sum. Requires all eight world/all-object FM04 checks.",
        "undo":"A new revision restores the preceding accepted geometry and features. Consecutive undo walks backward; it does not toggle. Arbitrary earlier-operation removal is unavailable.",
        "observation":"Optional observation is generated for the exact committed result. Image failure reports the preserved geometry result. Idempotent replay does not regenerate or implicitly validate images.",
        "qualification":"Global checks are unchecked unless explicitly required and completed. No edit, proposal, acceptance, or undo authorizes a print."
    })
}

fn error(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "Inspect the exact current model and bound selection; change the located request or resource limit before retrying with a new request ID.".into();
    e
}
fn budget(field: &str, message: impl Into<String>) -> ModelError {
    error("edit_budget_exceeded", field, message, 2)
}
fn remaining(start: Instant, limits: &EditLimits) -> ModelResult<u64> {
    if limits
        .cancellation
        .as_ref()
        .is_some_and(|f| f.load(Ordering::Relaxed))
    {
        return Err(error(
            "edit_cancelled",
            "cancellation",
            "Edit cancelled before publication.",
            130,
        ));
    }
    let used = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let left = limits.max_elapsed_ms.saturating_sub(used);
    if left == 0 {
        return Err(budget(
            "max_elapsed_ms",
            "The complete edit time budget is exhausted.",
        ));
    }
    Ok(left)
}
fn source_limits(start: Instant, limits: &EditLimits) -> ModelResult<IntentLimits> {
    Ok(IntentLimits {
        max_elapsed_ms: remaining(start, limits)?,
        cancellation: limits.cancellation.clone(),
        ..IntentLimits::default()
    })
}
fn bytes_left(limit: u64, used: u64) -> ModelResult<u64> {
    limit.checked_sub(used).ok_or_else(|| {
        budget(
            "max_bytes",
            format!("Resident data needs {used} bytes; limit is {limit}."),
        )
    })
}
fn add_bytes(a: u64, b: u64) -> ModelResult<u64> {
    a.checked_add(b)
        .ok_or_else(|| budget("max_bytes", "Resident byte count overflow."))
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn validate_request(request: &EditRequest) -> ModelResult<()> {
    requests::require_schema(&request.schema, EDIT_SCHEMA)?;
    if request.operations.is_empty() || request.operations.len() > MAX_OPERATIONS {
        return Err(error(
            "edit_invalid",
            "operations",
            "Require 1..=64 named operations.",
            2,
        ));
    }
    let mut names = BTreeSet::new();
    for operation in &request.operations {
        if !valid_id(&operation.id) || !names.insert(&operation.id) {
            return Err(error(
                "edit_invalid",
                "operations.id",
                "Operation IDs must be unique, short ASCII names.",
                2,
            ));
        }
    }
    if request.protect.len() > 64
        || request
            .protect
            .iter()
            .any(|n| n.is_empty() || n.len() > 160)
    {
        return Err(error(
            "edit_invalid",
            "protect",
            "At most 64 existing feature names may be additionally protected.",
            2,
        ));
    }
    if request
        .require
        .as_ref()
        .is_some_and(|r| r.checks.is_empty() || r.checks.len() > 8)
    {
        return Err(error(
            "edit_invalid",
            "require.checks",
            "Require between one and eight explicit check names.",
            2,
        ));
    }
    if request
        .operations
        .iter()
        .any(|op| matches!(&op.edit, Operation::OffsetThicken { .. }))
    {
        if request.operations.len() != 1 {
            return Err(error(
                "edit_invalid",
                "operations",
                "Offset thickening requires exactly one operation.",
                2,
            ));
        }
        if let Operation::OffsetThicken { verification, .. } = &request.operations[0].edit {
            transaction_offset::validate(verification)?;
        }
    }
    if request.operations.iter().any(|op| {
        matches!(
            &op.edit,
            Operation::Cut { .. }
                | Operation::Construct { .. }
                | Operation::OffsetThicken { .. }
                | Operation::Inflate { .. }
                | Operation::Repair { .. }
                | Operation::Blender { .. }
                | Operation::Blend { .. }
                | Operation::Text { .. }
        )
    }) {
        if request.operations.len() != 1 {
            return Err(error(
                "edit_invalid",
                "operations",
                "Cut, construct, offset thickening, inflate, repair, blender, blend and text each require exactly one operation in the batch.",
                2,
            ));
        }
        let required = request.require.as_ref().ok_or_else(|| {
            error(
                "edit_postcondition_unchecked",
                "require",
                "A cut, construct, offset, inflate, repair or blender needs explicit completed FM04 geometry checks before publication.",
                1,
            )
        })?;
        if matches!(
            &request.operations[0].edit,
            Operation::Repair { .. }
                | Operation::Construct { .. }
                | Operation::Inflate { .. }
                | Operation::Blender { .. }
                | Operation::Blend { .. }
                | Operation::Text { .. }
        ) && required.options.scope != ShellScope::World
        {
            return Err(error(
                "edit_postcondition_unchecked",
                "require.options.scope",
                "Repair, construct, inflate, blender, blend and text require world-space checks over the whole resulting geometry.",
                1,
            ));
        }
        for name in [
            CheckName::DegenerateFaces,
            CheckName::DuplicateFaces,
            CheckName::BoundaryEdges,
            CheckName::NonmanifoldEdges,
            CheckName::NonmanifoldVertices,
            CheckName::WindingCoherence,
            CheckName::ShellOrientation,
            CheckName::Intersections,
        ] {
            if !required.checks.contains(&name) {
                return Err(error(
                    "edit_postcondition_unchecked",
                    "require.checks",
                    format!("This edit requires the {name:?} FM04 check."),
                    1,
                ));
            }
        }
        if !required
            .options
            .intersections
            .as_ref()
            .is_some_and(|options| options.scope == IntersectionScope::AllObjects)
        {
            return Err(error(
                "edit_postcondition_unchecked",
                "require.options.intersections",
                "Cut, construct, offset, inflate and repair intersection checking must use all_objects scope for self and cross-object pairs.",
                1,
            ));
        }
    }
    Ok(())
}

/// Build a union within admitted transient storage. Sorting only changes the
/// query membership, never the geometry or topology of the source asset.
fn union_sets(
    asset: &ModelAsset,
    sets: &[&FaceSet],
    cap: u64,
    start: Instant,
    limits: &EditLimits,
) -> ModelResult<FaceSet> {
    remaining(start, limits)?;
    let count = sets
        .iter()
        .try_fold(0usize, |n, s| n.checked_add(s.len()))
        .ok_or_else(|| budget("max_bytes", "Feature union count overflow."))?;
    let bytes = (count as u64)
        .checked_mul(std::mem::size_of::<super::spatial::FaceRef>() as u64)
        .ok_or_else(|| budget("max_bytes", "Feature union byte count overflow."))?;
    bytes_left(cap, bytes)?;
    let mut faces = Vec::new();
    faces
        .try_reserve_exact(count)
        .map_err(|_| budget("allocation", "Cannot reserve feature union."))?;
    for set in sets {
        for chunk in set.faces().chunks(4096) {
            remaining(start, limits)?;
            faces.extend_from_slice(chunk);
        }
    }
    faces.sort_unstable();
    faces.dedup();
    remaining(start, limits)?;
    FaceSet::from_sorted_unique(asset, faces)
}

fn feature_set<'a>(features: &'a [ResolvedFeature], name: &str) -> ModelResult<&'a FaceSet> {
    let found = features.iter().find(|f| f.name == name).ok_or_else(|| {
        error(
            "edit_feature_missing",
            "selection",
            format!("No feature named {name}."),
            2,
        )
    })?;
    match &found.status {
        Resolution::Resolved { set, .. } => Ok(set),
        Resolution::Unresolved { reason } => Err(error(
            "edit_feature_unresolved",
            "selection",
            format!("Feature {name} is unresolved: {reason}"),
            1,
        )),
    }
}

/// Protected feature names an inflate request explicitly releases for shape-preserving
/// reshaping. Each must name a resolved declared-protected feature that the same request
/// does not also add to `protect`. Only a batch that is exactly one inflate releases
/// anything: protection is never relaxed for any other operation in the same batch, even if
/// the one-operation batch rule in `validate_request` were bypassed.
fn permitted_features(
    request: &EditRequest,
    features: &[ResolvedFeature],
) -> ModelResult<Vec<String>> {
    let [only] = request.operations.as_slice() else {
        return Ok(Vec::new());
    };
    let Operation::Inflate { parameters } = &only.edit else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for permit in &parameters.permit {
        let feature = features
            .iter()
            .find(|f| f.name == permit.feature)
            .ok_or_else(|| {
                error(
                    "edit_feature_missing",
                    "permit.feature",
                    format!("No feature named {}.", permit.feature),
                    2,
                )
            })?;
        if !feature.protect {
            return Err(error(
                "edit_invalid",
                "permit.feature",
                format!(
                    "Feature {} is not protected; a permit only relaxes declared protection.",
                    permit.feature
                ),
                2,
            ));
        }
        if request.protect.iter().any(|n| n == &permit.feature) {
            return Err(error(
                "edit_invalid",
                "permit.feature",
                format!(
                    "Feature {} is both permitted and additionally protected in this request.",
                    permit.feature
                ),
                2,
            ));
        }
        names.push(permit.feature.clone());
    }
    Ok(names)
}

pub fn edit(document: &Path, request: &EditRequest) -> ModelResult<Publication> {
    let mut attempt = None;
    let result = edit_inner(document, request, &mut attempt);
    // A Blender attempt directory records the final outcome, including refusals by the
    // native re-verification that runs after the adapter returned.
    if let Some(handle) = &attempt {
        blender_adapter::record_outcome(
            handle,
            match &result {
                Ok(published) => json!({"status":if request.propose {"proposed"} else {"published"},
                    "resulting":published.resulting,"current_head":published.current_head,"native":false}),
                Err(error) => json!({"status":"refused","error":{"code":error.code,
                    "message":error.message,"exit_code":error.exit_code,"field":error.field},
                    "published":false}),
            },
        );
    }
    result
}

fn edit_inner(
    document: &Path,
    request: &EditRequest,
    attempt: &mut Option<AttemptHandle>,
) -> ModelResult<Publication> {
    let start = Instant::now();
    validate_request(request)?;
    remaining(start, &request.limits)?;
    let mut publish_limits = request.publication_limits.clone();
    publish_limits.max_elapsed_ms = publish_limits
        .max_elapsed_ms
        .min(remaining(start, &request.limits)?);
    publish_limits.cancellation = request.limits.cancellation.clone();
    let request_reserve = memory::json_reserve(request, publish_limits.max_request_bytes)?;
    let request_bytes = add_bytes(request_reserve.peak_bytes, request_reserve.peak_bytes)?;
    memory::require_room(0, request_bytes, request.limits.max_bytes)?;
    let key = RequestKey {
        id: request.request_id.clone(),
        sha256: publication::digest_request(request, &publish_limits)?,
    };
    if let Some(previous) = publication::replay(document, &key, &publish_limits)? {
        return Ok(previous);
    }
    let implementation = requests::implementation_sha256()?;
    let mut import_limits = ImportLimits::default();
    import_limits.max_decoded_bytes = import_limits
        .max_decoded_bytes
        .min(request.limits.max_bytes);
    let preflight = memory::preflight_parent_with_intent_limits(
        document,
        &request.expected_parent,
        &import_limits,
        bytes_left(request.limits.max_bytes, request_bytes)?,
        &source_limits(start, &request.limits)?,
    )?;
    // Parent metadata, the loader's temporary record, and resolved feature
    // metadata can coexist. Reserve their conservative parsed/raw peaks, plus
    // bounded trace headers and chunk buffers, before decoding geometry.
    let metadata_bytes = add_bytes(
        request_bytes,
        add_bytes(
            preflight
                .metadata_peak_bytes
                .checked_mul(3)
                .ok_or_else(|| budget("max_bytes", "Metadata reserve overflow."))?,
            (MAX_OPERATIONS * (std::mem::size_of::<Value>() + std::mem::size_of::<SelectionRef>()))
                as u64
                + 64 * 1024,
        )?,
    )?;
    memory::require_room(
        metadata_bytes,
        add_bytes(
            preflight.parent_resident_bytes,
            preflight.parent_resident_bytes,
        )?,
        request.limits.max_bytes,
    )?;
    remaining(start, &request.limits)?;
    let (parent, status) = store::load_document_with_status_with_intent_limits(
        document,
        None,
        &import_limits,
        &source_limits(start, &request.limits)?,
    )?;
    let binding = ModelBinding::from_status(&status)?;
    if binding != request.expected_parent {
        return Err(error(
            "model_parent_conflict",
            "expected_parent",
            "Document head differs from the requested parent.",
            5,
        ));
    }
    remaining(start, &request.limits)?;
    let (_, record) = store::read_records_with_intent_limits(
        document,
        Some(&binding.revision),
        &import_limits,
        &source_limits(start, &request.limits)?,
    )?;
    let parent_bytes = operations::asset_resident_bytes(&parent)?;
    let mut feature_limits = request.feature_limits.clone();
    let feature_room = bytes_left(
        request.limits.max_bytes,
        add_bytes(parent_bytes, metadata_bytes)?,
    )?;
    // Union construction may temporarily coexist with decoded source memberships.
    feature_limits.max_total_faces = feature_limits.max_total_faces.min(feature_room / 96);
    feature_limits.max_working_bytes = feature_limits.max_working_bytes.min(feature_room);
    feature_limits.max_elapsed_ms = feature_limits
        .max_elapsed_ms
        .min(remaining(start, &request.limits)?);
    feature_limits.selection.max_bytes = feature_limits.selection.max_bytes.min(feature_room / 4);
    feature_limits.selection.max_elapsed_ms = feature_limits
        .selection
        .max_elapsed_ms
        .min(feature_limits.max_elapsed_ms);
    feature_limits.selection.cancellation = request.limits.cancellation.clone();
    let features =
        feature::resolve_features(document, &record, &binding, &parent, &feature_limits)?;
    let feature_bytes = features
        .iter()
        .try_fold(0u64, |n, feature| match &feature.status {
            Resolution::Resolved { set, .. } => add_bytes(n, set.allocated_bytes()),
            Resolution::Unresolved { .. } => Ok(n),
        })?;
    let permitted = permitted_features(request, &features)?;
    let mut protected = Vec::new();
    for feature in &features {
        if feature.protect && !permitted.iter().any(|name| name == &feature.name) {
            match &feature.status {
                Resolution::Resolved { set, .. } => protected.push(set),
                Resolution::Unresolved { reason } => {
                    return Err(error(
                        "edit_feature_unresolved",
                        "protect",
                        format!("Protected feature {} is unresolved: {reason}", feature.name),
                        1,
                    ));
                }
            }
        }
    }
    for name in &request.protect {
        protected.push(feature_set(&features, name)?);
    }
    let protected = union_sets(
        &parent,
        &protected,
        bytes_left(feature_room, feature_bytes)?,
        start,
        &request.limits,
    )?;
    let mut kernel_limits = request.limits.clone();
    kernel_limits.max_bytes = bytes_left(
        kernel_limits.max_bytes,
        add_bytes(feature_bytes, metadata_bytes)?,
    )?;
    kernel_limits.max_elapsed_ms = remaining(start, &request.limits)?;
    let mut sources = Vec::new();
    let mut effects = Vec::new();
    let mut offset_scope: Option<FaceSet> = None;
    let mut inflate_report: Option<operations::InflateReport> = None;
    // Judged only after the mandatory geometry checks: a collision must refuse as a
    // collision, not as a distorted thickness reading.
    let mut inflate_gate_report: Option<operations::InflateReport> = None;
    let mut construct_input_volume = None;
    let mut candidate = if matches!(
        &request.operations[0].edit,
        Operation::Cut { .. }
            | Operation::Construct { .. }
            | Operation::Blender { .. }
            | Operation::Blend { .. }
            | Operation::Text { .. }
            | Operation::Repair {
                parameters: RepairParams::LocalStitch { .. }
            }
    ) {
        let operation = &request.operations[0];
        let mut work = Work::new(&kernel_limits)?;
        let selection_room = bytes_left(
            kernel_limits.max_bytes,
            add_bytes(parent_bytes, protected.allocated_bytes())?,
        )?;
        let set = match &operation.selection {
            EditSelection::Stored { selection } => {
                if selection.model != binding {
                    return Err(error(
                        "edit_selection_stale",
                        "selection.model",
                        "Stored selection is bound to a different revision; reselect or use a carried feature.",
                        5,
                    ));
                }
                let mut limits = request.selection_limits.clone();
                limits.max_bytes = limits.max_bytes.min(selection_room);
                limits.max_faces = limits.max_faces.min(selection_room / 24);
                limits.max_elapsed_ms = limits
                    .max_elapsed_ms
                    .min(remaining(start, &request.limits)?);
                limits.cancellation = request.limits.cancellation.clone();
                let (_, set) =
                    select_store::read_selection(document, selection, &parent, &binding, &limits)?;
                sources.push(selection.clone());
                set
            }
            EditSelection::Feature { name } => union_sets(
                &parent,
                &[feature_set(&features, name)?],
                selection_room,
                start,
                &request.limits,
            )?,
        };
        if set.is_empty() {
            return Err(error(
                "edit_invalid",
                "selection",
                "A topology edit requires nonempty membership.",
                2,
            ));
        }
        let resolved_source = match &operation.selection {
            EditSelection::Stored { selection } => json!({"kind":"stored","selection":selection}),
            EditSelection::Feature { name } => {
                let feature = features.iter().find(|f| &f.name == name).ok_or_else(|| {
                    error(
                        "edit_feature_missing",
                        "selection",
                        "Resolved feature disappeared.",
                        2,
                    )
                })?;
                json!({"kind":"feature","model":binding,"feature_id":feature.feature_id,"name":name})
            }
        };
        let source_membership_sha256 = set.membership_sha256();
        let source_faces = set.len();
        let set_bytes = set.allocated_bytes();
        let protected_bytes = protected.allocated_bytes();
        match &operation.edit {
            Operation::Cut { parameters } => {
                let cut =
                    cut_candidate::prepare_cut(&parent, &set, &protected, parameters, &mut work)?;
                drop(set);
                work.release(set_bytes);
                drop(protected);
                work.release(protected_bytes);
                // This proves only the opening/boundary rule against the actual parent and
                // cut output. Required child geometry checks still run below; nothing is
                // published unless both the semantic proof and those checks succeed.
                let semantics = super::cut_semantics::prove_cut_semantics(
                    &super::cut_semantics::CutSemanticsInput {
                        parent: &parent,
                        declarations: &record.features,
                        resolved: &features,
                        candidate: &cut.asset,
                        selected_object: cut.summary.selected_object,
                        params: parameters,
                        report: &cut.report,
                    },
                    &request
                        .require
                        .as_ref()
                        .expect("cut requirements validated")
                        .options,
                    &mut work,
                )?;
                let mut effect = operations::Effect::new("cut");
                effect.objects_total = 1;
                effect.selected_faces = source_faces as u64;
                effect.removed_faces = cut.summary.removed_parent_faces;
                effect.work_steps = work.steps();
                effect.peak_bytes = work.peak_bytes();
                let trace = CutOperationTrace {
                    id: &operation.id,
                    source: &resolved_source,
                    source_membership_sha256: &source_membership_sha256,
                    source_faces,
                    effect: &effect,
                    cut: &cut.summary,
                    report: &cut.report,
                    semantics: &semantics,
                };
                let reserve = memory::json_reserve(&trace, publish_limits.max_effect_bytes)?;
                work.admit(reserve.peak_bytes)?;
                effects.push(
                    serde_json::to_value(trace)
                        .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?,
                );
                ActiveCandidate::Cut { result: cut, work }
            }
            Operation::Repair {
                parameters: RepairParams::LocalStitch { .. },
            } => {
                let Operation::Repair { parameters } = &operation.edit else {
                    unreachable!()
                };
                let (result, report) =
                    transaction_repair::prepare(&parent, &set, &protected, parameters, &mut work)?;
                drop(set);
                work.release(set_bytes);
                drop(protected);
                work.release(protected_bytes);
                let mut effect = operations::Effect::new("repair_local_stitch");
                effect.objects_total = 1;
                effect.selected_faces = source_faces as u64;
                effect.removed_faces = result.summary.removed_parent_faces;
                effect.work_steps = work.steps();
                effect.peak_bytes = work.peak_bytes();
                let trace = RepairOperationTrace {
                    id: &operation.id,
                    source: &resolved_source,
                    source_membership_sha256: &source_membership_sha256,
                    source_faces,
                    effect: &effect,
                    repair: &result.summary,
                    report: &report,
                };
                let reserve = memory::json_reserve(&trace, publish_limits.max_effect_bytes)?;
                work.admit(reserve.peak_bytes)?;
                effects.push(
                    serde_json::to_value(trace)
                        .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?,
                );
                ActiveCandidate::Repair { result, work }
            }
            Operation::Construct { parameters } => {
                transaction_construct::check_semantics(&record.features, &mut work)?;
                let borrowed_bytes =
                    add_bytes(parent_bytes, add_bytes(set_bytes, protected_bytes)?)?;
                work.admit(borrowed_bytes)?;
                construct_input_volume = transaction_construct::check_parent(
                    &parent,
                    request
                        .require
                        .as_ref()
                        .expect("construct requirements validated"),
                    set.faces()
                        .first()
                        .ok_or_else(|| {
                            error(
                                "edit_invalid",
                                "selection",
                                "A topology edit requires nonempty membership.",
                                2,
                            )
                        })?
                        .object,
                    parameters.operation == operations::ConstructOp::Union,
                    &mut work,
                )?;
                work.release(borrowed_bytes);
                let result = transaction_construct::prepare(
                    &parent, &set, &protected, parameters, &mut work,
                )?;
                drop(set);
                work.release(set_bytes);
                drop(protected);
                work.release(protected_bytes);
                let mut effect = operations::Effect::new("construct");
                effect.objects_total = 1;
                effect.selected_faces = source_faces as u64;
                effect.removed_faces = result.summary.removed_parent_faces;
                effect.work_steps = work.steps();
                effect.peak_bytes = work.peak_bytes();
                let trace = ConstructOperationTrace {
                    id: &operation.id,
                    source: &resolved_source,
                    source_membership_sha256: &source_membership_sha256,
                    source_faces,
                    effect: &effect,
                    construct: &result.summary,
                    report: &result.report,
                };
                let reserve = memory::json_reserve(&trace, publish_limits.max_effect_bytes)?;
                work.admit(reserve.peak_bytes)?;
                effects.push(
                    serde_json::to_value(trace)
                        .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?,
                );
                ActiveCandidate::Construct { result, work }
            }
            Operation::Blender { parameters } => {
                let result = blender_adapter::prepare(
                    &blender_adapter::AdapterContext {
                        document,
                        request_id: &request.request_id,
                        operation_id: &operation.id,
                        remaining_ms: remaining(start, &request.limits)?,
                    },
                    &parent,
                    &set,
                    &protected,
                    parameters,
                    &mut work,
                    attempt,
                )?;
                drop(set);
                work.release(set_bytes);
                drop(protected);
                work.release(protected_bytes);
                let mut effect = operations::Effect::new("blender");
                effect.objects_total = 1;
                effect.objects.push(result.summary.selected_object);
                effect.selected_faces = source_faces as u64;
                effect.removed_faces = result.summary.removed_parent_faces;
                effect.moved_vertices = result.report.mapping.moved_vertices;
                effect.max_world_displacement_mm = result.report.mapping.max_vertex_displacement_mm;
                effect.stale_authored_normals = result.report.mapping.stale_authored_normals;
                effect.work_steps = work.steps();
                effect.peak_bytes = work.peak_bytes();
                let trace = BlenderOperationTrace {
                    id: &operation.id,
                    source: &resolved_source,
                    source_membership_sha256: &source_membership_sha256,
                    source_faces,
                    effect: &effect,
                    installed: &result.summary,
                    blender: &result.report,
                };
                let reserve = memory::json_reserve(&trace, publish_limits.max_effect_bytes)?;
                work.admit(reserve.peak_bytes)?;
                effects.push(
                    serde_json::to_value(trace)
                        .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?,
                );
                ActiveCandidate::Blender { result, work }
            }
            Operation::Blend { parameters } => {
                // The band is computed natively and refused before Blender starts when it
                // reaches a protected face; only band faces go to the adapter.
                let (band_set, band) =
                    transaction_blend::band(&parent, &set, &protected, parameters, &mut work)?;
                let adapter_params = transaction_blend::adapter_params(parameters, &band);
                let band_bytes = band_set.allocated_bytes();
                work.admit(band_bytes)?;
                let result = blender_adapter::prepare(
                    &blender_adapter::AdapterContext {
                        document,
                        request_id: &request.request_id,
                        operation_id: &operation.id,
                        remaining_ms: remaining(start, &request.limits)?,
                    },
                    &parent,
                    &band_set,
                    &protected,
                    &adapter_params,
                    &mut work,
                    attempt,
                )?;
                drop(band_set);
                work.release(band_bytes);
                drop(set);
                work.release(set_bytes);
                drop(protected);
                work.release(protected_bytes);
                let blend = transaction_blend::verify(&parent, &result, band, &mut work)?;
                let mut effect = operations::Effect::new("blend");
                effect.objects_total = 1;
                effect.objects.push(result.summary.selected_object);
                effect.selected_faces = source_faces as u64;
                effect.removed_faces = result.summary.removed_parent_faces;
                effect.moved_vertices = result.report.mapping.moved_vertices;
                effect.max_world_displacement_mm = result.report.mapping.max_vertex_displacement_mm;
                effect.stale_authored_normals = result.report.mapping.stale_authored_normals;
                effect.work_steps = work.steps();
                effect.peak_bytes = work.peak_bytes();
                let trace = BlenderOperationTrace {
                    id: &operation.id,
                    source: &resolved_source,
                    source_membership_sha256: &source_membership_sha256,
                    source_faces,
                    effect: &effect,
                    installed: &result.summary,
                    blender: &result.report,
                };
                let reserve = memory::json_reserve(&trace, publish_limits.max_effect_bytes)?;
                work.admit(reserve.peak_bytes)?;
                let mut value = serde_json::to_value(trace)
                    .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?;
                value["blend"] = serde_json::to_value(&blend)
                    .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?;
                effects.push(value);
                ActiveCandidate::Blender { result, work }
            }
            Operation::Text { parameters } => {
                // Font identity, legibility, protected clearance and attachment are judged
                // natively before Blender starts; Blender builds the solid and the Boolean.
                let names: Vec<(String, &FaceSet)> = features
                    .iter()
                    .filter(|f| f.protect)
                    .filter_map(|f| match &f.status {
                        Resolution::Resolved { set, .. } => Some((f.name.clone(), set)),
                        Resolution::Unresolved { .. } => None,
                    })
                    .collect();
                let onto = match &parameters.onto_feature {
                    Some(name) => Some(feature_set(&features, name)?),
                    None => None,
                };
                let (plan, adapter_params) = transaction_text::plan(
                    &parent, &set, &protected, &names, onto, parameters, &mut work,
                )?;
                let result = blender_adapter::prepare(
                    &blender_adapter::AdapterContext {
                        document,
                        request_id: &request.request_id,
                        operation_id: &operation.id,
                        remaining_ms: remaining(start, &request.limits)?,
                    },
                    &parent,
                    &set,
                    &protected,
                    &adapter_params,
                    &mut work,
                    attempt,
                )?;
                drop(adapter_params);
                drop(set);
                work.release(set_bytes);
                drop(protected);
                work.release(protected_bytes);
                let text = transaction_text::verify(&parent, &result, plan, &mut work)?;
                let mut effect = operations::Effect::new("text");
                effect.objects_total = 1;
                effect.objects.push(result.summary.selected_object);
                effect.selected_faces = source_faces as u64;
                effect.removed_faces = result.summary.removed_parent_faces;
                effect.moved_vertices = result.report.mapping.moved_vertices;
                effect.max_world_displacement_mm = result.report.mapping.max_vertex_displacement_mm;
                effect.stale_authored_normals = result.report.mapping.stale_authored_normals;
                effect.work_steps = work.steps();
                effect.peak_bytes = work.peak_bytes();
                let trace = BlenderOperationTrace {
                    id: &operation.id,
                    source: &resolved_source,
                    source_membership_sha256: &source_membership_sha256,
                    source_faces,
                    effect: &effect,
                    installed: &result.summary,
                    blender: &result.report,
                };
                let reserve = memory::json_reserve(&trace, publish_limits.max_effect_bytes)?;
                work.admit(reserve.peak_bytes)?;
                let mut value = serde_json::to_value(trace)
                    .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?;
                value["text"] = serde_json::to_value(&text)
                    .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?;
                effects.push(value);
                ActiveCandidate::Blender { result, work }
            }
            _ => unreachable!("topology operation matched above"),
        }
    } else {
        ActiveCandidate::Regular(Candidate::new(&parent, protected, &kernel_limits)?)
    };
    for operation in &request.operations {
        if matches!(
            &operation.edit,
            Operation::Cut { .. }
                | Operation::Construct { .. }
                | Operation::Blender { .. }
                | Operation::Blend { .. }
                | Operation::Text { .. }
                | Operation::Repair {
                    parameters: RepairParams::LocalStitch { .. }
                }
        ) {
            continue; // the single cut was prepared above; no FM03 candidate is created
        }
        remaining(start, &request.limits)?;
        let room = bytes_left(
            candidate.work().limits().max_bytes,
            candidate.work().resident_bytes(),
        )?;
        let set = match &operation.selection {
            EditSelection::Stored { selection } => {
                if selection.model != binding {
                    return Err(error(
                        "edit_selection_stale",
                        "selection.model",
                        "Stored selection is bound to a different revision; reselect or use a carried feature.",
                        5,
                    ));
                }
                let mut limits = request.selection_limits.clone();
                limits.max_bytes = limits.max_bytes.min(room);
                limits.max_faces = limits.max_faces.min(room / 24);
                limits.max_elapsed_ms = limits
                    .max_elapsed_ms
                    .min(remaining(start, &request.limits)?);
                limits.cancellation = request.limits.cancellation.clone();
                let (_, set) =
                    select_store::read_selection(document, selection, &parent, &binding, &limits)?;
                sources.push(selection.clone());
                set
            }
            EditSelection::Feature { name } => union_sets(
                &parent,
                &[feature_set(&features, name)?],
                room,
                start,
                &request.limits,
            )?,
        };
        if set.is_empty() {
            return Err(error(
                "edit_invalid",
                "selection",
                "An edit requires nonempty membership.",
                2,
            ));
        }
        let set_bytes = set.allocated_bytes();
        candidate.work_mut().admit(set_bytes)?;
        candidate.work_mut().step(set.len() as u64)?;
        let resolved_source = match &operation.selection {
            EditSelection::Stored { selection } => json!({"kind":"stored","selection":selection}),
            EditSelection::Feature { name } => {
                let feature = features.iter().find(|f| &f.name == name).ok_or_else(|| {
                    error(
                        "edit_feature_missing",
                        "selection",
                        "Resolved feature disappeared.",
                        2,
                    )
                })?;
                json!({"kind":"feature","model":binding,"feature_id":feature.feature_id,"name":name})
            }
        };
        let source_membership_sha256 = set.membership_sha256();
        let source_faces = set.len();
        let effect = match &mut candidate {
            ActiveCandidate::Regular(candidate) => match &operation.edit {
                Operation::Smooth { parameters } => operations::smooth(candidate, &set, parameters),
                Operation::Transform { parameters } => {
                    operations::transform(candidate, &set, parameters)
                }
                Operation::Place { parameters } => operations::place(candidate, &set, parameters),
                Operation::Similarity { parameters } => {
                    operations::similarity(candidate, &set, parameters)
                }
                Operation::RemoveComponents { connectivity } => {
                    operations::remove_components(candidate, &set, *connectivity)
                }
                Operation::Repair { parameters } => operations::repair(candidate, &set, parameters),
                Operation::Inflate { parameters } => {
                    let wall_source = operations::verify_wall_source(parameters)?;
                    let mut permits = Vec::new();
                    for permit in &parameters.permit {
                        permits.push(operations::Permit {
                            name: &permit.feature,
                            faces: feature_set(&features, &permit.feature)?,
                            max_displacement_mm: permit.max_displacement_mm,
                        });
                    }
                    let mut result = operations::inflate(candidate, &set, &permits, parameters)?;
                    result.report.min_wall_source = wall_source;
                    inflate_report = Some(result.report);
                    Ok(result.effect)
                }
                Operation::OffsetThicken {
                    parameters,
                    verification,
                } => {
                    let appearance = transaction_offset::protected_feature(
                        &features,
                        &verification.appearance_feature,
                    )?;
                    let _gap = transaction_offset::protected_feature(
                        &features,
                        &verification.protected_gap_feature,
                    )?;
                    let result = operations::local_offset(candidate, &set, appearance, parameters)?;
                    offset_scope = Some(result.moved_parent_faces);
                    Ok(result.effect)
                }
                Operation::Cut { .. }
                | Operation::Construct { .. }
                | Operation::Blender { .. }
                | Operation::Blend { .. }
                | Operation::Text { .. } => {
                    unreachable!("topology edit was prepared above")
                }
            },
            ActiveCandidate::Cut { .. }
            | ActiveCandidate::Repair { .. }
            | ActiveCandidate::Construct { .. }
            | ActiveCandidate::Blender { .. } => {
                unreachable!("topology edit batch contains only one operation")
            }
        }?;
        drop(set);
        candidate.work_mut().release(set_bytes);
        let trace = OperationTrace {
            id: &operation.id,
            source: &resolved_source,
            source_membership_sha256: &source_membership_sha256,
            source_faces,
            effect: &effect,
        };
        let reserve = memory::json_reserve(&trace, publish_limits.max_effect_bytes)?;
        candidate.work_mut().admit(reserve.peak_bytes)?;
        let mut value = serde_json::to_value(trace)
            .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?;
        if let Some(report) = inflate_report.take() {
            inflate_gate_report = Some(report.clone());
            let reserve = memory::json_reserve(&report, publish_limits.max_effect_bytes)?;
            candidate.work_mut().admit(reserve.peak_bytes)?;
            value["inflate"] = serde_json::to_value(report)
                .map_err(|e| error("edit_invalid", "effect", e.to_string(), 2))?;
        }
        effects.push(value);
    }
    let preservation = candidate.verify_preservation()?;
    let mut tolerated_sections: Vec<Value> = Vec::new();
    let checks = if let Some(required) = &request.require {
        let mut options = required.options.clone();
        // These bound retained diagnostics only, never the tested geometry. A tolerated partial
        // repair keeps every located finding, since each must be matched to a parent finding.
        if required.tolerate.is_empty() {
            options.limits.max_examples = options.limits.max_examples.min(request.limits.max_examples);
        }
        if !matches!(&candidate, ActiveCandidate::Construct { .. }) {
            options.limits.max_shell_records = options.limits.max_shell_records.min(64);
        }
        options.limits.max_bytes = options.limits.max_bytes.min(bytes_left(
            candidate.work().limits().max_bytes,
            candidate.work().resident_bytes(),
        )?);
        options.limits.max_elapsed_ms = options
            .limits
            .max_elapsed_ms
            .min(remaining(start, &request.limits)?);
        options.limits.cancellation = request.limits.cancellation.clone();
        let available_steps = candidate
            .work()
            .limits()
            .max_work_steps
            .saturating_sub(candidate.work().steps());
        let (checked, consumed) =
            super::check::check_asset_observed(candidate.asset(), &options, available_steps);
        // The check and edit share one work ceiling, including bounded failures.
        candidate.work_mut().step(consumed.total_steps())?;
        remaining(start, &request.limits)?;
        if consumed.aggregate_exhausted {
            return Err(budget(
                "max_work_steps",
                "Required geometry checks exhausted the shared edit work allowance; geometry was not judged.",
            ));
        }
        let report = checked?;
        // A check can retain a useful partial report on cancellation. Preserve
        // the request's interruption/deadline result before evaluating geometry.
        remaining(start, &request.limits)?;
        let mut tolerate_sorted = required.tolerate.clone();
        tolerate_sorted.sort();
        let required = &RequiredChecks {
            checks: required.checks.clone(),
            options: required.options.clone(),
            tolerate: tolerate_sorted,
        };
        for &name in &required.checks {
            let section = report.section(name).ok_or_else(|| {
                error(
                    "edit_postcondition_unchecked",
                    "require",
                    format!("Required check {name:?} is absent."),
                    1,
                )
            })?;
            let failing = section.status != CheckStatus::Completed
                || section.findings != 0
                || section.inconclusive != 0;
            if failing && !required.tolerate.is_empty() {
                if let ActiveCandidate::Blender { result, .. } = &candidate {
                    let object = result.summary.selected_object;
                    let complete = section.covered >= section.total
                        && !section.examples_truncated
                        && !section.reason.as_deref().is_some_and(|r| r.contains("stopped"));
                    let unexplained = section
                        .examples
                        .iter()
                        .chain(section.inconclusive_examples.iter())
                        .find(|f| {
                            let mut parents = Vec::new();
                            for r in &f.faces {
                                match (r.object == object).then(|| result.faces.get(r.face)).flatten() {
                                    Some(operations::FaceOrigin::Unchanged { parent }) => parents.push(FaceRef {
                                        object: r.object,
                                        mesh: r.mesh,
                                        face: *parent as usize,
                                    }),
                                    _ => return true,
                                }
                            }
                            parents.sort_unstable();
                            required
                                .tolerate
                                .binary_search(&ToleratedFinding {
                                    check: name,
                                    kind: f.kind.clone(),
                                    faces: parents,
                                })
                                .is_err()
                        });
                    if complete && unexplained.is_none() {
                        tolerated_sections.push(json!({"check":name,"findings":section.findings,
                            "inconclusive":section.inconclusive,"all_pre_existing":true}));
                        continue;
                    }
                }
            }
            if failing {
                // Name where the candidate failed, so the next attempt can be aimed at it.
                let located: Vec<String> = section
                    .examples
                    .iter()
                    .chain(section.inconclusive_examples.iter())
                    .take(8)
                    .map(|f| {
                        format!(
                            "{} faces {:?} at {:?}",
                            f.kind,
                            f.faces.iter().map(|r| r.face).collect::<Vec<_>>(),
                            f.location_mm.map(|p| p.map(|v| (v * 1e4).round() / 1e4))
                        )
                    })
                    .collect();
                return Err(error(
                    "edit_postcondition_failed",
                    "require",
                    format!(
                        "Required {name:?}: status {:?}, {} findings and {} inconclusive cases{}{}. No revision was accepted.",
                        section.status,
                        section.findings,
                        section.inconclusive,
                        if located.is_empty() { String::new() } else { format!("; candidate examples: {}", located.join("; ")) },
                        section.reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default()
                    ),
                    1,
                ));
            }
        }
        Some(report)
    } else {
        None
    };
    if let Some(report) = inflate_gate_report.take() {
        checks
            .as_ref()
            .expect("inflate requires completed geometry checks");
        operations::inflate_gate(&report)?;
    }
    if let ActiveCandidate::Construct { result, work } = &mut candidate {
        let Operation::Construct { parameters } = &request.operations[0].edit else {
            unreachable!()
        };
        transaction_construct::verify_attachment(
            parameters,
            result,
            checks.as_ref().expect("construct checks required"),
            construct_input_volume,
            work,
        )?;
    }
    if let ActiveCandidate::Blender { result, .. } = &mut candidate
        && let Operation::Blender { parameters } = &request.operations[0].edit
    {
        if let Some(requirement) = &parameters.thickness {
            blender_adapter::verify_thickness(
                result,
                requirement,
                remaining(start, &request.limits)?,
            )?;
            effects.last_mut().expect("one blender effect")["blender"]["thickness"] =
                json!(result.report.thickness);
        }
    }
    if matches!(
        &candidate,
        ActiveCandidate::Cut { .. } | ActiveCandidate::Construct { .. } | ActiveCandidate::Blender { .. }
    ) || offset_scope.is_some()
        || matches!(
            &request.operations[0].edit,
            Operation::Repair { .. } | Operation::Inflate { .. }
        )
    {
        if let Some(report) = &checks {
            let reserve = memory::json_reserve(report, publish_limits.max_effect_bytes)?;
            candidate.work_mut().admit(reserve.peak_bytes)?;
        }
    }
    if let Some(moved) = offset_scope.take() {
        let Operation::OffsetThicken {
            parameters,
            verification,
        } = &request.operations[0].edit
        else {
            unreachable!("offset scope belongs to one offset operation")
        };
        let appearance =
            transaction_offset::protected_feature(&features, &verification.appearance_feature)?;
        let gap =
            transaction_offset::protected_feature(&features, &verification.protected_gap_feature)?;
        let ActiveCandidate::Regular(ref mut regular) = candidate else {
            unreachable!("offset uses the regular candidate")
        };
        let evidence = transaction_offset::verify(
            &parent,
            regular,
            &moved,
            appearance,
            gap,
            verification,
            parameters,
            start,
            &request.limits,
        )?;
        // At most 32 bounded probe records plus a 16-example complete gap report.
        // Admit their owned JSON before construction and retain the actual reserve.
        const OFFSET_EFFECT_RESERVE: u64 = 256 * 1024;
        regular.work_mut().admit(OFFSET_EFFECT_RESERVE)?;
        let scope_count = moved
            .len()
            .checked_add(gap.len())
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| budget("max_work_steps", "Offset scope hash work overflow."))?;
        regular.work_mut().step(scope_count)?;
        regular.work().check()?;
        let value = evidence.value(verification, &moved, gap);
        regular.work().check()?;
        let reserve = memory::json_reserve(&value, publish_limits.max_effect_bytes)?;
        if reserve.peak_bytes > OFFSET_EFFECT_RESERVE {
            return Err(budget(
                "max_bytes",
                "Offset evidence exceeds its pre-admitted JSON bound.",
            ));
        }
        regular
            .work_mut()
            .release(OFFSET_EFFECT_RESERVE - reserve.peak_bytes);
        let old_report_charge = evidence.complete_gap_charge;
        drop(evidence);
        regular.work_mut().release(old_report_charge);
        effects.last_mut().expect("one offset effect")["verification"] = value;
        let moved_bytes = moved.allocated_bytes();
        drop(moved);
        regular.work_mut().release(moved_bytes);
    }
    remaining(start, &request.limits)?;
    feature_limits.max_elapsed_ms = feature_limits
        .max_elapsed_ms
        .min(remaining(start, &request.limits)?);
    let carry_room = bytes_left(
        candidate.work().limits().max_bytes,
        candidate.work().resident_bytes(),
    )?;
    feature_limits.selection.max_bytes = feature_limits.selection.max_bytes.min(carry_room / 4);
    // The carry planner accounts for the borrowed resolved inputs itself.
    feature_limits.max_working_bytes = feature_limits
        .max_working_bytes
        .min(add_bytes(feature_bytes, carry_room)?);
    feature_limits.selection.max_elapsed_ms = feature_limits
        .selection
        .max_elapsed_ms
        .min(feature_limits.max_elapsed_ms);
    feature_limits.selection.max_publication_bytes = feature_limits
        .selection
        .max_publication_bytes
        .min(carry_room);
    feature_limits.max_total_faces = feature_limits.max_total_faces.min(carry_room / 96);
    let permitted_ids: Vec<String> = features
        .iter()
        .filter(|f| permitted.iter().any(|name| name == &f.name))
        .map(|f| f.feature_id.clone())
        .collect();
    let declared: Vec<operations::DeclaredMapping> = match &candidate {
        ActiveCandidate::Regular(regular) => regular.declared_mappings().to_vec(),
        _ => Vec::new(),
    };
    let carry = feature::edit_carry::plan_carry(&feature::edit_carry::CarryInput {
        parent_binding: &binding,
        parent_features: &record.features,
        parent_states: &record.feature_states,
        parent: &parent,
        child: candidate.asset(),
        mapping: candidate.mapping(),
        resolved: &features,
        shape_permitted: &permitted_ids,
        declared: &declared,
        edit_request_id: &request.request_id,
        limits: &feature_limits,
    })?;
    feature_limits.max_elapsed_ms = feature_limits
        .max_elapsed_ms
        .min(remaining(start, &request.limits)?);
    let (states, carry_summary) =
        feature::edit_carry::persist_carry(document, carry, &feature_limits)?;
    let cut_state_reserve = if matches!(
        &candidate,
        ActiveCandidate::Cut { .. }
            | ActiveCandidate::Repair { .. }
            | ActiveCandidate::Construct { .. }
            | ActiveCandidate::Blender { .. }
    ) {
        let reserve = memory::json_reserve(&states, super::document::MAX_MANIFEST_BYTES)?;
        candidate.work_mut().admit(reserve.peak_bytes)?;
        reserve.peak_bytes
    } else {
        0
    };
    let cut_lineage = match &mut candidate {
        ActiveCandidate::Cut { result, work } => Some(transaction_cut::build(
            &parent,
            &record,
            &binding,
            result,
            work,
            start,
            &request.limits,
        )?),
        ActiveCandidate::Repair { result, work } => Some(transaction_cut::build_topology(
            &parent,
            &record,
            &binding,
            transaction_cut::TopologyLineageInput {
                asset: &result.asset,
                selected_object: result.summary.selected_object,
                current_mesh: result.summary.current_mesh,
                generated_faces: result.summary.generated_faces,
                faces: &result.faces,
                split_corners: &result.split_corners,
                method: super::lineage::LineageMethod::ExactRepair,
            },
            work,
            start,
            &request.limits,
        )?),
        ActiveCandidate::Construct { result, work } => Some(transaction_cut::build_topology(
            &parent,
            &record,
            &binding,
            transaction_cut::TopologyLineageInput {
                asset: &result.asset,
                selected_object: result.summary.selected_object,
                current_mesh: result.summary.current_mesh,
                generated_faces: result.summary.generated_faces,
                faces: &result.faces,
                split_corners: &result.split_corners,
                method: super::lineage::LineageMethod::ExactBoolean,
            },
            work,
            start,
            &request.limits,
        )?),
        ActiveCandidate::Blender { result, work } => Some(transaction_cut::build_topology(
            &parent,
            &record,
            &binding,
            transaction_cut::TopologyLineageInput {
                asset: &result.asset,
                selected_object: result.summary.selected_object,
                current_mesh: result.summary.current_mesh,
                generated_faces: result.summary.generated_faces,
                faces: &result.faces,
                split_corners: &result.split_corners,
                method: super::lineage::LineageMethod::BlenderAdapter,
            },
            work,
            start,
            &request.limits,
        )?),
        ActiveCandidate::Regular(_) => None,
    };
    publish_limits.max_elapsed_ms = publish_limits
        .max_elapsed_ms
        .min(remaining(start, &request.limits)?);
    let derived_reserve = memory::derived_record_reserve(&preflight, candidate.asset(), &states)?;
    candidate.work_mut().release(cut_state_reserve);
    candidate.work_mut().admit(derived_reserve)?;
    let mut prepared = publication::prepare_geometry(
        document,
        &binding,
        &parent,
        candidate.asset(),
        &publish_limits,
    )?;
    prepared.feature_states = states;
    // `prepare_geometry` clones parent metadata. An unrelated FM03 edit cannot inherit the
    // parent's face-indexed lineage; a cut installs its own validated relation below.
    prepared.lineage = None;
    let lineage_report = if let Some(built) = cut_lineage.as_ref() {
        if built.raw_bytes > publish_limits.max_buffer_bytes {
            return Err(budget(
                "max_buffer_bytes",
                format!(
                    "Lineage needs {} typed output bytes; publication cap is {}.",
                    built.raw_bytes, publish_limits.max_buffer_bytes
                ),
            ));
        }
        let mut limits = LineageStoreLimits::default();
        limits.max_faces = limits.max_faces.min(built.csr.classes.len() as u64);
        limits.max_entries = limits.max_entries.min(built.csr.entries.len() as u64);
        limits.max_traces = limits.max_traces.min(built.csr.corner_traces.len() as u64);
        limits.max_projection = 0;
        limits.max_sources = limits.max_sources.min(built.csr.source_table.len());
        limits.max_bytes = limits.max_bytes.min(candidate.work().limits().max_bytes);
        limits.max_elapsed_ms = remaining(start, &request.limits)?;
        limits.cancellation = request.limits.cancellation.clone();
        // Eight streamed typed blobs plus cloned small source metadata coexist with the
        // dense parent, child, feature states and CSR. Admit them before the first write.
        let source_bytes = (built.csr.source_table.len() as u64)
            .checked_mul(1024)
            .ok_or_else(|| budget("max_bytes", "Lineage metadata reserve overflow."))?;
        let write_reserve = add_bytes(160 * 1024, source_bytes)?;
        candidate.work_mut().admit(write_reserve)?;
        let stored =
            lineage_store::write_lineage(document, &binding, &record, &built.csr, &limits)?;
        remaining(start, &request.limits)?;
        let record_reserve = memory::json_reserve(&stored, super::document::MAX_MANIFEST_BYTES)?;
        candidate.work_mut().admit(record_reserve.peak_bytes)?;
        prepared.lineage = Some(stored);
        Some(built.report.clone())
    } else {
        None
    };
    let work_steps = candidate.work().steps();
    let lineage_validator_step_reservation = cut_lineage
        .as_ref()
        .map(|built| built.validator_step_reservation);
    let lineage_admitted_bytes = cut_lineage.as_ref().map(|built| built.admitted_bytes);
    let lineage_raw_bytes = cut_lineage.as_ref().map(|built| built.raw_bytes);
    let peak_admitted_bytes = add_bytes(
        candidate.work().peak_bytes(),
        add_bytes(feature_bytes, metadata_bytes)?,
    )?;
    // Buffer publication no longer needs the dense geometry. Release it before
    // expanding the compact trace/report into JSON and taking the document lock.
    drop(candidate);
    drop(cut_lineage);
    drop(features);
    drop(parent);
    drop(record);
    let trace = EffectsTrace {
        operations: &effects,
        preservation: &preservation,
        features: &carry_summary,
        lineage: lineage_report.as_ref(),
        lineage_validator_step_reservation,
        lineage_admitted_bytes,
        lineage_raw_bytes,
        checks: match &checks {
            Some(report) => ChecksTrace::Completed(report),
            None => ChecksTrace::Unchecked {
                intersections: "unchecked",
                reason: "No global geometry postconditions requested.",
            },
        },
        tolerated: tolerated_sections,
        implementation_sha256: &implementation,
        work_steps,
        peak_admitted_bytes,
        geometry_scope: "Declared authoring postconditions only; manufacturing remains unchecked.",
    };
    let effect_reserve = memory::json_reserve(&trace, publish_limits.max_effect_bytes)?;
    let trace_reserve = memory::trace_publication_reserve(
        &preflight,
        &prepared,
        &sources,
        request_reserve,
        effect_reserve,
    )?;
    memory::require_room(
        add_bytes(metadata_bytes, derived_reserve)?,
        trace_reserve,
        request.limits.max_bytes,
    )?;
    let trace_value = serde_json::to_value(&trace)
        .map_err(|e| error("edit_invalid", "effects", e.to_string(), 2))?;
    prepared.edit = Some(EditTrace {
        request_id: key.id,
        request_sha256: key.sha256,
        canonical_request: serde_json::to_value(request)
            .map_err(|e| error("edit_invalid", "request", e.to_string(), 2))?,
        bound_sources: sources,
        effects: trace_value,
        restored_from: None,
    });
    remaining(start, &request.limits)?;
    publish_limits.max_elapsed_ms = publish_limits
        .max_elapsed_ms
        .min(remaining(start, &request.limits)?);
    publication::publish_edit(
        document,
        &binding,
        prepared,
        if request.propose {
            EditMode::Propose
        } else {
            EditMode::Accept
        },
        &publish_limits,
    )
}

/// The complete agent-facing edit request. Geometry replay never republishes
/// images or advances the head. An existing image is not asserted valid merely
/// because its path still exists.
pub fn edit_from_request(document: &Path, path: &Path) -> ModelResult<Value> {
    edit_from_request_with_mode(document, path, false)
}

pub fn edit_from_request_with_mode(
    document: &Path,
    path: &Path,
    propose: bool,
) -> ModelResult<Value> {
    let started = Instant::now();
    let mut request: EditRequest = requests::read_request(path)?;
    // The effective mode is part of the persisted canonical request and its
    // idempotency digest, including when selected by the CLI flag.
    request.propose |= propose;
    let published = edit(document, &request)?;
    let observation = match &request.observation {
        None => json!({"status":"not_requested"}),
        Some(spec) if published.replayed => json!({
            "status":"not_repeated_on_geometry_replay", "requested_output":spec.output,
            "hint":"Reuse the previously returned bound observation, or request a new model observe for resulting.revision. Geometry was not repeated."
        }),
        Some(spec) => {
            let output = if spec.output.is_absolute() {
                spec.output.clone()
            } else {
                path.parent().unwrap_or(Path::new(".")).join(&spec.output)
            };
            let result = (|| {
                let mut limits = ImportLimits::default();
                limits.max_decoded_bytes = limits.max_decoded_bytes.min(request.limits.max_bytes);
                let (asset, status) = store::load_document_with_status_with_intent_limits(
                    document,
                    Some(&published.resulting.revision),
                    &limits,
                    &source_limits(started, &request.limits)?,
                )?;
                if ModelBinding::from_status(&status)? != published.resulting {
                    return Err(error(
                        "model_artifact_changed",
                        "observation",
                        "Committed result changed before observation.",
                        5,
                    ));
                }
                requests::observe_typed_request(
                    &asset,
                    &published.resulting,
                    spec.request.clone(),
                    path,
                    &output,
                )
            })();
            match result {
                Ok(value) => json!({"status":"available","result":value}),
                Err(e) => json!({"status":"failed","geometry_result_preserved":true,"error":e,
                    "hint":"The geometry result is already published. Inspect resulting/current_head; retry only model observe for that exact revision, using a fresh output path."}),
            }
        }
    };
    Ok(
        json!({"model":published.resulting,"current_head":published.current_head,
        "edit":published,"observation":observation,"manufacturing_checks":"unchecked"}),
    )
}

#[cfg(test)]
mod cut_tests {
    use super::*;
    use crate::modeller::import::stl::parse_stl;
    use crate::modeller::mesh::ImportOptions;
    use crate::modeller::operations::{Closure, CutPlane, GeneratedStyle, KeepSide};
    use crate::modeller::select::{Query, SelectOptions};
    use crate::modeller::select_store::QueryProvenance;
    use crate::modeller::spatial::FaceRef;
    use std::fs;

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let root = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-cut-tests"));
            let root = root.join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn document(&self) -> PathBuf {
            self.0.join("document")
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "Retained failed FM06 transaction test at {}",
                    self.0.display()
                );
            } else {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn binary_cube() -> Vec<u8> {
        let points: [[f32; 3]; 8] = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 2.0],
            [1.0, 0.0, 2.0],
            [1.0, 1.0, 2.0],
            [0.0, 1.0, 2.0],
        ];
        let faces: [[usize; 3]; 12] = [
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7],
        ];
        let mut bytes = vec![0u8; 80];
        bytes.extend_from_slice(&(faces.len() as u32).to_le_bytes());
        for face in faces {
            bytes.extend_from_slice(&[0u8; 12]); // normal is advisory; corners define winding
            for corner in face {
                for coordinate in points[corner] {
                    bytes.extend_from_slice(&coordinate.to_le_bytes());
                }
            }
            bytes.extend_from_slice(&0u16.to_le_bytes());
        }
        bytes
    }

    fn cut_params() -> CutParams {
        CutParams {
            plane: CutPlane {
                point_mm: [0.0, 0.0, 1.0],
                normal: [0.0, 0.0, 1.0],
            },
            keep: KeepSide::Positive,
            snap_tolerance_mm: 1e-9,
            closure: Closure::Cap,
            style: GeneratedStyle {
                material: None,
                colour: None,
            },
            max_loop_vertices: 64,
            max_miter_ratio: 4.0,
        }
    }

    fn required_checks() -> RequiredChecks {
        RequiredChecks {
            checks: vec![
                CheckName::DegenerateFaces,
                CheckName::DuplicateFaces,
                CheckName::BoundaryEdges,
                CheckName::NonmanifoldEdges,
                CheckName::NonmanifoldVertices,
                CheckName::WindingCoherence,
                CheckName::ShellOrientation,
                CheckName::Intersections,
            ],
            options: CheckOptions::default(),
            tolerate: Vec::new(),
        }
    }

    fn request(binding: ModelBinding, selection: SelectionRef, id: &str) -> EditRequest {
        EditRequest {
            schema: EDIT_SCHEMA.into(),
            request_id: id.into(),
            expected_parent: binding,
            operations: vec![NamedOperation {
                id: "base-cut".into(),
                selection: EditSelection::Stored { selection },
                edit: Operation::Cut {
                    parameters: cut_params(),
                },
            }],
            protect: vec![],
            propose: false,
            limits: EditLimits::default(),
            selection_limits: SelectionStoreLimits::default(),
            feature_limits: FeatureLimits::default(),
            publication_limits: PublicationLimits::default(),
            require: Some(required_checks()),
            observation: None,
        }
    }

    #[test]
    fn capped_cut_carries_elsewhere_opening_and_boundary_but_plinth_refuses() {
        let scratch = TestDirectory::new();
        let document = scratch.document();
        let source = scratch.0.join("disjoint-cubes.stl");
        let bytes = binary_cube();
        fs::write(&source, &bytes).unwrap();
        let mut asset = parse_stl(
            &bytes,
            &ImportOptions {
                stl_unit_mm: Some(1.0),
                ..ImportOptions::default()
            },
        )
        .unwrap();
        let mut other = asset.objects[0].clone();
        other.id = "opening-object".into();
        other.name = "untouched opening host".into();
        other.transform[0][3] = 5.0;
        asset.objects.push(other);
        let initial = ModelBinding::from_status(
            &store::create_document(&document, &source, &bytes, "stl", &asset).unwrap(),
        )
        .unwrap();

        let on_other = super::super::select::select(
            &asset,
            &Query::Objects { objects: vec![1] },
            &SelectOptions::default(),
        )
        .unwrap();
        assert_eq!(on_other.set.len(), 12);
        let saved = select_store::save_selection(
            &document,
            &initial,
            &on_other.set,
            QueryProvenance {
                request: json!({"kind":"objects","objects":[1]}),
                query_sha256: on_other.report.query_sha256.clone(),
                bound_selections: vec![],
            },
            &on_other.report,
            None,
            &SelectionStoreLimits::default(),
        )
        .unwrap();
        let mut parent = initial;
        let mut feature_ids = Vec::new();
        for kind in ["opening", "boundary"] {
            let declared = super::super::feature::declare_feature(
                &document,
                &parent,
                super::super::feature::FeatureInput {
                    constraints: vec![],
                    source_bindings: vec![],
                    name: format!("other-{kind}"),
                    selections: vec![saved.id.clone()],
                    protect: true,
                    description: Some(format!("Explicit faces on untouched object 1: {kind}")),
                    kind: Some(kind.into()),
                },
                &FeatureLimits::default(),
            )
            .unwrap();
            feature_ids.push(declared.feature.id);
            parent = declared.model;
        }
        let (_, parent_record) =
            store::read_records(&document, Some(&parent.revision), &ImportLimits::default())
                .unwrap();
        assert_eq!(parent_record.features.len(), 2);
        let selection = save_whole(&document, &parent, &asset);
        let capped = edit(
            &document,
            &request(parent.clone(), selection, "cap-elsewhere-opening"),
        )
        .unwrap();
        assert_ne!(capped.resulting, parent);
        assert_eq!(capped.current_head, capped.resulting);

        let (child, child_status) = store::load_document_with_status(
            &document,
            Some(&capped.resulting.revision),
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(
            ModelBinding::from_status(&child_status).unwrap(),
            capped.resulting
        );
        assert_eq!(child.objects.len(), 2);
        assert_eq!(child.meshes.len(), 2); // shared source mesh: selected instance is COW
        assert_eq!(child.objects[1], asset.objects[1]);
        assert_eq!(child.meshes[0], asset.meshes[0]);
        let (_, child_record) = store::read_records(
            &document,
            Some(&capped.resulting.revision),
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&child_record.features).unwrap(),
            serde_json::to_value(&parent_record.features).unwrap()
        );
        assert_eq!(child_record.feature_states.len(), 2);
        for (state, id) in child_record.feature_states.iter().zip(&feature_ids) {
            let super::super::feature::FeatureState::Carried(carried) = state else {
                panic!("elsewhere opening/boundary feature was not carried: {state:?}");
            };
            assert_eq!(&carried.feature_id, id);
            assert_eq!(carried.parent, parent);
            assert!(carried.protect);
            assert_eq!(carried.faces, 12);
            assert_eq!(carried.changed_members, 0);
            assert_eq!(
                carried.before_geometry_sha256,
                carried.after_geometry_sha256
            );
        }
        let proof =
            &child_record.edit.as_ref().expect("edit trace").effects["operations"][0]["semantics"];
        assert_eq!(proof["schema"], "3dp/model-cut-semantics/1");
        assert_eq!(proof["features"], json!(feature_ids));
        assert_eq!(proof["selected_object"], 0);
        assert_eq!(proof["closure"], "cap");
        assert_eq!(proof["max_snap_distance_mm"], 0.0);
        assert_eq!(
            proof["parent_check"]["intersection_scope"],
            "within_objects"
        );
        assert_eq!(proof["parent_check"]["shell_scope"], "per_object");
        assert_eq!(proof["parent_check"]["closed_shells"], 2);

        let child_selection = save_whole(&document, &capped.resulting, &child);
        let mut plinth = request(
            capped.resulting.clone(),
            child_selection,
            "plinth-near-elsewhere-opening",
        );
        if let Operation::Cut { parameters } = &mut plinth.operations[0].edit {
            parameters.plane.point_mm[2] = 1.5;
            parameters.closure = Closure::Plinth {
                height_mm: 0.5,
                footprint_offset_mm: 0.3,
            };
        }
        let head_before = fs::read(document.join("model.json")).unwrap();
        let error = edit(&document, &plinth).unwrap_err();
        assert_eq!(error.code, "edit_feature_unresolved");
        assert_eq!(error.field.as_deref(), Some("features"));
        assert_eq!(
            ModelBinding::from_status(&store::status(&document).unwrap()).unwrap(),
            capped.resulting
        );
        assert_eq!(fs::read(document.join("model.json")).unwrap(), head_before);
    }

    #[test]
    fn cut_request_requires_single_operation_and_explicit_complete_checks() {
        let binding = ModelBinding {
            document_id: "doc".into(),
            revision: "r0001".into(),
            revision_sha256: "a".repeat(64),
        };
        let selection = SelectionRef {
            id: "s0001".into(),
            record_sha256: "b".repeat(64),
            membership_sha256: "c".repeat(64),
            model: binding.clone(),
        };
        let mut request = request(binding, selection, "one");
        assert!(validate_request(&request).is_ok());
        request.require.as_mut().unwrap().checks.pop();
        assert_eq!(
            validate_request(&request).unwrap_err().field.as_deref(),
            Some("require.checks")
        );
        request.require = Some(required_checks());
        request.operations.push(request.operations[0].clone());
        assert_eq!(
            validate_request(&request).unwrap_err().field.as_deref(),
            Some("operations.id")
        );
        request.operations[1].id = "second".into();
        assert_eq!(
            validate_request(&request).unwrap_err().field.as_deref(),
            Some("operations")
        );
        request.operations.pop();
        request
            .require
            .as_mut()
            .unwrap()
            .options
            .intersections
            .as_mut()
            .unwrap()
            .scope = IntersectionScope::WithinObjects;
        assert_eq!(
            validate_request(&request).unwrap_err().field.as_deref(),
            Some("require.options.intersections")
        );
    }

    fn save_whole(document: &Path, binding: &ModelBinding, asset: &ModelAsset) -> SelectionRef {
        let result = super::super::select::select(
            asset,
            &Query::Objects { objects: vec![0] },
            &SelectOptions::default(),
        )
        .unwrap();
        let selected = asset.meshes[asset.objects[0].mesh].triangles.len();
        assert_eq!(result.set.len(), selected);
        select_store::save_selection(
            document,
            binding,
            &result.set,
            QueryProvenance {
                request: json!({"kind":"objects","objects":[0]}),
                query_sha256: result.report.query_sha256.clone(),
                bound_selections: vec![],
            },
            &result.report,
            None,
            &SelectionStoreLimits::default(),
        )
        .unwrap()
    }

    #[test]
    fn two_unshared_cuts_keep_one_mesh_and_undo_restores_each_parent() {
        let scratch = TestDirectory::new();
        let document = scratch.document();
        let source = scratch.0.join("one-box.stl");
        let bytes = binary_cube();
        fs::write(&source, &bytes).unwrap();
        let original = parse_stl(
            &bytes,
            &ImportOptions {
                stl_unit_mm: Some(1.0),
                ..ImportOptions::default()
            },
        )
        .unwrap();
        let initial = ModelBinding::from_status(
            &store::create_document(&document, &source, &bytes, "stl", &original).unwrap(),
        )
        .unwrap();
        let first_selection = save_whole(&document, &initial, &original);
        let first = edit(
            &document,
            &request(initial.clone(), first_selection, "cut-one"),
        )
        .unwrap();
        let first_asset = store::load_document(
            &document,
            Some(&first.resulting.revision),
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(first_asset.meshes.len(), 1);
        assert_eq!(first_asset.objects[0].mesh, 0);
        let second_selection = save_whole(&document, &first.resulting, &first_asset);
        let mut second_request = request(first.resulting.clone(), second_selection, "cut-two");
        if let Operation::Cut { parameters } = &mut second_request.operations[0].edit {
            parameters.plane.point_mm[2] = 1.5;
        }
        let second = edit(&document, &second_request).unwrap();
        let second_asset = store::load_document(
            &document,
            Some(&second.resulting.revision),
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(second_asset.meshes.len(), 1);
        assert_eq!(second_asset.objects[0].mesh, 0);
        assert_ne!(second_asset, first_asset);
        let first_undo = undo(
            &document,
            &UndoRequest {
                schema: UNDO_SCHEMA.into(),
                request_id: "undo-second-cut".into(),
                expected_parent: second.resulting.clone(),
                limits: PublicationLimits::default(),
            },
        )
        .unwrap();
        let restored_first = store::load_document(
            &document,
            Some(&first_undo.resulting.revision),
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(restored_first, first_asset);
        let second_undo = undo(
            &document,
            &UndoRequest {
                schema: UNDO_SCHEMA.into(),
                request_id: "undo-first-cut".into(),
                expected_parent: first_undo.resulting,
                limits: PublicationLimits::default(),
            },
        )
        .unwrap();
        let restored_original = store::load_document(
            &document,
            Some(&second_undo.resulting.revision),
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(restored_original, original);
        assert_eq!(fs::read(source).unwrap(), bytes);
    }

    #[test]
    fn overlapping_plinth_fails_all_object_intersections_without_publication() {
        let scratch = TestDirectory::new();
        let document = scratch.document();
        let source = scratch.0.join("near-boxes.stl");
        let bytes = binary_cube();
        fs::write(&source, &bytes).unwrap();
        let mut asset = parse_stl(
            &bytes,
            &ImportOptions {
                stl_unit_mm: Some(1.0),
                ..ImportOptions::default()
            },
        )
        .unwrap();
        let mut other = asset.objects[0].clone();
        other.id = "near-instance".into();
        other.transform[0][3] = 1.2;
        asset.objects.push(other);
        let parent = ModelBinding::from_status(
            &store::create_document(&document, &source, &bytes, "stl", &asset).unwrap(),
        )
        .unwrap();
        let selection = save_whole(&document, &parent, &asset);
        let mut request = request(parent.clone(), selection, "overlap-cut");
        if let Operation::Cut { parameters } = &mut request.operations[0].edit {
            parameters.closure = Closure::Plinth {
                height_mm: 0.5,
                footprint_offset_mm: 0.3,
            };
        }
        let error = edit(&document, &request).err().unwrap();
        assert_eq!(error.code, "edit_postcondition_failed");
        assert_eq!(error.exit_code, 1);
        assert!(error.message.contains("Intersections"), "{error:?}");
        assert_eq!(
            ModelBinding::from_status(&store::status(&document).unwrap()).unwrap(),
            parent
        );
    }

    #[test]
    fn cut_publishes_exact_lineage_reopens_retries_and_undoes() {
        let scratch = TestDirectory::new();
        let document = scratch.document();
        let source = scratch.0.join("box.stl");
        let bytes = binary_cube();
        fs::write(&source, &bytes).unwrap();
        let mut asset = parse_stl(
            &bytes,
            &ImportOptions {
                stl_unit_mm: Some(1.0),
                ..ImportOptions::default()
            },
        )
        .unwrap();
        let mut other = asset.objects[0].clone();
        other.id = "second-instance".into();
        other.name = "untouched instance".into();
        other.transform[0][3] = 5.0;
        asset.objects.push(other);
        let status = store::create_document(&document, &source, &bytes, "stl", &asset).unwrap();
        let binding = ModelBinding::from_status(&status).unwrap();
        let full = super::super::select::select(
            &asset,
            &Query::Objects { objects: vec![0] },
            &SelectOptions::default(),
        )
        .unwrap();
        assert_eq!(full.set.len(), 12);
        let saved = select_store::save_selection(
            &document,
            &binding,
            &full.set,
            QueryProvenance {
                request: json!({"kind":"objects","objects":[0]}),
                query_sha256: full.report.query_sha256.clone(),
                bound_selections: vec![],
            },
            &full.report,
            None,
            &SelectionStoreLimits::default(),
        )
        .unwrap();

        let one_face = super::super::select::select(
            &asset,
            &Query::Faces {
                faces: vec![FaceRef {
                    object: 0,
                    mesh: 0,
                    face: 2,
                }],
            },
            &SelectOptions::default(),
        )
        .unwrap();
        let partial = select_store::save_selection(
            &document,
            &binding,
            &one_face.set,
            QueryProvenance {
                request: json!({"kind":"faces","faces":[{"object":0,"mesh":0,"face":2}]}),
                query_sha256: one_face.report.query_sha256.clone(),
                bound_selections: vec![],
            },
            &one_face.report,
            None,
            &SelectionStoreLimits::default(),
        )
        .unwrap();
        let refused = edit(&document, &request(binding.clone(), partial, "partial-cut"))
            .err()
            .unwrap();
        assert_eq!(refused.code, "edit_cut_refused");
        let before = store::status(&document).unwrap();
        assert_eq!(ModelBinding::from_status(&before).unwrap(), binding);

        let request = request(binding.clone(), saved, "whole-cut");
        let published = edit(&document, &request).unwrap();
        assert!(!published.replayed);
        assert_ne!(published.resulting, binding);
        let (cut_asset, cut_status) = store::load_document_with_status(
            &document,
            Some(&published.resulting.revision),
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(
            ModelBinding::from_status(&cut_status).unwrap(),
            published.resulting
        );
        assert_eq!(cut_asset.objects.len(), 2);
        assert_eq!(cut_asset.meshes.len(), 2);
        assert_eq!(cut_asset.objects[1], asset.objects[1]);
        assert_eq!(cut_asset.meshes[0], asset.meshes[0]);
        let (_, parent_record) =
            store::read_records(&document, Some(&binding.revision), &ImportLimits::default())
                .unwrap();
        let (_, child_record) = store::read_records(
            &document,
            Some(&published.resulting.revision),
            &ImportLimits::default(),
        )
        .unwrap();
        let stored = child_record
            .lineage
            .as_ref()
            .expect("cut lineage in revision");
        let csr = lineage_store::read_lineage(
            &document,
            stored,
            &binding,
            &parent_record,
            &LineageStoreLimits::default(),
        )
        .unwrap();
        assert_eq!(
            csr.classes.len(),
            cut_asset
                .objects
                .iter()
                .map(|object| cut_asset.meshes[object.mesh].triangles.len())
                .sum::<usize>()
        );
        assert!(
            csr.classes
                .iter()
                .any(|class| matches!(class, super::super::lineage::FaceClass::Split))
        );
        assert!(
            csr.classes
                .iter()
                .any(|class| matches!(class, super::super::lineage::FaceClass::Generated(_)))
        );
        assert!(csr.projection.is_empty());
        assert_eq!(csr.source_table.len(), 2);
        for source_mesh in &csr.source_table {
            assert_eq!(source_mesh.revision, binding);
            let recorded = &parent_record.meshes[source_mesh.mesh as usize];
            assert_eq!(source_mesh.positions_sha256, recorded.positions.sha256);
            assert_eq!(source_mesh.triangles_sha256, recorded.triangles.sha256);
        }
        assert_eq!(csr.child_object_offsets.len(), 3);
        let untouched = csr.child_object_offsets[1] as usize;
        for (face, child_face) in (untouched..csr.classes.len()).enumerate() {
            let begin = csr.offsets[child_face] as usize;
            let end = csr.offsets[child_face + 1] as usize;
            assert_eq!(end - begin, 1);
            assert_eq!(csr.entries[begin].source_mesh, 1);
            assert_eq!(csr.entries[begin].face, face as u32);
        }
        assert!(
            csr.classes[untouched..]
                .iter()
                .all(|class| matches!(class, super::super::lineage::FaceClass::Unchanged))
        );
        assert_eq!(
            edit(&document, &request).unwrap().resulting,
            published.resulting
        );
        assert!(edit(&document, &request).unwrap().replayed);
        let mut changed = request.clone();
        if let Operation::Cut { parameters } = &mut changed.operations[0].edit {
            parameters.plane.point_mm[2] = 0.75;
        }
        let conflict = edit(&document, &changed).err().unwrap();
        assert_eq!(conflict.exit_code, 5);
        assert_eq!(
            ModelBinding::from_status(&store::status(&document).unwrap()).unwrap(),
            published.resulting
        );

        let undone = undo(
            &document,
            &UndoRequest {
                schema: UNDO_SCHEMA.into(),
                request_id: "undo-cut".into(),
                expected_parent: published.resulting.clone(),
                limits: PublicationLimits::default(),
            },
        )
        .unwrap();
        let (restored, _) = store::load_document_with_status(
            &document,
            Some(&undone.resulting.revision),
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(restored, asset);
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }
    #[test]
    fn required_geometry_checks_share_the_actual_edit_work_allowance() {
        let scratch = TestDirectory::new();
        let document = scratch.document();
        let source = scratch.0.join("check-budget-box.stl");
        let bytes = binary_cube();
        fs::write(&source, &bytes).unwrap();
        let original = parse_stl(
            &bytes,
            &ImportOptions {
                stl_unit_mm: Some(1.0),
                ..ImportOptions::default()
            },
        )
        .unwrap();
        let parent = ModelBinding::from_status(
            &store::create_document(&document, &source, &bytes, "stl", &original).unwrap(),
        )
        .unwrap();
        let selection = save_whole(&document, &parent, &original);
        let mut requested = request(parent.clone(), selection, "measured-check-work");
        requested.propose = true;
        requested.operations[0].edit = Operation::Transform {
            parameters: TransformParams::Translate {
                delta_mm: [1.0, 0.0, 0.0],
                connectivity: Connectivity::ExactPosition,
            },
        };
        let positive = edit(&document, &requested).unwrap();
        let steps = positive.effects["work_steps"].as_u64().unwrap();
        assert!(steps > 1);
        assert_eq!(positive.current_head, parent);
        assert_eq!(positive.effects["checks"]["all_clear"], true);
        let stable_head = fs::read(document.join("model.json")).unwrap();
        requested.request_id = "one-step-short-check-work".into();
        requested.limits.max_work_steps = steps - 1;
        let refused = edit(&document, &requested).unwrap_err();
        assert_eq!(refused.code, "edit_budget_exceeded");
        assert_eq!(refused.field.as_deref(), Some("max_work_steps"));
        assert!(refused.message.contains("geometry checks"));
        assert_eq!(fs::read(document.join("model.json")).unwrap(), stable_head);
        assert_eq!(
            store::load_document(&document, None, &ImportLimits::default()).unwrap(),
            original
        );
    }
}

#[cfg(test)]
#[path = "transaction_repair_tests.rs"]
mod repair_tests;

#[cfg(test)]
#[path = "transaction_stitch_tests.rs"]
mod stitch_tests;

#[cfg(test)]
#[path = "transaction_construct_tests.rs"]
mod construct_tests;
