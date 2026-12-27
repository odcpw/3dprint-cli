//! `model repair`: local repair driven by located FM04 findings.
//!
//! 1. Run the complete FM04 check on the accepted head and collect every located finding of the
//!    requested classes (self-intersecting and coplanar-overlapping pairs, optional contact and
//!    unresolved pairs, degenerate and duplicate faces, open boundary edges, non-manifold edges
//!    and vertices). A clean head is an explicit no-op: nothing is written.
//! 2. Grow each defect face by `halo_rings` rings (exact corner position) into repair windows.
//!    A window that reaches a protected feature or a declared opening refuses, unless the request
//!    names that feature in `allow_near`; its faces are then left out of the window and pinned.
//!    Overlapping windows merge. Each window's seam must be one simple loop (a disk); a pinched
//!    or ring-shaped window grows by up to `max_extra_rings` more rings, then refuses.
//! 3. When every finding is an exact zero-area or duplicate face, the native exact cleanup is
//!    tried first. Otherwise (or when it does not clear the model) the declared Blender adapter
//!    runs the pinned `adapter_repair_patch` script in window mode on all windows at once: delete
//!    each window, fill each seam loop with a constrained Delaunay patch in its best-fit plane,
//!    lift it onto a quadric fitted to the seam neighbourhood. The adapter maps the
//!    result back natively, refuses moved seams or context, measures every window's new edge
//!    lengths and two-sided deviation against declared maxima, and the edit transaction rechecks
//!    the WHOLE result with all eight FM04 checks before anything is published.
//!
//! Nothing here establishes printability or that a mesh is "repaired" beyond the located,
//! rechecked defect classes.
use super::adapters::blender::{AdapterBudget, AdapterMode, BlenderParams};
use super::adapters::patch_verify::PatchRequirement;
use super::check::{
    self, CheckLimits, CheckName, CheckOptions, CheckReport, CheckSection, Finding,
    ShellScope,
};
use super::feature::{self, FeatureLimits, Resolution};
use super::intersection::{IntersectionOptions, IntersectionScope};
use super::mesh::{IDENTITY, ImportLimits, ModelAsset, ModelError, ModelResult};
use super::observation::ModelBinding;
use super::operations::{EditLimits, RepairParams};
use super::select::{self, FaceSet, SelectOptions};
use super::select_store::{self, QueryProvenance, SelectionRef, SelectionStoreLimits};
use super::spatial::{FaceRef, SpatialLimits};
use super::transaction::{
    self, EDIT_SCHEMA, EditRequest, EditSelection, NamedOperation, Operation, RequiredChecks,
    ToleratedFinding,
};
use super::{requests, store};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const REQUEST_SCHEMA: &str = "3dp/model-repair-request/1";
pub const RECORD_SCHEMA: &str = "3dp/model-repair-record/1";
pub const PROFILE: &str = "profiles/fmodeller/repair.toml";
const PROFILE_SCHEMA: &str = "3dp/fmodeller-repair/1";
pub const SCRIPT: &str = "adapter_repair_patch";
/// Completed repairs, for idempotent replay of a request ID.
pub const RECORDS_DIR: &str = "repairs";

const ALL_CHECKS: [CheckName; 8] = [
    CheckName::DegenerateFaces,
    CheckName::DuplicateFaces,
    CheckName::BoundaryEdges,
    CheckName::NonmanifoldEdges,
    CheckName::NonmanifoldVertices,
    CheckName::WindingCoherence,
    CheckName::ShellOrientation,
    CheckName::Intersections,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefectClass {
    /// Proper crossings and positive-area coplanar overlaps.
    Intersections,
    /// Contact and unresolved intersection pairs (the section's inconclusive items).
    Contacts,
    DegenerateFaces,
    DuplicateFaces,
    BoundaryEdges,
    NonmanifoldEdges,
    NonmanifoldVertices,
}

impl DefectClass {
    const ALL: [DefectClass; 7] = [
        DefectClass::Intersections,
        DefectClass::Contacts,
        DefectClass::DegenerateFaces,
        DefectClass::DuplicateFaces,
        DefectClass::BoundaryEdges,
        DefectClass::NonmanifoldEdges,
        DefectClass::NonmanifoldVertices,
    ];
    fn name(self) -> &'static str {
        match self {
            Self::Intersections => "intersections",
            Self::Contacts => "contacts",
            Self::DegenerateFaces => "degenerate_faces",
            Self::DuplicateFaces => "duplicate_faces",
            Self::BoundaryEdges => "boundary_edges",
            Self::NonmanifoldEdges => "nonmanifold_edges",
            Self::NonmanifoldVertices => "nonmanifold_vertices",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Accept {
    /// Publish only when all eight checks are clear on the whole result.
    #[default]
    AllClear,
    /// Publish a partial repair: every remaining finding must be exactly a parent finding on
    /// unchanged faces, and every section's coverage complete. The result is not export-ready.
    NoNewFindings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    /// Native exact cleanup first when every finding is an exact zero-area/duplicate face,
    /// otherwise (or when that does not clear the model) the Blender patch.
    #[default]
    Auto,
    /// The Blender patch only.
    Adapter,
    /// The native exact cleanup only.
    Native,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchShape {
    #[serde(default)]
    pub target_edge_mm: Option<f64>,
    /// "quadric" (default: continue the surrounding curvature) or "membrane".
    #[serde(default)]
    pub shape: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairRequest {
    pub schema: String,
    pub request_id: String,
    pub expected_parent: ModelBinding,
    /// Defect classes to repair; default all seven. Findings of other classes refuse.
    #[serde(default)]
    pub classes: Option<Vec<DefectClass>>,
    #[serde(default)]
    pub halo_rings: Option<u32>,
    #[serde(default)]
    pub context_rings: Option<u32>,
    #[serde(default)]
    pub max_edge_length_mm: Option<f64>,
    #[serde(default)]
    pub max_deviation_mm: Option<f64>,
    #[serde(default)]
    pub max_extra_rings: Option<u32>,
    /// Trial patch-and-check rounds before the publishing edit (at least 1).
    #[serde(default)]
    pub recheck_rounds: Option<u32>,
    /// Feature names declared as openings for this request (features of kind "opening" are
    /// openings already). A window never contains an opening face.
    #[serde(default)]
    pub openings: Vec<String>,
    /// Protected features or openings a window may border: their faces are left out of the
    /// window and pinned instead of refusing.
    #[serde(default)]
    pub allow_near: Vec<String>,
    #[serde(default)]
    pub strategy: Strategy,
    #[serde(default)]
    pub accept: Accept,
    #[serde(default)]
    pub patch: PatchShape,
    #[serde(default)]
    pub budget: Option<AdapterBudget>,
    #[serde(default)]
    pub propose: bool,
    /// Return the located windows without editing.
    #[serde(default)]
    pub plan_only: bool,
    /// Explicit overrides of the profile's [check] limits for the planning check and the
    /// edit's recheck. A check that stops early refuses; it never counts as clear.
    #[serde(default)]
    pub check_limits: Option<RepairCheckLimits>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairCheckLimits {
    #[serde(default)]
    pub max_elapsed_ms: Option<u64>,
    #[serde(default)]
    pub intersection_max_elapsed_ms: Option<u64>,
    #[serde(default)]
    pub max_candidate_tests: Option<u64>,
    #[serde(default)]
    pub max_node_visits: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProfileDefaults {
    halo_rings: u32,
    context_rings: u32,
    max_edge_length_mm: f64,
    max_deviation_mm: f64,
    include_inconclusive: bool,
    max_extra_rings: u32,
    recheck_rounds: u32,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProfileBounds {
    max_findings: usize,
    max_windows: usize,
    max_window_faces: usize,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProfileCheck {
    max_elapsed_ms: u64,
    max_bytes: u64,
    intersection_max_elapsed_ms: u64,
    intersection_max_bytes: u64,
    max_candidate_tests: u64,
    max_node_visits: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProfileEdit {
    max_bytes: u64,
    max_work_steps: u64,
    max_elapsed_ms: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    schema: String,
    defaults: ProfileDefaults,
    bounds: ProfileBounds,
    check: ProfileCheck,
    edit: ProfileEdit,
    guidance: ProfileGuidance,
}
/// What a refusal tells the agent: nearest protected features and the tolerance a window needs.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProfileGuidance {
    /// Protected features within this distance of a window are reported with their distance.
    nearest_search_mm: f64,
    /// A window closer than this to a protected feature: raising max_deviation_mm there needs
    /// the user's agreement (the patch may differ from the old surface right next to it).
    near_protected_mm: f64,
    /// Above this, a larger max_deviation_mm is not a reasonable repair tolerance.
    max_reasonable_deviation_mm: f64,
    /// A suggested max_deviation_mm is the required value rounded up to this step.
    deviation_step_mm: f64,
}

fn failure(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "Nothing was changed. Read the located findings and windows, adjust the request, and retry with a new request_id.".into();
    e
}

fn load_profile() -> ModelResult<Profile> {
    let root = crate::repository::root().map_err(|e| {
        let mut error = failure("environment_unavailable", "root", e.message, 3);
        error.hint = "Set THREEDP_ROOT to the checkout.".into();
        error
    })?;
    let path = root.join(PROFILE);
    let text = fs::read_to_string(&path).map_err(|e| {
        failure(
            "environment_unavailable",
            "profile",
            format!("Repair profile {} is unreadable: {e}", path.display()),
            3,
        )
    })?;
    let profile: Profile = toml::from_str(&text).map_err(|e| {
        failure(
            "environment_unavailable",
            "profile",
            format!("Repair profile {} is invalid: {e}", path.display()),
            3,
        )
    })?;
    if profile.schema != PROFILE_SCHEMA {
        return Err(failure(
            "environment_unavailable",
            "profile",
            format!("{} declares schema {:?}, not {PROFILE_SCHEMA}", path.display(), profile.schema),
            3,
        ));
    }
    Ok(profile)
}

/// Effective parameters, each with its origin.
#[derive(Clone, Debug, Serialize)]
struct Effective {
    classes: Vec<DefectClass>,
    halo_rings: u32,
    context_rings: u32,
    max_edge_length_mm: f64,
    max_deviation_mm: f64,
    max_extra_rings: u32,
    recheck_rounds: u32,
    target_edge_mm: Option<f64>,
    shape: Option<String>,
    origins: BTreeMap<&'static str, &'static str>,
}

fn effective(request: &RepairRequest, profile: &Profile) -> ModelResult<Effective> {
    let mut origins = BTreeMap::new();
    let mut pick = |key: &'static str, given: bool| {
        origins.insert(key, if given { "request" } else { "profile" });
    };
    pick("classes", request.classes.is_some());
    pick("halo_rings", request.halo_rings.is_some());
    pick("context_rings", request.context_rings.is_some());
    pick("max_edge_length_mm", request.max_edge_length_mm.is_some());
    pick("max_deviation_mm", request.max_deviation_mm.is_some());
    pick("max_extra_rings", request.max_extra_rings.is_some());
    pick("recheck_rounds", request.recheck_rounds.is_some());
    let d = &profile.defaults;
    let classes = match &request.classes {
        Some(c) => {
            let set: BTreeSet<_> = c.iter().copied().collect();
            if set.is_empty() || set.len() != c.len() {
                return Err(failure("repair_invalid", "classes", "classes must be nonempty and unique", 2));
            }
            set.into_iter().collect()
        }
        None => DefectClass::ALL
            .iter()
            .copied()
            .filter(|c| *c != DefectClass::Contacts || d.include_inconclusive)
            .collect(),
    };
    let e = Effective {
        classes,
        halo_rings: request.halo_rings.unwrap_or(d.halo_rings),
        context_rings: request.context_rings.unwrap_or(d.context_rings),
        max_edge_length_mm: request.max_edge_length_mm.unwrap_or(d.max_edge_length_mm),
        max_deviation_mm: request.max_deviation_mm.unwrap_or(d.max_deviation_mm),
        max_extra_rings: request.max_extra_rings.unwrap_or(d.max_extra_rings),
        recheck_rounds: request.recheck_rounds.unwrap_or(d.recheck_rounds),
        target_edge_mm: request.patch.target_edge_mm,
        shape: request.patch.shape.clone(),
        origins,
    };
    let positive = |v: f64| v.is_finite() && v > 0.0;
    if !positive(e.max_edge_length_mm) || !positive(e.max_deviation_mm) {
        return Err(failure(
            "repair_invalid",
            "max_edge_length_mm",
            "max_edge_length_mm and max_deviation_mm must be finite and positive",
            2,
        ));
    }
    if e.target_edge_mm.is_some_and(|t| !positive(t) || t > e.max_edge_length_mm) {
        return Err(failure(
            "repair_invalid",
            "patch.target_edge_mm",
            "target_edge_mm must be positive and no longer than max_edge_length_mm",
            2,
        ));
    }
    if !(1..=8).contains(&e.recheck_rounds) {
        return Err(failure("repair_invalid", "recheck_rounds", "recheck_rounds must be 1..=8", 2));
    }
    if e.halo_rings > 16 || e.context_rings > 8 || e.max_extra_rings > 8 {
        return Err(failure(
            "repair_invalid",
            "halo_rings",
            "halo_rings <= 16, context_rings <= 8 and max_extra_rings <= 8",
            2,
        ));
    }
    if request
        .patch
        .shape
        .as_deref()
        .is_some_and(|s| s != "quadric" && s != "membrane")
    {
        return Err(failure("repair_invalid", "patch.shape", "shape is \"quadric\" or \"membrane\"", 2));
    }
    Ok(e)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 56
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn check_options(profile: &Profile, max_findings: usize) -> CheckOptions {
    let c = &profile.check;
    let spatial = SpatialLimits {
        max_bytes: c.intersection_max_bytes,
        max_candidate_tests: c.max_candidate_tests,
        max_node_visits: c.max_node_visits,
        max_elapsed_ms: c.intersection_max_elapsed_ms,
        ..SpatialLimits::default()
    };
    CheckOptions {
        scope: ShellScope::World,
        limits: CheckLimits {
            max_examples: max_findings,
            max_bytes: c.max_bytes,
            max_elapsed_ms: c.max_elapsed_ms,
            ..CheckLimits::default()
        },
        intersections: Some(IntersectionOptions {
            limits: spatial,
            scope: IntersectionScope::AllObjects,
            max_examples: max_findings,
            ..IntersectionOptions::default()
        }),
    }
}

fn section_summary(report: &CheckReport) -> Value {
    json!({"verdict":report.verdict,"all_clear":report.all_clear,
        "sections":report.checks.iter().map(|s| json!({"check":s.check,"status":s.status,
            "findings":s.findings,"inconclusive":s.inconclusive,"covered":s.covered,"total":s.total,
            "reason":s.reason})).collect::<Vec<_>>()})
}

fn coverage_complete(section: &CheckSection) -> bool {
    section.covered >= section.total
        && !section
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("stopped") || r.contains("skipped"))
}

/// One located defect that seeds a window.
#[derive(Clone, Debug, Serialize)]
struct Located {
    class: DefectClass,
    kind: String,
    faces: Vec<usize>,
    location_mm: Option<[f64; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bbox_mm: Option<[[f64; 3]; 2]>,
}

fn class_of(check: CheckName, inconclusive: bool) -> Option<DefectClass> {
    Some(match (check, inconclusive) {
        (CheckName::Intersections, false) => DefectClass::Intersections,
        (CheckName::Intersections, true) => DefectClass::Contacts,
        (CheckName::DegenerateFaces, false) => DefectClass::DegenerateFaces,
        (CheckName::DuplicateFaces, false) => DefectClass::DuplicateFaces,
        (CheckName::BoundaryEdges, false) => DefectClass::BoundaryEdges,
        (CheckName::NonmanifoldEdges, false) => DefectClass::NonmanifoldEdges,
        (CheckName::NonmanifoldVertices, false) => DefectClass::NonmanifoldVertices,
        _ => return None,
    })
}

// ------------------------------------------------------------------ windows

/// Exact-position vertex classes and class -> faces incidence for one mesh.
struct Incidence {
    corner_class: Vec<[u32; 3]>,
    /// Mesh-local position of each exact-position class.
    class_pos: Vec<[f64; 3]>,
    offsets: Vec<u32>,
    faces: Vec<u32>,
}

impl Incidence {
    fn build(positions: &[[f64; 3]], triangles: &[[u32; 3]]) -> Self {
        let key = |p: [f64; 3]| p.map(|v| (v + 0.0).to_bits());
        let mut class: HashMap<[u64; 3], u32> = HashMap::with_capacity(positions.len());
        let mut vertex_class = vec![0u32; positions.len()];
        let mut class_pos = Vec::new();
        for (i, p) in positions.iter().enumerate() {
            let next = class.len() as u32;
            vertex_class[i] = *class.entry(key(*p)).or_insert_with(|| {
                class_pos.push(*p);
                next
            });
        }
        let n = class.len();
        drop(class);
        let corner_class: Vec<[u32; 3]> = triangles
            .iter()
            .map(|t| t.map(|v| vertex_class[v as usize]))
            .collect();
        let mut counts = vec![0u32; n + 1];
        for t in &corner_class {
            for &c in t {
                counts[c as usize + 1] += 1;
            }
        }
        for i in 0..n {
            counts[i + 1] += counts[i];
        }
        let mut fill = counts.clone();
        let mut faces = vec![0u32; corner_class.len() * 3];
        for (f, t) in corner_class.iter().enumerate() {
            for &c in t {
                faces[fill[c as usize] as usize] = f as u32;
                fill[c as usize] += 1;
            }
        }
        Self {
            corner_class,
            class_pos,
            offsets: counts,
            faces,
        }
    }
    fn faces_at(&self, class: u32) -> &[u32] {
        &self.faces[self.offsets[class as usize] as usize..self.offsets[class as usize + 1] as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Blocked {
    Free,
    /// Index into the named blocking list.
    Feature(usize),
}

struct Blocking {
    names: Vec<(String, &'static str, bool)>, // (name, "protected"|"opening", allowed)
    face: HashMap<u32, usize>,
}

impl Blocking {
    fn at(&self, f: u32) -> Blocked {
        self.face.get(&f).map_or(Blocked::Free, |&i| Blocked::Feature(i))
    }
}

/// The hole seam a script would patch: edges of window faces that a non-window face also uses,
/// or open edges joining two vertices touched by non-window faces. Returns (components,
/// odd-degree vertices, seam edges). A window is patchable when its seam is one connected
/// component with even degree everywhere: one loop, or loops that touch at pinch vertices
/// (where the window meets itself). Two separate components mean a ring-shaped window.
fn seam_shape(inc: &Incidence, window: &HashSet<u32>) -> (usize, usize, usize) {
    let (loops, irregular, seam) = seam_edges(inc, window);
    (loops, irregular, seam.len())
}

/// Whether the seam, projected onto the best-fit plane of its vertices, has no two
/// non-adjacent edges crossing: the script can then fill it as a height field over that plane.
fn seam_planar(inc: &Incidence, window: &HashSet<u32>) -> bool {
    let (_, _, seam) = seam_edges(inc, window);
    let verts: Vec<u32> = seam.iter().flat_map(|&(a, b)| [a, b]).collect::<BTreeSet<_>>().into_iter().collect();
    if verts.len() < 3 {
        return false;
    }
    let pts: Vec<[f64; 3]> = verts.iter().map(|&v| inc.class_pos[v as usize]).collect();
    let n = pts.len() as f64;
    let c = [0, 1, 2].map(|k| pts.iter().map(|p| p[k]).sum::<f64>() / n);
    // Normal: eigenvector of the smallest eigenvalue of the covariance, by power iteration on
    // the shifted matrix (trace * I - C).
    let mut cov = [[0.0f64; 3]; 3];
    for p in &pts {
        let d = [p[0] - c[0], p[1] - c[1], p[2] - c[2]];
        for i in 0..3 {
            for j in 0..3 {
                cov[i][j] += d[i] * d[j];
            }
        }
    }
    let trace = cov[0][0] + cov[1][1] + cov[2][2];
    let mut v = [0.577, 0.577, 0.577];
    for _ in 0..200 {
        let w: [f64; 3] = std::array::from_fn(|i| {
            (0..3).map(|j| (if i == j { trace } else { 0.0 } - cov[i][j]) * v[j]).sum()
        });
        let l = (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt();
        if !(l > 0.0) {
            return false;
        }
        v = w.map(|x| x / l);
    }
    let helper = if v[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    let cross = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let u = cross(v, helper);
    let w = cross(v, u);
    let project = |cls: u32| {
        let p = inc.class_pos[cls as usize];
        let d = [p[0] - c[0], p[1] - c[1], p[2] - c[2]];
        [d[0] * u[0] + d[1] * u[1] + d[2] * u[2], d[0] * w[0] + d[1] * w[1] + d[2] * w[2]]
    };
    let orient = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    let segs: Vec<(u32, u32, [f64; 2], [f64; 2])> = seam.iter().map(|&(a, b)| (a, b, project(a), project(b))).collect();
    for i in 0..segs.len() {
        for j in i + 1..segs.len() {
            let (a, b, p, q) = segs[i];
            let (c2, d, r, t) = segs[j];
            if a == c2 || a == d || b == c2 || b == d {
                continue;
            }
            let (d1, d2) = (orient(p, q, r), orient(p, q, t));
            let (d3, d4) = (orient(r, t, p), orient(r, t, q));
            if d1 * d2 < 0.0 && d3 * d4 < 0.0 {
                return false;
            }
        }
    }
    true
}

/// (seam components, odd-degree vertices, seam edges as class pairs).
fn seam_edges(inc: &Incidence, window: &HashSet<u32>) -> (usize, usize, Vec<(u32, u32)>) {
    let mut pinned: HashSet<u32> = HashSet::new();
    let mut uses: HashMap<(u32, u32), (u32, bool)> = HashMap::new();
    for &f in window {
        let t = inc.corner_class[f as usize];
        for &c in &t {
            if inc.faces_at(c).iter().any(|g| !window.contains(g)) {
                pinned.insert(c);
            }
        }
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            let key = (a.min(b), a.max(b));
            let entry = uses.entry(key).or_insert((0, false));
            entry.0 += 1;
        }
    }
    for (&(a, b), entry) in uses.iter_mut() {
        entry.1 = inc.faces_at(a).iter().any(|&g| {
            !window.contains(&g) && inc.corner_class[g as usize].contains(&b)
        });
    }
    let seam: Vec<(u32, u32)> = uses
        .iter()
        .filter(|(edge, entry)| {
            let ((a, b), (n, outside)) = (**edge, **entry);
            outside || (n == 1 && pinned.contains(&a) && pinned.contains(&b))
        })
        .map(|(&e, _)| e)
        .collect();
    let mut degree: HashMap<u32, u32> = HashMap::new();
    let mut parent: HashMap<u32, u32> = HashMap::new();
    fn root(parent: &mut HashMap<u32, u32>, x: u32) -> u32 {
        let mut r = x;
        while let Some(&p) = parent.get(&r) {
            if p == r {
                break;
            }
            r = p;
        }
        parent.insert(x, r);
        r
    }
    for &(a, b) in &seam {
        *degree.entry(a).or_insert(0) += 1;
        *degree.entry(b).or_insert(0) += 1;
        parent.entry(a).or_insert(a);
        parent.entry(b).or_insert(b);
        let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
        if ra != rb {
            parent.insert(ra.max(rb), ra.min(rb));
        }
    }
    let irregular = degree.values().filter(|&&d| d % 2 == 1).count();
    let vertices: Vec<u32> = parent.keys().copied().collect();
    let loops = vertices
        .into_iter()
        .map(|v| root(&mut parent, v))
        .collect::<HashSet<_>>()
        .len();
    (loops, irregular, seam)
}

/// Grow `set` by one ring of faces sharing a corner class. Blocked faces are never added; the
/// first blocked face met is returned with its feature unless that feature is allowed.
fn grow_ring(
    inc: &Incidence,
    set: &mut HashSet<u32>,
    blocking: &Blocking,
    met: &mut BTreeMap<usize, u32>,
) {
    let mut next = Vec::new();
    for &f in set.iter() {
        for &c in &inc.corner_class[f as usize] {
            for &g in inc.faces_at(c) {
                if set.contains(&g) {
                    continue;
                }
                match blocking.at(g) {
                    Blocked::Free => next.push(g),
                    Blocked::Feature(i) => {
                        met.entry(i).or_insert(g);
                    }
                }
            }
        }
    }
    set.extend(next);
}

/// Split a window into its edge-connected parts. Two sheets that only touch at a vertex (a
/// contact) are separate parts, each with its own seam; a ring is still one part.
fn edge_parts(inc: &Incidence, members: &[u32]) -> Vec<HashSet<u32>> {
    let mut first: HashMap<(u32, u32), u32> = HashMap::new();
    let mut parent: HashMap<u32, u32> = members.iter().map(|&f| (f, f)).collect();
    fn root(parent: &mut HashMap<u32, u32>, x: u32) -> u32 {
        let mut r = x;
        while parent[&r] != r {
            r = parent[&r];
        }
        parent.insert(x, r);
        r
    }
    for &f in members {
        let t = inc.corner_class[f as usize];
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            match first.get(&(a.min(b), a.max(b))) {
                Some(&g) => {
                    let (rf, rg) = (root(&mut parent, f), root(&mut parent, g));
                    if rf != rg {
                        parent.insert(rf.max(rg), rf.min(rg));
                    }
                }
                None => {
                    first.insert((a.min(b), a.max(b)), f);
                }
            }
        }
    }
    let mut parts: HashMap<u32, HashSet<u32>> = HashMap::new();
    for &f in members {
        let r = root(&mut parent, f);
        parts.entry(r).or_default().insert(f);
    }
    let mut out: Vec<HashSet<u32>> = parts.into_values().collect();
    out.sort_by_key(|p| p.iter().min().copied());
    out
}

/// (seam components, odd-degree seam vertices, seam edges) summed over the window's
/// edge-connected parts; a part is patchable when it has exactly one seam component and no
/// odd-degree vertex. Returns whether every part is patchable.
fn window_shape(inc: &Incidence, members: &[u32]) -> (bool, usize, usize, usize) {
    let (mut ok, mut loops, mut odd, mut edges) = (true, 0, 0, 0);
    for part in edge_parts(inc, members) {
        let (l, i, e) = seam_shape(inc, &part);
        ok &= l == 1 && i == 0;
        loops += l;
        odd += i;
        edges += e;
    }
    (ok, loops, odd, edges)
}

/// Whether every edge-connected part's seam projects without crossings onto its best-fit plane.
fn window_planar(inc: &Incidence, members: &[u32]) -> bool {
    edge_parts(inc, members).iter().all(|part| seam_planar(inc, part))
}

/// Absorb every outside face that shares two or more edges with the window (a fin or notch the
/// seam would wrap around), until none is left. Such a face would otherwise sit inside the hole's
/// outline, and a patch over it would duplicate it. Blocked faces are reported, never absorbed.
fn absorb_notches(
    inc: &Incidence,
    set: &mut HashSet<u32>,
    blocking: &Blocking,
    met: &mut BTreeMap<usize, u32>,
) {
    loop {
        let mut count: HashMap<u32, u32> = HashMap::new();
        for &f in set.iter() {
            let t = inc.corner_class[f as usize];
            for k in 0..3 {
                let (a, b) = (t[k], t[(k + 1) % 3]);
                for &g in inc.faces_at(a) {
                    if g != f && !set.contains(&g) && inc.corner_class[g as usize].contains(&b) {
                        *count.entry(g).or_insert(0) += 1;
                    }
                }
            }
        }
        let mut added = false;
        for (g, n) in count {
            if n < 2 {
                continue;
            }
            match blocking.at(g) {
                Blocked::Free => {
                    set.insert(g);
                    added = true;
                }
                Blocked::Feature(i) => {
                    met.entry(i).or_insert(g);
                }
            }
        }
        if !added {
            return;
        }
    }
}

fn components(inc: &Incidence, set: &HashSet<u32>) -> Vec<Vec<u32>> {
    let mut seen: HashSet<u32> = HashSet::new();
    let mut out = Vec::new();
    let mut ordered: Vec<u32> = set.iter().copied().collect();
    ordered.sort_unstable();
    for &start in &ordered {
        if !seen.insert(start) {
            continue;
        }
        let mut stack = vec![start];
        let mut comp = Vec::new();
        while let Some(f) = stack.pop() {
            comp.push(f);
            for &c in &inc.corner_class[f as usize] {
                for &g in inc.faces_at(c) {
                    if set.contains(&g) && seen.insert(g) {
                        stack.push(g);
                    }
                }
            }
        }
        comp.sort_unstable();
        out.push(comp);
    }
    out
}

struct Trial {
    all_clear: bool,
    findings: u64,
    /// Unchanged parent faces in findings with the candidate.
    partners: BTreeSet<usize>,
    /// Windows whose patch faces appear in findings.
    widened: BTreeSet<usize>,
    /// Findings that are not exactly a parent finding on unchanged faces.
    unexplained: u64,
    remaining: Vec<Value>,
    summary: Value,
}

#[derive(Clone, Debug, Serialize)]
struct Window {
    window: usize,
    faces: usize,
    defect_faces: usize,
    extra_rings: u32,
    seam_edges: usize,
    /// Edge-connected parts (sheets that only touch at a vertex are separate parts).
    parts: usize,
    centroid_mm: [f64; 3],
    bbox_mm: [[f64; 3]; 2],
    findings: Vec<Located>,
    /// Protected features and openings within the guidance search radius, nearest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    near_protected: Vec<Value>,
    #[serde(skip)]
    members: Vec<u32>,
}

#[derive(Clone)]
struct Plan {
    windows: Vec<Window>,
    located: Vec<Located>,
    allowed_near: Vec<String>,
}

fn refusal(code: &str, exit: i32, message: String, hint: &str) -> Value {
    json!({"code":code,"exit":exit,"message":message,"hint":hint})
}

/// Every located finding that touches a protected feature or an opening, clustered into
/// defects: findings on the same feature whose faces share an exact-position vertex are one
/// defect. Each defect is located in the head's world frame (`current_frame_mm`).
fn defects_on_blocked(
    inc: &Incidence,
    mesh: &super::mesh::Mesh,
    world: &dyn Fn([f64; 3]) -> [f64; 3],
    located: &[Located],
    blocking: &Blocking,
) -> Vec<Value> {
    let items: Vec<(usize, usize)> = located
        .iter()
        .enumerate()
        .filter_map(|(k, l)| {
            l.faces
                .iter()
                .find_map(|&f| match blocking.at(f as u32) {
                    Blocked::Feature(i) => Some(i),
                    Blocked::Free => None,
                })
                .map(|i| (k, i))
        })
        .collect();
    let mut parent: Vec<usize> = (0..items.len()).collect();
    fn root(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let mut by_class: HashMap<(usize, u32), usize> = HashMap::new();
    for (j, &(k, i)) in items.iter().enumerate() {
        for &f in &located[k].faces {
            for &c in &inc.corner_class[f] {
                match by_class.entry((i, c)) {
                    std::collections::hash_map::Entry::Occupied(e) => {
                        let (a, b) = (root(&mut parent, j), root(&mut parent, *e.get()));
                        if a != b {
                            parent[a.max(b)] = a.min(b);
                        }
                    }
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(j);
                    }
                }
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for j in 0..items.len() {
        let r = root(&mut parent, j);
        groups.entry(r).or_default().push(j);
    }
    let corners = |f: usize| mesh.triangles[f].map(|v| world(mesh.positions[v as usize]));
    groups
        .values()
        .map(|members| {
            let i = items[members[0]].1;
            let (name, what, _) = &blocking.names[i];
            let mut faces: BTreeSet<usize> = BTreeSet::new();
            let mut kinds: BTreeSet<String> = BTreeSet::new();
            let mut points: Vec<[f64; 3]> = Vec::new();
            let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
            for &j in members {
                let l = &located[items[j].0];
                kinds.insert(l.kind.clone());
                faces.extend(l.faces.iter().copied());
                let p = l.location_mm.unwrap_or_else(|| {
                    let t = corners(l.faces[0]);
                    [0, 1, 2].map(|k| (t[0][k] + t[1][k] + t[2][k]) / 3.0)
                });
                points.push(p);
                for &f in &l.faces {
                    for c in corners(f) {
                        for k in 0..3 {
                            lo[k] = lo[k].min(c[k]);
                            hi[k] = hi[k].max(c[k]);
                        }
                    }
                }
            }
            let n = points.len() as f64;
            let centre = [0, 1, 2].map(|k| round6(points.iter().map(|p| p[k]).sum::<f64>() / n));
            let on_feature: Vec<usize> = faces
                .iter()
                .copied()
                .filter(|&f| blocking.at(f as u32) == Blocked::Feature(i))
                .collect();
            json!({"feature":name,"what":what,"findings":members.len(),"kinds":kinds,
                "faces":faces,"faces_on_feature":on_feature,"current_frame_mm":centre,
                "bbox_mm":[lo.map(round6),hi.map(round6)],
                "points_mm":points.iter().take(8).map(|p| p.map(round6)).collect::<Vec<_>>()})
        })
        .collect()
}

fn round6(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

/// The same point on face `face` of another revision with identical topology: the per-face
/// affine map (two edges plus a length-scaled normal) carries the point exactly under any
/// similarity and onto the corresponding face under any topology-preserving edit.
fn map_point_between_faces(p: [f64; 3], from: [[f64; 3]; 3], to: [[f64; 3]; 3]) -> Option<[f64; 3]> {
    let sub = |a: [f64; 3], b: [f64; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let cross = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let frame = |t: [[f64; 3]; 3]| -> Option<[[f64; 3]; 3]> {
        let e1 = sub(t[1], t[0]);
        let e2 = sub(t[2], t[0]);
        let n = cross(e1, e2);
        let len = dot(n, n).sqrt();
        if !(len > 0.0) {
            return None;
        }
        let scale = len.sqrt() / len;
        Some([e1, e2, n.map(|c| c * scale)])
    };
    let [a, b, c] = frame(from)?;
    let det = dot(a, cross(b, c));
    if !(det.abs() > 0.0) {
        return None;
    }
    let d = sub(p, from[0]);
    let u = dot(d, cross(b, c)) / det;
    let v = dot(a, cross(d, c)) / det;
    let w = dot(a, cross(b, d)) / det;
    let [a2, b2, c2] = frame(to)?;
    Some([0, 1, 2].map(|k| to[0][k] + u * a2[k] + v * b2[k] + w * c2[k]))
}

/// Distances from a window (its vertices, world) to every blocking feature on the object
/// within `radius_mm`, nearest first.
fn near_blocked(
    mesh: &super::mesh::Mesh,
    world: &dyn Fn([f64; 3]) -> [f64; 3],
    members: &[u32],
    blocked_faces: &[(String, &'static str, Vec<u32>)],
    radius_mm: f64,
) -> Vec<Value> {
    let mut points: Vec<[f64; 3]> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for &f in members {
        for &v in &mesh.triangles[f as usize] {
            if seen.insert(v) {
                let p = world(mesh.positions[v as usize]);
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k] - radius_mm);
                    hi[k] = hi[k].max(p[k] + radius_mm);
                }
                points.push(p);
            }
        }
    }
    let member_set: HashSet<u32> = members.iter().copied().collect();
    let mut out: Vec<(f64, Value)> = Vec::new();
    for (name, what, faces) in blocked_faces {
        let mut best = f64::INFINITY;
        for &f in faces {
            if member_set.contains(&f) {
                continue;
            }
            let t = mesh.triangles[f as usize].map(|v| world(mesh.positions[v as usize]));
            if (0..3).any(|k| t.iter().all(|c| c[k] < lo[k]) || t.iter().all(|c| c[k] > hi[k])) {
                continue;
            }
            for p in &points {
                best = best.min(super::adapters::patch_verify::point_triangle_distance(*p, &t));
            }
        }
        if best <= radius_mm {
            out.push((best, json!({"feature":name,"what":what,"distance_mm":round6(best)})));
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.into_iter().map(|(_, v)| v).collect()
}

#[allow(clippy::too_many_arguments)]
fn plan_windows(
    parent: &ModelAsset,
    located: Vec<Located>,
    object: usize,
    blocking: &Blocking,
    eff: &Effective,
    bounds: &ProfileBounds,
) -> Result<Plan, Value> {
    let mesh = &parent.meshes[parent.objects[object].mesh];
    let transform = parent.objects[object].transform;
    let world = |p: [f64; 3]| super::adapters::blender::apply(&transform, p);
    let centroid = |mesh: &super::mesh::Mesh, f: u32| world(centroid(mesh, f));
    let inc = Incidence::build(&mesh.positions, &mesh.triangles);
    let mut seeds: HashSet<u32> = HashSet::new();
    for l in &located {
        for &f in &l.faces {
            seeds.insert(f as u32);
        }
    }
    let on_blocked = defects_on_blocked(&inc, mesh, &world, &located, blocking);
    if !on_blocked.is_empty() {
        let protected = on_blocked.iter().any(|d| d["what"] == "protected");
        let findings: u64 = on_blocked.iter().map(|d| d["findings"].as_u64().unwrap_or(0)).sum();
        let listed: Vec<String> = on_blocked
            .iter()
            .map(|d| {
                format!(
                    "{} feature {} near {} ({} findings, {} faces on the feature)",
                    d["what"].as_str().unwrap_or("?"),
                    d["feature"],
                    d["current_frame_mm"],
                    d["findings"],
                    d["faces_on_feature"].as_array().map_or(0, |a| a.len())
                )
            })
            .collect();
        let mut r = refusal(
            if protected { "repair_defect_on_protected" } else { "repair_defect_on_opening" },
            1,
            format!(
                "{} located defects ({findings} findings) lie on protected features or openings; the repair never changes a protected feature or an opening: {}",
                on_blocked.len(),
                listed.join("; ")
            ),
            "Every offending defect is listed in located[] with its feature, its location in the head's frame (current_frame_mm) and in the frame its feature selection was made in (selection_frame_mm). Revise the feature to leave those neighbourhoods out (a difference query with a feature binding), with the user's agreement, or repair it some other way; an opening is never patched.",
        );
        r["located"] = json!(on_blocked);
        return Err(r);
    }
    let mut window: HashSet<u32> = seeds.clone();
    let mut met: BTreeMap<usize, u32> = BTreeMap::new();
    for _ in 0..eff.halo_rings {
        grow_ring(&inc, &mut window, blocking, &mut met);
    }
    absorb_notches(&inc, &mut window, blocking, &mut met);
    // Disk test per component; a pinched or ring-shaped window grows (never into blocked faces).
    let mut extra = 0u32;
    let mut extra_of: HashMap<u32, u32> = HashMap::new();
    let comps = loop {
        let comps = components(&inc, &window);
        let bad: Vec<&Vec<u32>> = comps
            .iter()
            .filter(|c| !window_shape(&inc, c).0 || !window_planar(&inc, c))
            .collect();
        if bad.is_empty() || extra >= eff.max_extra_rings {
            break comps;
        }
        extra += 1;
        let mut grown: HashSet<u32> = HashSet::new();
        let mut progressed = false;
        for c in bad {
            let disk = window_shape(&inc, c).0;
            let mut set: HashSet<u32> = c.iter().copied().collect();
            let mut seen = BTreeMap::new();
            grow_ring(&inc, &mut set, blocking, &mut seen);
            absorb_notches(&inc, &mut set, blocking, &mut seen);
            // A disk that is only non-planar grows only while it stays a disk (thin features
            // turn a grown window into a band); a window that is not a disk must grow.
            let members: Vec<u32> = set.iter().copied().collect();
            if disk && !window_shape(&inc, &members).0 {
                continue;
            }
            progressed = true;
            for (i, f) in seen {
                met.entry(i).or_insert(f);
            }
            for &f in &set {
                extra_of.entry(f).or_insert(extra);
            }
            grown.extend(set);
        }
        window.extend(grown);
        if !progressed {
            break components(&inc, &window);
        }
    };
    let blocked_met: Vec<(usize, u32)> = met
        .iter()
        .filter(|(i, _)| !blocking.names[**i].2)
        .map(|(&i, &f)| (i, f))
        .collect();
    if let Some(&(i, f)) = blocked_met.first() {
        let (name, what, _) = &blocking.names[i];
        let c = centroid(mesh, f);
        return Err(refusal(
            if *what == "opening" { "repair_window_opening" } else { "repair_window_protected" },
            1,
            format!(
                "A repair window reaches {what} feature {name:?} at face {f} near {c:?}; the repair refuses rather than change or patch it. {} blocked features met in total.",
                blocked_met.len()
            ),
            "Lower halo_rings, or name the feature in allow_near to keep its faces pinned and repair around them.",
        ));
    }
    if comps.len() > bounds.max_windows {
        return Err(refusal(
            "repair_too_many_windows",
            1,
            format!("{} repair windows exceed the profile bound {}", comps.len(), bounds.max_windows),
            "Repair a subset of classes per request, or raise bounds.max_windows deliberately.",
        ));
    }
    let mut windows = Vec::new();
    let mut not_disk: Vec<String> = Vec::new();
    for (w, members) in comps.into_iter().enumerate() {
        let set: HashSet<u32> = members.iter().copied().collect();
        let parts = edge_parts(&inc, &members).len();
        let (patchable, loops, irregular, seam_edges) = window_shape(&inc, &members);
        let (mut lo, mut hi, mut sum) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3], [0.0; 3]);
        for &f in &members {
            let c = centroid(mesh, f);
            for k in 0..3 {
                sum[k] += c[k];
                for &v in &mesh.triangles[f as usize] {
                    let p = world(mesh.positions[v as usize]);
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
        let centroid_mm = sum.map(|v| v / members.len() as f64);
        if !patchable {
            not_disk.push(format!(
                "window {w} near {centroid_mm:?} ({} faces, {parts} edge-connected parts): {loops} seam components, {irregular} odd-degree seam vertices",
                members.len()
            ));
            continue;
        }
        if members.len() > bounds.max_window_faces {
            return Err(refusal(
                "repair_window_too_large",
                1,
                format!("Window {w} near {centroid_mm:?} has {} faces, above bounds.max_window_faces {}", members.len(), bounds.max_window_faces),
                "Lower halo_rings; a large window replaces detail with a membrane.",
            ));
        }
        let findings: Vec<Located> = located
            .iter()
            .filter(|l| l.faces.iter().any(|&f| set.contains(&(f as u32))))
            .cloned()
            .collect();
        windows.push(Window {
            window: w,
            faces: members.len(),
            defect_faces: members.iter().filter(|f| seeds.contains(f)).count(),
            extra_rings: members.iter().filter_map(|f| extra_of.get(f)).copied().max().unwrap_or(0),
            seam_edges,
            parts,
            centroid_mm,
            bbox_mm: [lo, hi],
            findings,
            near_protected: Vec::new(),
            members,
        });
    }
    if !not_disk.is_empty() {
        return Err(refusal(
            "repair_window_not_disk",
            1,
            format!(
                "{} of {} windows are not patchable disks after {} extra rings (a patch needs one connected seam of loops): {}",
                not_disk.len(),
                windows.len() + not_disk.len(),
                eff.max_extra_rings,
                not_disk.iter().take(8).cloned().collect::<Vec<_>>().join("; ")
            ),
            "A window with no seam is a whole closed component (remove it with remove_components); a ring-shaped window encloses something it must not patch. Change halo_rings or max_extra_rings, or repair that region explicitly.",
        ));
    }
    let allowed_near = met
        .keys()
        .filter(|i| blocking.names[**i].2)
        .map(|i| blocking.names[*i].0.clone())
        .collect();
    Ok(Plan {
        windows,
        located,
        allowed_near,
    })
}

fn centroid(mesh: &super::mesh::Mesh, f: u32) -> [f64; 3] {
    let t = mesh.triangles[f as usize].map(|v| mesh.positions[v as usize]);
    [0, 1, 2].map(|k| (t[0][k] + t[1][k] + t[2][k]) / 3.0)
}

// ------------------------------------------------------------------ helpers

fn save_window_selection(
    document: &Path,
    parent: &ModelAsset,
    binding: &ModelBinding,
    faces: Vec<FaceRef>,
    purpose: &str,
    request_id: &str,
) -> ModelResult<SelectionRef> {
    let set = FaceSet::from_faces(parent, faces)?;
    let provenance = json!({"kind":"model_repair","purpose":purpose,"request_id":request_id});
    let report = select::report(parent, &set, &provenance, &SelectOptions::default())?;
    select_store::save_selection(
        document,
        binding,
        &set,
        QueryProvenance {
            request: provenance,
            query_sha256: report.query_sha256.clone(),
            bound_selections: Vec::new(),
        },
        &report,
        None,
        &SelectionStoreLimits::default(),
    )
}

fn edit_request(
    request: &RepairRequest,
    id: &str,
    binding: &ModelBinding,
    selection: SelectionRef,
    edit: Operation,
    profile: &Profile,
    tolerate: Vec<ToleratedFinding>,
) -> EditRequest {
    // A tolerated partial repair must see every remaining finding to judge it.
    let examples = if tolerate.is_empty() { 16 } else { profile.bounds.max_findings };
    let checks = check_options(profile, examples);
    EditRequest {
        schema: EDIT_SCHEMA.into(),
        request_id: id.into(),
        expected_parent: binding.clone(),
        operations: vec![NamedOperation {
            id: "repair".into(),
            selection: EditSelection::Stored { selection },
            edit,
        }],
        protect: Vec::new(),
        propose: request.propose,
        limits: EditLimits {
            max_bytes: profile.edit.max_bytes,
            max_work_steps: profile.edit.max_work_steps,
            max_elapsed_ms: profile.edit.max_elapsed_ms,
            max_examples: examples.min(256),
            ..EditLimits::default()
        },
        selection_limits: Default::default(),
        feature_limits: Default::default(),
        publication_limits: Default::default(),
        require: Some(RequiredChecks {
            checks: ALL_CHECKS.to_vec(),
            options: checks,
            tolerate,
        }),
        observation: None,
    }
}

fn error_value(e: &ModelError) -> Value {
    json!({"code":e.code,"message":e.message,"exit":e.exit_code,"field":e.field,"hint":e.hint})
}

fn sha256_json(value: &impl Serialize) -> ModelResult<String> {
    let bytes = serde_json::to_vec(value)
        .map_err(|e| failure("repair_invalid", "request", e.to_string(), 2))?;
    Ok(crate::evidence::digest_bytes(&bytes))
}

// ------------------------------------------------------------------ run

pub fn run(document: &Path, request_path: &Path, propose: bool) -> ModelResult<Value> {
    let started = Instant::now();
    let mut request: RepairRequest = requests::read_request(request_path)?;
    requests::require_schema(&request.schema, REQUEST_SCHEMA)?;
    request.propose |= propose;
    if !valid_id(&request.request_id) {
        return Err(failure(
            "repair_invalid",
            "request_id",
            "request_id must be 1..56 ASCII letters, digits, '-' or '_'",
            2,
        ));
    }
    let mut profile = load_profile()?;
    if let Some(o) = &request.check_limits {
        let c = &mut profile.check;
        c.max_elapsed_ms = o.max_elapsed_ms.unwrap_or(c.max_elapsed_ms);
        c.intersection_max_elapsed_ms = o.intersection_max_elapsed_ms.unwrap_or(c.intersection_max_elapsed_ms);
        c.max_candidate_tests = o.max_candidate_tests.unwrap_or(c.max_candidate_tests);
        c.max_node_visits = o.max_node_visits.unwrap_or(c.max_node_visits);
    }
    let eff = effective(&request, &profile)?;
    let request_sha256 = sha256_json(&request)?;
    let record_path = document.join(RECORDS_DIR).join(format!("{}.json", request.request_id));
    if record_path.exists() {
        let recorded: Value = serde_json::from_slice(&fs::read(&record_path).map_err(|e| {
            failure("repair_io", "document", format!("{}: {e}", record_path.display()), 3)
        })?)
        .map_err(|e| failure("model_artifact_changed", "document", format!("{}: {e}", record_path.display()), 5))?;
        if recorded["request_sha256"] != json!(request_sha256) {
            return Err(failure(
                "repair_request_conflict",
                "request_id",
                format!("request_id {} was already used for a different repair request", request.request_id),
                5,
            ));
        }
        let mut result = recorded["result"].clone();
        result["replayed"] = json!(true);
        return Ok(result);
    }

    let (parent, status) = store::load_document_with_status(document, None, &ImportLimits::default())?;
    let binding = ModelBinding::from_status(&status)?;
    if binding != request.expected_parent {
        return Err(failure(
            "model_parent_conflict",
            "expected_parent",
            "Document head differs from the requested parent.",
            5,
        ));
    }
    let (_, record) = store::read_records(document, Some(&binding.revision), &ImportLimits::default())?;
    let features = feature::resolve_features(document, &record, &binding, &parent, &FeatureLimits::default())?;
    let kind_of: HashMap<&str, Option<&str>> = record
        .features
        .iter()
        .map(|d| (d.id.as_str(), d.kind.as_deref()))
        .collect();
    for name in request.openings.iter().chain(request.allow_near.iter()) {
        if !features.iter().any(|f| &f.name == name) {
            return Err(failure(
                "repair_feature_missing",
                "openings",
                format!("Feature {name:?} named in openings/allow_near does not exist on {}", binding.revision),
                2,
            ));
        }
    }
    let base = json!({"model":binding,"request_id":request.request_id,"effective":eff,"check_limits":profile.check,
        "profile":PROFILE,"backend":{"kind":"blender_adapter","native":false,"script":SCRIPT}});

    // Planning check: complete FM04 with every finding located.
    let check_started = Instant::now();
    let report = check::check_asset(&parent, &check_options(&profile, profile.bounds.max_findings))?;
    let check_ms = check_started.elapsed().as_secs_f64() * 1000.0;
    let before = section_summary(&report);
    let mut out = base.clone();
    out["before"] = before.clone();
    out["timings_ms"] = json!({"planning_check":check_ms});
    let refuse = |mut out: Value, r: Value| -> ModelResult<Value> {
        out["status"] = json!("refused");
        out["refusal"] = r;
        Ok(out)
    };
    if report.all_clear {
        out["status"] = json!("no_op");
        out["windows"] = json!([]);
        out["note"] = json!("All eight FM04 checks completed clear on the head; nothing was changed and no revision was written.");
        return Ok(out);
    }
    for section in &report.checks {
        let handled_topology = !matches!(section.check, CheckName::WindingCoherence | CheckName::ShellOrientation);
        if handled_topology && !coverage_complete(section) {
            return refuse(out, refusal(
                "repair_check_incomplete",
                1,
                format!("The planning check's {:?} section did not cover the model ({} of {} {}; {}). An incomplete check cannot count as clear and cannot locate every defect.",
                    section.check, section.covered, section.total, section.coverage_unit, section.reason.clone().unwrap_or_default()),
                "Raise the [check] limits in the repair profile deliberately, or check a smaller model.",
            ));
        }
        if handled_topology && section.examples_truncated {
            return refuse(out, refusal(
                "repair_findings_unlocated",
                1,
                format!("{:?} has more findings than bounds.max_findings {} located examples", section.check, profile.bounds.max_findings),
                "Raise bounds.max_findings deliberately; every defect must be located before windows are planned.",
            ));
        }
    }
    // Located defects of the requested classes; anything else refuses before any change.
    let mut located = Vec::new();
    let mut unhandled = Vec::new();
    for section in &report.checks {
        for (inconclusive, list) in [(false, &section.examples), (true, &section.inconclusive_examples)] {
            for finding in list {
                let class = class_of(section.check, inconclusive);
                match class {
                    Some(c) if eff.classes.contains(&c) => located.push(to_located(c, finding)),
                    _ => {
                        // Shell orientation/winding uncertainty follows from open or
                        // non-manifold topology; it is judged by the whole recheck.
                        if inconclusive && section.check == CheckName::ShellOrientation {
                            continue;
                        }
                        unhandled.push(json!({"check":section.check,"inconclusive":inconclusive,
                            "kind":finding.kind,"faces":finding.faces.iter().map(|f| f.face).collect::<Vec<_>>(),
                            "location_mm":finding.location_mm}));
                    }
                }
            }
        }
    }
    out["located"] = json!(located);
    if !unhandled.is_empty() {
        out["not_handled"] = json!(unhandled);
        return refuse(out, refusal(
            "repair_defects_not_handled",
            1,
            format!("{} located findings are outside the requested/handled classes; the whole recheck could not clear. First: {}", unhandled.len(), unhandled[0]),
            "Add their class to classes (if handled), or repair them separately; winding and shell-orientation findings are not repaired by this operation.",
        ));
    }
    if located.is_empty() {
        return refuse(out, refusal(
            "repair_nothing_located",
            1,
            "The check is not clear but no located finding of a handled class was returned".into(),
            "Inspect the check sections' reasons.",
        ));
    }
    let mut object_set = BTreeSet::new();
    for section in &report.checks {
        for f in section.examples.iter().chain(section.inconclusive_examples.iter()) {
            for r in &f.faces {
                object_set.insert(r.object);
            }
        }
    }
    if object_set.len() != 1 {
        return refuse(out, refusal(
            "repair_multiple_objects",
            1,
            format!("Located defects span objects {object_set:?}; one repair changes one object."),
            "Repair one object per request.",
        ));
    }
    let object = *object_set.iter().next().unwrap();
    let transform = parent.objects[object].transform;
    if transform != IDENTITY && super::adapters::blender::similarity_scale(&transform).is_none() {
        return refuse(out, refusal(
            "repair_object_not_similarity",
            1,
            format!("Object {object}'s transform is not a similarity (uniform scale, rotation, translation); the adapter cannot measure its patch in millimetres."),
            "Bake the placement with model edit place/transform first.",
        ));
    }
    // Blocking features on the repaired object: protected ones and openings.
    let mut blocking = Blocking {
        names: Vec::new(),
        face: HashMap::new(),
    };
    for f in &features {
        let opening = request.openings.contains(&f.name)
            || kind_of
                .get(f.feature_id.as_str())
                .copied()
                .flatten()
                .is_some_and(|k| k.eq_ignore_ascii_case("opening"));
        if !(f.protect || opening) {
            continue;
        }
        let set = match &f.status {
            Resolution::Resolved { set, .. } => set,
            Resolution::Unresolved { reason } => {
                return refuse(out, refusal(
                    "repair_feature_unresolved",
                    1,
                    format!("Feature {} is protected or an opening but unresolved on this revision: {reason}", f.name),
                    "Re-declare the feature on the current revision first.",
                ));
            }
        };
        let index = blocking.names.len();
        blocking.names.push((
            f.name.clone(),
            if opening { "opening" } else { "protected" },
            request.allow_near.contains(&f.name),
        ));
        for face in set.faces() {
            if face.object == object {
                blocking.face.entry(face.face as u32).or_insert(index);
            }
        }
    }
    // Per blocking feature, its faces on the repaired object (for nearest-feature distances).
    let mut blocked_faces: Vec<(String, &'static str, Vec<u32>)> =
        blocking.names.iter().map(|(n, w, _)| (n.clone(), *w, Vec::new())).collect();
    for f in &features {
        if let (Some(i), Resolution::Resolved { set, .. }) =
            (blocking.names.iter().position(|(n, _, _)| n == &f.name), &f.status)
        {
            blocked_faces[i].2 = set.faces().iter().filter(|r| r.object == object).map(|r| r.face as u32).collect();
        }
    }
    let object_mesh = &parent.meshes[parent.objects[object].mesh];
    let world_of = |p: [f64; 3]| super::adapters::blender::apply(&transform, p);
    let guidance = profile.guidance.clone();
    let annotate = |plan: &mut Plan| {
        for w in &mut plan.windows {
            w.near_protected = near_blocked(object_mesh, &world_of, &w.members, &blocked_faces, guidance.nearest_search_mm);
        }
    };
    let mut plan = match plan_windows(&parent, located, object, &blocking, &eff, &profile.bounds) {
        Ok(plan) => plan,
        Err(mut r) => {
            if let Some(list) = r["located"].as_array_mut() {
                locate_in_selection_frames(document, &record.features, &binding, &parent, object, list);
            }
            return refuse(out, r);
        }
    };
    annotate(&mut plan);
    out["windows"] = json!(plan.windows);
    out["allowed_near"] = json!(plan.allowed_near);
    out["window_faces"] = json!(plan.windows.iter().map(|w| w.faces).sum::<usize>());
    if request.plan_only {
        out["status"] = json!("planned");
        return Ok(out);
    }

    // Native exact cleanup first when it can apply to every finding.
    let exact_only = plan.located.iter().all(|l| {
        matches!(l.class, DefectClass::DegenerateFaces | DefectClass::DuplicateFaces)
            && matches!(l.kind.as_str(), "zero_area_face" | "duplicate_face" | "opposed_duplicate_face")
    });
    let mut native_attempt = Value::Null;
    if request.strategy == Strategy::Native || (request.strategy == Strategy::Auto && exact_only) {
        let faces: BTreeSet<usize> = plan.located.iter().flat_map(|l| l.faces.iter().copied()).collect();
        let mesh_index = parent.objects[object].mesh;
        let refs: Vec<FaceRef> = faces.iter().map(|&face| FaceRef { object, mesh: mesh_index, face }).collect();
        let selection = save_window_selection(document, &parent, &binding, refs, "native exact cleanup of located degenerate/duplicate faces", &request.request_id)?;
        let edit = edit_request(&request, &format!("{}-native", request.request_id), &binding, selection,
            Operation::Repair { parameters: RepairParams::ExactCleanup }, &profile, Vec::new());
        match transaction::edit(document, &edit) {
            Ok(published) => {
                let result = finish(document, &request, &request_sha256, &record_path, out, &plan, published, "native_exact_cleanup", Value::Null, started)?;
                return Ok(result);
            }
            Err(error) => {
                native_attempt = json!({"status":"refused","error":error_value(&error)});
                if request.strategy == Strategy::Native {
                    out["native_attempt"] = native_attempt;
                    return refuse(out, refusal(&error.code, error.exit_code, error.message.clone(), &error.hint));
                }
            }
        }
    }

    // The Blender patch on every window at once.
    let mesh_index = parent.objects[object].mesh;
    let mut args = Map::new();
    args.insert("max_edge_mm".into(), json!(eff.max_edge_length_mm));
    if let Some(t) = eff.target_edge_mm {
        args.insert("target_edge_mm".into(), json!(t));
    }
    if let Some(shape) = &eff.shape {
        args.insert("shape".into(), json!(shape));
    }
    let params = BlenderParams {
        script: SCRIPT.into(),
        mode: AdapterMode::Window,
        args,
        budget: request.budget.clone(),
        halo_rings: eff.context_rings,
        snap_tolerance_mm: None,
        thickness: None,
        patch: Some(PatchRequirement {
            max_edge_length_mm: eff.max_edge_length_mm,
            max_deviation_mm: eff.max_deviation_mm,
            close_open_edges: true,
        }),
        attachments: Vec::new(),
    };
    // Trial rounds: patch, check the whole candidate, and when a patch meets geometry it did not
    // replace (a petal it now crosses), make that geometry a defect seed and widen the windows
    // the failing patch came from. Nothing is published by a trial; its attempt is recorded.
    let mut protected_refs = Vec::new();
    for f in &features {
        if let (true, Resolution::Resolved { set, .. }) = (f.protect, &f.status) {
            protected_refs.extend(set.faces().iter().copied());
        }
    }
    let protected_set = FaceSet::from_faces(&parent, protected_refs)?;
    // Every parent finding, by check, kind and sorted parent faces: what a partial repair may
    // leave behind (accept "no_new_findings"), and nothing else.
    let mut baseline: Vec<ToleratedFinding> = report
        .checks
        .iter()
        .flat_map(|section| {
            section
                .examples
                .iter()
                .chain(section.inconclusive_examples.iter())
                .map(move |f| {
                    let mut faces = f.faces.clone();
                    faces.sort_unstable();
                    ToleratedFinding { check: section.check, kind: f.kind.clone(), faces }
                })
        })
        .collect();
    baseline.sort();
    baseline.dedup();
    let limits = EditLimits {
        max_bytes: profile.edit.max_bytes,
        max_work_steps: profile.edit.max_work_steps,
        max_elapsed_ms: profile.edit.max_elapsed_ms,
        ..EditLimits::default()
    };
    let trial = |plan: &Plan, label: &str| -> ModelResult<Result<Trial, (ModelError, Value)>> {
        let refs: Vec<FaceRef> = plan
            .windows
            .iter()
            .flat_map(|w| w.members.iter().map(move |&f| FaceRef { object, mesh: mesh_index, face: f as usize }))
            .collect();
        let selected = FaceSet::from_faces(&parent, refs)?;
        let mut work = super::operations::Work::new(&limits)?;
        let mut handle = None;
        let trial_id = format!("{}-{label}", request.request_id);
        let prepared = super::adapters::blender::prepare(
            &super::adapters::blender::AdapterContext {
                document,
                request_id: &trial_id,
                operation_id: "repair",
                remaining_ms: profile.edit.max_elapsed_ms,
            },
            &parent,
            &selected,
            &protected_set,
            &params,
            &mut work,
            &mut handle,
        );
        let candidate = match prepared {
            Ok(c) => c,
            Err(error) => {
                let mut patch = Value::Null;
                if let Some(h) = &handle {
                    super::adapters::blender::record_outcome(h, json!({"status":"refused","trial":label,"error":{"code":error.code,"message":error.message}}));
                    // The adapter keeps every window's measured patch in its attempt record.
                    if let Ok(bytes) = fs::read(h.directory.join("attempt.json"))
                        && let Ok(record) = serde_json::from_slice::<Value>(&bytes)
                    {
                        patch = record["patch"]["windows"].clone();
                    }
                }
                return Ok(Err((error, patch)));
            }
        };
        let checked = check::check_asset(&candidate.asset, &check_options(&profile, profile.bounds.max_findings))?;
        if let Some(h) = &handle {
            super::adapters::blender::record_outcome(h, json!({"status":"trial","trial":label,"all_clear":checked.all_clear,"published":false}));
        }
        let cmesh = &candidate.asset.meshes[candidate.asset.objects[object].mesh];
        let transform = candidate.asset.objects[object].transform;
        let mut out = Trial {
            all_clear: checked.all_clear,
            findings: 0,
            partners: BTreeSet::new(),
            widened: BTreeSet::new(),
            unexplained: 0,
            remaining: Vec::new(),
            summary: Value::Null,
        };
        for section in &checked.checks {
            out.findings += section.findings + section.inconclusive;
            for finding in section.examples.iter().chain(section.inconclusive_examples.iter()) {
                let mut parents = Vec::new();
                let mut generated = false;
                for r in &finding.faces {
                    match candidate.faces.get(r.face) {
                        Some(super::operations::FaceOrigin::Unchanged { parent }) => {
                            out.partners.insert(*parent as usize);
                            parents.push(FaceRef { object: r.object, mesh: r.mesh, face: *parent as usize });
                        }
                        Some(_) => {
                            generated = true;
                            let t = cmesh.triangles[r.face].map(|v| super::adapters::blender::apply(&transform, cmesh.positions[v as usize]));
                            let c = [0, 1, 2].map(|k| (t[0][k] + t[1][k] + t[2][k]) / 3.0);
                            if let Some(w) = plan.windows.iter().min_by(|a, b| {
                                let d = |w: &Window| (0..3).map(|k| (w.centroid_mm[k] - c[k]).powi(2)).sum::<f64>();
                                d(a).total_cmp(&d(b))
                            }) {
                                out.widened.insert(w.window);
                            }
                        }
                        None => generated = true,
                    }
                }
                parents.sort_unstable();
                let known = !generated
                    && baseline
                        .binary_search(&ToleratedFinding { check: section.check, kind: finding.kind.clone(), faces: parents.clone() })
                        .is_ok();
                if known {
                    out.remaining.push(json!({"check":section.check,"kind":finding.kind,
                        "parent_faces":parents.iter().map(|r| r.face).collect::<Vec<_>>(),"location_mm":finding.location_mm}));
                } else {
                    out.unexplained += 1;
                }
            }
            if section.examples_truncated {
                out.unexplained += 1;
            }
        }
        out.summary = json!({"trial":label,"windows":plan.windows.len(),"window_faces":plan.windows.iter().map(|w| w.faces).sum::<usize>(),
            "all_clear":checked.all_clear,"findings_and_inconclusive":out.findings,"pre_existing_remaining":out.remaining.len(),
            "new_or_changed":out.unexplained,"windows_touched_by_new_findings":out.widened.len(),"checks":section_summary(&checked),"attempt":candidate.report.attempt});
        Ok(Ok(out))
    };
    let mut trials = Vec::new();
    let mut extra_seeds: BTreeSet<usize> = BTreeSet::new();
    let mut rounds: Vec<(Plan, Trial)> = Vec::new();
    for round in 0..eff.recheck_rounds {
        let t = match trial(&plan, &format!("trial{round}"))? {
            Ok(t) => t,
            Err((error, patch)) => {
                out["trials"] = json!(trials);
                out["windows"] = json!(plan.windows);
                let mut r = refusal(&error.code, error.exit_code, error.message.clone(), &error.hint);
                patch_guidance(&mut r, &patch, &plan, &eff, &guidance);
                return refuse(out, r);
            }
        };
        trials.push(t.summary.clone());
        let clear = t.all_clear;
        let before = extra_seeds.len();
        extra_seeds.extend(t.partners.iter().copied());
        for w in plan.windows.iter().filter(|w| t.widened.contains(&w.window)) {
            extra_seeds.extend(w.members.iter().map(|&f| f as usize));
        }
        rounds.push((plan.clone(), t));
        if clear || extra_seeds.len() == before || round + 1 == eff.recheck_rounds {
            break;
        }
        let mut located = plan.located.clone();
        located.retain(|l| l.kind != "recheck_seed");
        located.extend(extra_seeds.iter().map(|&f| Located {
            class: DefectClass::Intersections,
            kind: "recheck_seed".into(),
            faces: vec![f],
            location_mm: None,
            bbox_mm: None,
        }));
        plan = match plan_windows(&parent, located, object, &blocking, &eff, &profile.bounds) {
            Ok(p) => p,
            Err(r) => {
                out["trials"] = json!(trials);
                return refuse(out, r);
            }
        };
        annotate(&mut plan);
    }
    // Continue from the round with the fewest findings.
    let best = (0..rounds.len())
        .min_by_key(|&i| (rounds[i].1.unexplained, rounds[i].1.findings))
        .expect("at least one trial ran");
    let (mut current_plan, mut current) = rounds.swap_remove(best);
    out["best_trial"] = json!(best);
    // Partial repair: drop the windows whose patches still meet something new until every
    // remaining finding is an untouched parent finding.
    let partial = request.accept == Accept::NoNewFindings;
    if partial && !current.all_clear {
        let mut dropped: Vec<Value> = Vec::new();
        for k in 0..eff.recheck_rounds {
            if current.unexplained == 0 {
                break;
            }
            let drop: BTreeSet<usize> = current.widened.clone();
            if drop.is_empty() {
                break;
            }
            for w in current_plan.windows.iter().filter(|w| drop.contains(&w.window)) {
                dropped.push(json!({"window":w.window,"centroid_mm":w.centroid_mm,"faces":w.faces,"findings":w.findings}));
            }
            current_plan.windows.retain(|w| !drop.contains(&w.window));
            if current_plan.windows.is_empty() {
                out["trials"] = json!(trials);
                out["dropped_windows"] = json!(dropped);
                return refuse(out, refusal("repair_nothing_safe", 1,
                    "Every window's patch meets geometry it did not replace; no partial repair adds no new finding.".into(),
                    "Inspect trials and dropped_windows; repair those regions explicitly."));
            }
            current = match trial(&current_plan, &format!("exclude{k}"))? {
                Ok(t) => t,
                Err((error, patch)) => {
                    out["trials"] = json!(trials);
                    let mut r = refusal(&error.code, error.exit_code, error.message.clone(), &error.hint);
                    patch_guidance(&mut r, &patch, &current_plan, &eff, &guidance);
                    return refuse(out, r);
                }
            };
            trials.push(current.summary.clone());
        }
        out["dropped_windows"] = json!(dropped);
        if current.unexplained != 0 {
            out["trials"] = json!(trials);
            return refuse(out, refusal("repair_new_findings", 1,
                format!("After dropping windows, the candidate still has {} new or changed findings.", current.unexplained),
                "Inspect trials; repair those regions explicitly."));
        }
        out["remaining"] = json!(current.remaining);
    }
    let plan = current_plan;
    out["trials"] = json!(trials);
    out["windows"] = json!(plan.windows);
    out["window_faces"] = json!(plan.windows.iter().map(|w| w.faces).sum::<usize>());
    let refs: Vec<FaceRef> = plan
        .windows
        .iter()
        .flat_map(|w| w.members.iter().map(move |&f| FaceRef { object, mesh: mesh_index, face: f as usize }))
        .collect();
    let selection = save_window_selection(document, &parent, &binding, refs, "located repair windows (defect faces plus halo)", &request.request_id)?;
    out["selection"] = json!(selection);
    let tolerate = if partial { baseline.clone() } else { Vec::new() };
    let edit = edit_request(&request, &request.request_id, &binding, selection, Operation::Blender { parameters: params }, &profile, tolerate);
    match transaction::edit(document, &edit) {
        Ok(published) => finish(document, &request, &request_sha256, &record_path, out, &plan, published, "blender_adapter_patch", native_attempt, started),
        Err(error) => {
            out["native_attempt"] = native_attempt;
            refuse(out, refusal(&error.code, error.exit_code, error.message.clone(), &error.hint))
        }
    }
}

/// Add each defect's location in the frame its feature's selection was made in: the selection's
/// own revision, mapped face by face (identical topology required; otherwise say why not).
fn locate_in_selection_frames(
    document: &Path,
    declarations: &[feature::FeatureDeclaration],
    head: &ModelBinding,
    parent: &ModelAsset,
    object: usize,
    list: &mut [Value],
) {
    let mut cache: HashMap<String, Option<ModelAsset>> = HashMap::new();
    let mesh = &parent.meshes[parent.objects[object].mesh];
    let head_world = |f: usize| {
        mesh.triangles[f].map(|v| super::adapters::blender::apply(&parent.objects[object].transform, mesh.positions[v as usize]))
    };
    for entry in list.iter_mut() {
        let name = entry["feature"].as_str().unwrap_or_default().to_string();
        let Some(decl) = declarations.iter().find(|d| d.name == name) else {
            entry["selection_frame_mm"] = Value::Null;
            entry["selection_frame_unavailable"] = json!("feature declaration not found on the head");
            continue;
        };
        let Some(selection) = decl.selections.first() else {
            entry["selection_frame_mm"] = Value::Null;
            entry["selection_frame_unavailable"] = json!("the feature has no stored selection");
            continue;
        };
        entry["selection"] = json!({"id":selection.id,"revision":selection.model.revision});
        let other = if selection.model == *head {
            None
        } else {
            cache
                .entry(selection.model.revision.clone())
                .or_insert_with(|| {
                    store::load_document_with_status(document, Some(&selection.model.revision), &ImportLimits::default())
                        .ok()
                        .map(|(asset, _)| asset)
                })
                .as_ref()
        };
        let same_topology = |a: &ModelAsset| {
            a.objects.len() == parent.objects.len()
                && a.meshes[a.objects[object].mesh].triangles == mesh.triangles
        };
        let face = entry["faces_on_feature"].as_array().and_then(|a| a.first()).and_then(Value::as_u64).map(|f| f as usize);
        let point: Option<[f64; 3]> = serde_json::from_value(entry["current_frame_mm"].clone()).ok();
        let mapped = match (selection.model == *head, other, face, point) {
            (true, _, _, Some(p)) => Ok(p),
            (false, Some(a), Some(f), Some(p)) if same_topology(a) => {
                let m = &a.meshes[a.objects[object].mesh];
                let to = m.triangles[f].map(|v| super::adapters::blender::apply(&a.objects[object].transform, m.positions[v as usize]));
                map_point_between_faces(p, head_world(f), to).ok_or("the defect face is degenerate in one of the frames")
            }
            (false, Some(_), _, _) => Err("the topology changed between the selection's revision and the head"),
            (false, None, _, _) => Err("the selection's revision could not be loaded"),
            _ => Err("the defect has no face on the feature"),
        };
        match mapped {
            Ok(q) => {
                entry["selection_frame_mm"] = json!(q.map(round6));
                entry["selection_frame"] = json!({"revision":selection.model.revision,"frame":"world",
                    "method":"per-face affine map from the head's face to the same face of the selection's revision"});
            }
            Err(why) => {
                entry["selection_frame_mm"] = Value::Null;
                entry["selection_frame_unavailable"] = json!(why);
            }
        }
    }
}

/// For a patch gate refusal: per over-tolerance window, the max_deviation_mm it needs and the
/// protected features next to it, and whether raising the tolerance is reasonable there.
fn patch_guidance(r: &mut Value, patch: &Value, plan: &Plan, eff: &Effective, g: &ProfileGuidance) {
    let Some(windows) = patch.as_array() else { return };
    let mut over = Vec::new();
    let mut required_max: f64 = 0.0;
    let mut all_reasonable = true;
    let mut lower_bound = false;
    for w in windows {
        let a = w["deviation_patch_to_removed_mm"].as_f64().unwrap_or(0.0);
        let b = w["deviation_removed_to_patch_mm"].as_f64().unwrap_or(0.0);
        let beyond = w["deviation_beyond_search"] == true;
        let required = a.max(b);
        if !(beyond || required > eff.max_deviation_mm) {
            continue;
        }
        let centroid: Option<[f64; 3]> = serde_json::from_value(w["centroid_mm"].clone()).ok();
        let planned = centroid.and_then(|c| {
            plan.windows.iter().min_by(|x, y| {
                let d = |w: &Window| (0..3).map(|k| (w.centroid_mm[k] - c[k]).powi(2)).sum::<f64>();
                d(x).total_cmp(&d(y))
            })
        });
        let near = planned.map(|p| p.near_protected.clone()).unwrap_or_default();
        let nearest = near.first().cloned();
        let close = nearest.as_ref().and_then(|n| n["distance_mm"].as_f64()).is_some_and(|d| d < g.near_protected_mm);
        let too_large = required > g.max_reasonable_deviation_mm;
        let reasonable = !beyond && !too_large && !close;
        all_reasonable &= reasonable;
        lower_bound |= beyond;
        required_max = required_max.max(required);
        let reason = if beyond {
            "the patch is further from the removed faces than the deviation search reaches; the required value is only a lower bound".to_string()
        } else if too_large {
            format!("{required:.4} mm is above the reasonable maximum {} mm: the patch no longer follows the old surface", g.max_reasonable_deviation_mm)
        } else if close {
            let n = nearest.as_ref().expect("close implies a nearest feature");
            format!("the window is {} mm from {} feature {}: a larger tolerance changes the surface right next to it, so ask the user first or revise that feature",
                n["distance_mm"], n["what"].as_str().unwrap_or("protected"), n["feature"])
        } else {
            format!("{required:.4} mm is within the reasonable range and no protected feature is within {} mm", g.near_protected_mm)
        };
        over.push(json!({"window":w["window"],"planned_window":planned.map(|p| p.window),"centroid_mm":w["centroid_mm"],
            "deviation_patch_to_removed_mm":a,"deviation_removed_to_patch_mm":b,"deviation_beyond_search":beyond,
            "longest_new_edge_mm":w["new_edges"]["max_mm"],"required_max_deviation_mm":(required * 1e4).ceil() / 1e4,
            "nearest_protected":nearest,"near_protected":near,"raise_reasonable":reasonable,"reason":reason}));
    }
    if over.is_empty() {
        return;
    }
    let suggested = (required_max / g.deviation_step_mm - 1e-9).ceil() * g.deviation_step_mm;
    r["windows_over_tolerance"] = json!(over);
    r["required_max_deviation_mm"] = json!((required_max * 1e4).ceil() / 1e4);
    r["suggested_max_deviation_mm"] = json!(round6(suggested));
    r["required_is_lower_bound"] = json!(lower_bound);
    r["all_raises_reasonable"] = json!(all_reasonable);
    r["guidance"] = json!({"near_protected_mm":g.near_protected_mm,"max_reasonable_deviation_mm":g.max_reasonable_deviation_mm,
        "deviation_step_mm":g.deviation_step_mm,"source":PROFILE});
    if let Some(m) = r["message"].as_str().map(str::to_string) {
        let notes: Vec<String> = over
            .iter()
            .map(|w| format!("window {} needs {} mm{}", w["window"], w["required_max_deviation_mm"],
                w["nearest_protected"].as_object().map_or(String::new(), |n| format!(", {} mm from {} feature {}", n["distance_mm"], n["what"].as_str().unwrap_or("protected"), n["feature"]))))
            .collect();
        r["message"] = json!(format!("{m}. Required per window: {}; suggested max_deviation_mm {}", notes.join("; "), round6(suggested)));
    }
}

fn to_located(class: DefectClass, f: &Finding) -> Located {
    Located {
        class,
        kind: f.kind.clone(),
        faces: f.faces.iter().map(|r| r.face).collect(),
        location_mm: f.location_mm,
        bbox_mm: f.bbox_mm,
    }
}

#[allow(clippy::too_many_arguments)]
fn finish(
    document: &Path,
    request: &RepairRequest,
    request_sha256: &str,
    record_path: &PathBuf,
    mut out: Value,
    plan: &Plan,
    published: super::transaction_store::Publication,
    method: &str,
    native_attempt: Value,
    started: Instant,
) -> ModelResult<Value> {
    let effects = &published.effects;
    let operation = &effects["operations"][0];
    let patch = &operation["blender"]["patch"];
    let checks = &effects["checks"];
    // Merge the native per-window patch measurements into the planned windows by location.
    let mut windows = Vec::new();
    for w in &plan.windows {
        let mut item = json!(w);
        if let Some(list) = patch["windows"].as_array() {
            let nearest = list.iter().min_by(|a, b| {
                let d = |v: &Value| {
                    let c = &v["centroid_mm"];
                    (0..3)
                        .map(|k| (c[k].as_f64().unwrap_or(f64::INFINITY) - w.centroid_mm[k]).powi(2))
                        .sum::<f64>()
                };
                d(a).total_cmp(&d(b))
            });
            if let Some(m) = nearest {
                item["patch"] = m.clone();
            }
        }
        item["check_outcome"] = if checks["all_clear"] == true {
            json!("whole-model FM04 recheck clear (all eight sections completed, zero findings and zero inconclusive) before publication")
        } else {
            json!("whole-model FM04 recheck complete; every remaining finding is an untouched parent finding outside the patched windows (see remaining)")
        };
        windows.push(item);
    }
    let clear = checks["all_clear"] == true;
    out["status"] = json!(match (request.propose, clear) {
        (true, _) => "proposed",
        (false, true) => "repaired",
        (false, false) => "partially_repaired",
    });
    out["export_ready"] = json!(clear);
    if !clear {
        out["tolerated"] = effects["tolerated"].clone();
    }
    out["method"] = json!(method);
    out["backend"] = if method == "native_exact_cleanup" {
        json!({"kind":"native","native":true})
    } else {
        json!({"kind":"blender_adapter","native":false,"script":SCRIPT})
    };
    out["windows"] = json!(windows);
    out["changed"] = json!({"faces_removed":patch["faces_removed"],"faces_added":patch["faces_added"],
        "max_new_edge_mm":patch["max_new_edge_mm"],"max_deviation_mm":patch["max_deviation_mm"],
        "removed_area_mm2":patch["windows"].as_array().map(|l| l.iter().filter_map(|w| w["removed_area_mm2"].as_f64()).sum::<f64>()),
        "patch_area_mm2":patch["windows"].as_array().map(|l| l.iter().filter_map(|w| w["patch_area_mm2"].as_f64()).sum::<f64>())});
    out["after"] = checks.clone();
    out["resulting"] = json!(published.resulting);
    out["current_head"] = json!(published.current_head);
    out["edit"] = json!({"action":published.action,"replayed":published.replayed,"durability":published.durability,
        "operation":operation});
    out["native_attempt"] = native_attempt;
    out["replayed"] = json!(false);
    out["timings_ms"]["total"] = json!(started.elapsed().as_secs_f64() * 1000.0);
    out["next"] = json!([
        {"argv":["3dp","model","check","--document",document],"effect":"Independently re-run the FM04 checks on the new head."},
        {"argv":["3dp","model","undo","--document",document,"--request","UNDO.json"],"effect":"Restore the parent geometry and features in a new revision."}]);
    let dir = document.join(RECORDS_DIR);
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(&dir)?;
        let bytes = serde_json::to_vec_pretty(&json!({"schema":RECORD_SCHEMA,"request_sha256":request_sha256,"result":out}))?;
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(record_path)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()
    };
    if let Err(e) = write() {
        // The revision is published; only replay bookkeeping failed. Say so, do not hide it.
        out["record_warning"] = json!(format!("{}: {e}", record_path.display()));
    }
    Ok(out)
}

pub fn contract() -> Value {
    json!({"command":"model repair --document DOC --request REPAIR.json [--propose]",
        "schema":REQUEST_SCHEMA,"profile":PROFILE,"script":SCRIPT,
        "classes":DefectClass::ALL.iter().map(|c| c.name()).collect::<Vec<_>>(),
        "fields":["schema","request_id","expected_parent","accept","classes","halo_rings","context_rings","max_edge_length_mm","max_deviation_mm","max_extra_rings","recheck_rounds","openings","allow_near","strategy","patch","budget","propose","plan_only","check_limits"],
        "patch":{"target_edge_mm":"lattice spacing; default the median seam edge, never above 0.85 x max_edge_length_mm","shape":"quadric (default: least-squares quadric height field over the seam's best-fit plane, fitted to the seam and its kept neighbours; harmonic membrane fallback when not a height field) or membrane"},
        "strategy":["auto","adapter","native"],
        "accept":{"all_clear":"default: publish only when all eight checks are clear","no_new_findings":"publish a partial repair whose every remaining finding is exactly a parent finding on unchanged faces, with complete coverage; windows whose patch still meets new geometry are dropped and listed. Not export-ready."},
        "flow":"Complete FM04 planning check with every finding located; clean head = no_op with nothing written. Defect faces grow by halo_rings into windows; a window reaching a protected feature or an opening refuses unless allow_near names it (its faces are then pinned). Each window must have one simple seam loop. Exact zero-area/duplicate-only findings try the native exact cleanup first; otherwise the pinned Blender script adapter_repair_patch deletes each window and fills each seam loop with a constrained Delaunay patch in its best-fit plane, refined until no new edge exceeds 0.9 x max_edge_length_mm, with heights from a quadric fitted to the seam neighbourhood (or a harmonic membrane). Native gates: pinned seam and context exact, new edges <= max_edge_length_mm, two-sided deviation <= max_deviation_mm, every window patched; then all eight FM04 checks on the whole result. Any failure publishes nothing.",
        "refusal_guidance":{"repair_defect_on_protected":"refusal.located[]: every offending defect (findings clustered by shared vertices) with feature, current_frame_mm (head world), selection_frame_mm (the world frame of the feature selection's revision), bbox_mm and faces",
            "blender_adapter_patch_deviation":"refusal.windows_over_tolerance[]: per window required_max_deviation_mm, nearest_protected {feature, distance_mm}, raise_reasonable and reason; refusal.suggested_max_deviation_mm; thresholds in [guidance] of the profile",
            "windows":"every planned window lists near_protected (protected features and openings within guidance.nearest_search_mm, nearest first)"},
        "exit_codes":{"0":"repaired, proposed, planned or no_op","1":"refused: defects not handled, window blocked or not a disk, patch gates, recheck","2":"invalid request","3":"Blender or the profile unavailable","4":"Blender failed","5":"parent changed or request_id reused"},
        "replay":"A completed repair is recorded under DOCUMENT/repairs/REQUEST_ID.json; the same request returns it with replayed true, a different request with that ID exits 5.",
        "does_not_establish":"Repair is bounded to the located defect classes; it is not universal mesh repair, a membrane patch does not restore lost detail, and watertightness alone is not success or printability."})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flat 6x6 grid of unit squares (two triangles each), z = 0, indexed.
    fn grid(n: usize) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
        let mut p = Vec::new();
        for y in 0..=n {
            for x in 0..=n {
                p.push([x as f64, y as f64, 0.0]);
            }
        }
        let id = |x: usize, y: usize| (y * (n + 1) + x) as u32;
        let mut t = Vec::new();
        for y in 0..n {
            for x in 0..n {
                t.push([id(x, y), id(x + 1, y), id(x + 1, y + 1)]);
                t.push([id(x, y), id(x + 1, y + 1), id(x, y + 1)]);
            }
        }
        (p, t)
    }

    fn face_at(t: &[[u32; 3]], n: usize, x: usize, y: usize) -> u32 {
        let _ = t;
        (2 * (y * n + x)) as u32
    }

    #[test]
    fn interior_window_is_a_disk_and_an_annulus_or_whole_sheet_is_not() {
        let n = 6;
        let (p, t) = grid(n);
        let inc = Incidence::build(&p, &t);
        let mut set: HashSet<u32> = [face_at(&t, n, 3, 3)].into_iter().collect();
        let blocking = Blocking { names: vec![], face: HashMap::new() };
        let mut met = BTreeMap::new();
        grow_ring(&inc, &mut set, &blocking, &mut met);
        let (loops, irregular, _) = seam_shape(&inc, &set);
        assert_eq!((loops, irregular), (1, 0), "a grown interior patch has one simple seam");
        // A ring around an unselected centre face has two seam loops.
        let mut ring = set.clone();
        grow_ring(&inc, &mut ring, &blocking, &mut met);
        ring.remove(&face_at(&t, n, 3, 3));
        ring.remove(&(face_at(&t, n, 3, 3) + 1));
        let (loops, _, _) = seam_shape(&inc, &ring);
        assert_eq!(loops, 2, "a ring-shaped window must not count as a disk");
        // The whole open sheet has its outer open boundary as seam only when pinned; with no
        // outside faces nothing is pinned, so there is no seam at all.
        let all: HashSet<u32> = (0..t.len() as u32).collect();
        assert_eq!(seam_shape(&inc, &all).0, 0);
        // Two faces meeting at exactly one vertex: one connected seam with a pinch (degree 4).
        let pinch: HashSet<u32> = [face_at(&t, n, 2, 2) + 1, face_at(&t, n, 3, 3) + 1].into_iter().collect();
        let (loops, irregular, edges) = seam_shape(&inc, &pinch);
        assert_eq!((loops, irregular, edges), (1, 0, 6), "a pinched window is still one seam");
    }

    #[test]
    fn a_point_maps_exactly_between_frames_related_by_a_similarity() {
        // World' = 2.5 * R_z(30 deg) * p + t: the per-face map reproduces it for points on,
        // above and beside the face.
        let (c, s) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
        let sim = |p: [f64; 3]| [2.5 * (c * p[0] - s * p[1]) + 1.0, 2.5 * (s * p[0] + c * p[1]) - 4.0, 2.5 * p[2] + 7.0];
        let from = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.1], [0.2, 1.0, -0.3]];
        let to = from.map(sim);
        for p in [[0.3, 0.3, 0.0], [0.4, 0.2, 0.9], [-2.0, 3.0, 1.5]] {
            let q = map_point_between_faces(p, from, to).unwrap();
            let want = sim(p);
            for k in 0..3 {
                assert!((q[k] - want[k]).abs() < 1e-12, "{q:?} vs {want:?}");
            }
        }
        // A degenerate face carries no frame: no mapping is invented.
        let flat = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]];
        assert!(map_point_between_faces([0.5, 0.0, 0.0], flat, flat).is_none());
    }

    #[test]
    fn growth_stops_at_blocked_features_and_reports_them() {
        let n = 6;
        let (p, t) = grid(n);
        let inc = Incidence::build(&p, &t);
        let protected = face_at(&t, n, 4, 3);
        let blocking = Blocking {
            names: vec![("stamen".into(), "protected", false)],
            face: [(protected, 0usize)].into_iter().collect(),
        };
        let mut set: HashSet<u32> = [face_at(&t, n, 3, 3)].into_iter().collect();
        let mut met = BTreeMap::new();
        grow_ring(&inc, &mut set, &blocking, &mut met);
        assert!(!set.contains(&protected), "a blocked face is never added");
        assert_eq!(met.get(&0), Some(&protected), "the blocked feature is reported");
    }
}
