//! Free-standing local thickening ("inflate"): grow a selected thin region to a declared
//! minimum wall without any facing gap or pinned opposite side.
//!
//! Every free vertex group of the selection moves outward along its smoothed world normal.
//! The need is measured, not assumed: one ray per selected face, from its centroid along
//! the inward face normal, finds the opposite wall of the same object. When that opposite
//! wall is itself selected and free, both walls move and each covers half the deficit;
//! otherwise this side covers all of it. A vertex travels far enough along its own normal
//! that the component along every incident face normal covers that face's need (a mitred
//! offset). The need field is spread over the selection's edge graph, multiplied by a
//! smoothstep falloff of geodesic distance (world mm) from the pinned selection boundary,
//! and capped by the declared maximum displacement (or a permitted protected feature's own
//! cap). Passes re-measure the moved geometry and add the remaining deficit. The same
//! sample faces are re-measured after the last pass; `inflate_gate` refuses with the
//! measured shortfall when any qualified full-weight core sample stays below the wall.
//!
//! This is a local, single-ray estimate (the whole-model thickness map is a separate item).
//! Positions outside the free groups keep every bit; topology and corner attributes never
//! change. Self-intersection is not judged here: the transaction's mandatory all-object
//! FM04 checks do that on the exact candidate.
use super::deform::inverse_linear;
use super::{
    Candidate, EditExample, Effect, RealizedMesh, bits, budget, edit_error, invalid, world,
};
use crate::modeller::mesh::{IDENTITY, Matrix4, Mesh, ModelAsset, ModelObject, ModelResult};
use crate::modeller::select::FaceSet;
use crate::modeller::spatial::{FaceRef, SpatialIndex, SpatialLimits};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap};
use std::mem::size_of;
use std::path::PathBuf;

pub const INFLATE_REPORT_SCHEMA: &str = "3dp/model-inflate-report/1";
/// Method constant, not a threshold: rays probe to twice the declared minimum wall. A wall
/// thicker than that reads `clear` and needs no growth.
const PROBE_DEPTH_FACTOR: f64 = 2.0;
/// Hits closer than this to the ray origin belong to the origin's own fan.
const RAY_NEAR_MM: f64 = 1e-6;
const MAX_RAY_HITS: usize = 256;
const MAX_PERMITS: usize = 16;
const MAX_REPORT_EXAMPLES: usize = 8;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermitProtected {
    /// Name of a declared protected feature that this request may reshape.
    pub feature: String,
    /// The feature's own world-mm travel bound (the smaller of this and the operation's
    /// `max_displacement_mm` applies to every group touching the feature).
    pub max_displacement_mm: f64,
}

/// Optional binding of `min_wall_mm` to exact bytes of a slicer profile: the sum of the
/// numeric values (JSON numbers or numeric strings) at `pointers` must equal `min_wall_mm`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WallSource {
    /// Absolute path of a JSON profile.
    pub path: PathBuf,
    pub sha256: String,
    /// 1..=8 RFC 6901 pointers whose values are summed (e.g. two perimeter line widths).
    pub pointers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InflateParams {
    /// Declared minimum wall, world mm.
    pub min_wall_mm: f64,
    #[serde(default)]
    pub min_wall_source: Option<WallSource>,
    /// Largest world travel of any vertex group, mm.
    pub max_displacement_mm: f64,
    /// Geodesic smoothstep width from the pinned selection boundary, world mm (> 0).
    pub falloff_mm: f64,
    /// A qualified sample reaches the minimum wall when its thickness >= min_wall - tolerance.
    pub tolerance_mm: f64,
    /// A ray hit qualifies as the opposite wall only within this angle of the ray, degrees.
    pub opposite_max_angle_deg: f64,
    /// Displacement-field smoothing iterations over the selection edge graph, 0..=64.
    pub smoothing_iterations: u32,
    /// Measure-and-grow passes, 1..=16.
    pub max_passes: u32,
    /// Protected features this request may reshape (shape-preserving protection).
    #[serde(default)]
    pub permit: Vec<PermitProtected>,
}

/// One qualified or unqualified single-ray thickness sample of one vertex group.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sample {
    Opposite { thickness: f64, movable: bool },
    Clear,
    Uncertain(Uncertain),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Uncertain {
    Entered,
    /// The first exit wall is beyond the qualifying angle. Carries the conservative distance
    /// from the origin to that wall's plane (ray distance times the angle cosine) and whether
    /// that wall moves with this edit.
    Oblique(f64, bool),
    Numerical,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThicknessStats {
    pub samples: u64,
    pub qualified: u64,
    pub clear: u64,
    pub uncertain_entered: u64,
    pub uncertain_oblique: u64,
    pub uncertain_numerical: u64,
    pub below_min_wall: u64,
    pub min_mm: Option<f64>,
    pub median_mm: Option<f64>,
    pub max_mm: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GateStats {
    /// Core samples qualified before the edit (the tracked set).
    pub tracked: u64,
    pub reached: u64,
    /// Of `reached`: oblique readings verified by the projected distance to the exit plane.
    pub reached_by_projection: u64,
    pub below_min_wall: u64,
    /// Of `below_min_wall`: oblique readings whose exit plane is nearer than the wall.
    pub below_by_projection: u64,
    /// Tracked samples with an unqualified (entered or ambiguous) reading after the
    /// edit (refused: unverified). A reading deeper than the probe counts as reached.
    pub lost_qualification: u64,
    pub min_after_mm: Option<f64>,
    /// Core samples unqualified before whose after-reading is below the wall (reported;
    /// they were never a measured thin wall of the parent).
    pub newly_short: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocatedSample {
    /// Current (candidate) face of the sample; topology is unchanged, so it also names the
    /// child face.
    pub face: FaceRef,
    pub world_mm: [f64; 3],
    pub normal: [f64; 3],
    pub before_mm: Option<f64>,
    pub after_mm: Option<f64>,
    pub displacement_mm: f64,
    pub core: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PermitReport {
    pub feature: String,
    pub declared_max_displacement_mm: f64,
    pub moved_groups: u64,
    pub measured_max_displacement_mm: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InflateReport {
    pub schema: String,
    pub estimator: String,
    pub min_wall_mm: f64,
    pub tolerance_mm: f64,
    pub probe_depth_mm: f64,
    pub falloff_mm: f64,
    pub max_displacement_mm: f64,
    pub passes: u32,
    pub groups: u64,
    pub free_groups: u64,
    /// Selected faces with a free corner: the sample set, measured before and after.
    pub sample_faces: u64,
    /// Sample faces whose corners all have full falloff weight (the gated region).
    pub core_faces: u64,
    pub transition_faces: u64,
    pub index_faces: u64,
    pub capped_groups: u64,
    /// Vertex groups whose increment was reduced in some pass to avoid a fold-over.
    pub fold_attenuated_groups: u64,
    /// The gated sample set: core faces with a qualified reading before the edit, each
    /// re-measured on the candidate. Every one must read at least min_wall - tolerance.
    pub gate: GateStats,
    pub core_before: ThicknessStats,
    pub core_after: ThicknessStats,
    pub transition_before: ThicknessStats,
    pub transition_after: ThicknessStats,
    pub max_world_displacement_mm: f64,
    pub permitted: Vec<PermitReport>,
    pub thinnest_before: Vec<LocatedSample>,
    pub thinnest_after: Vec<LocatedSample>,
    /// The thinnest tracked (gated) sample after the edit.
    pub thinnest_core_after: Option<LocatedSample>,
    /// Up to eight tracked samples whose after-reading is unqualified, with the reason.
    pub lost_after: Vec<(LocatedSample, String)>,
    #[serde(default)]
    pub min_wall_source: Option<serde_json::Value>,
}

pub struct InflateResult {
    pub effect: Effect,
    pub report: InflateReport,
}

/// A permitted protected feature resolved on the parent.
pub struct Permit<'a> {
    pub name: &'a str,
    pub faces: &'a FaceSet,
    pub max_displacement_mm: f64,
}

// ------------------------------------------------------------------ vector helpers

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] + b[i])
}
fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    a.map(|v| v * s)
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}
fn unit(a: [f64; 3]) -> Option<[f64; 3]> {
    let n = norm(a);
    (n.is_finite() && n > 0.0)
        .then(|| a.map(|v| v / n))
        .filter(|u| u.iter().all(|v| v.is_finite()))
}
fn key(p: [f64; 3]) -> [u64; 3] {
    super::position_identity(p)
}
fn tri_normal(p: [[f64; 3]; 3]) -> [f64; 3] {
    cross(sub(p[1], p[0]), sub(p[2], p[0]))
}
fn smoothstep(x: f64) -> f64 {
    let s = x.clamp(0.0, 1.0);
    s * s * (3.0 - 2.0 * s)
}
fn bytes(n: usize, width: usize) -> ModelResult<u64> {
    (n as u64)
        .checked_mul(width as u64)
        .ok_or_else(|| budget("max_bytes"))
}

// ------------------------------------------------------------------ validation

fn validate(p: &InflateParams) -> ModelResult<()> {
    let positive = |v: f64| v.is_finite() && v > 0.0;
    if !positive(p.min_wall_mm) {
        return Err(invalid("min_wall_mm", "must be finite and positive"));
    }
    if !positive(p.max_displacement_mm) {
        return Err(invalid("max_displacement_mm", "must be finite and positive"));
    }
    if !positive(p.falloff_mm) {
        return Err(invalid("falloff_mm", "must be finite and positive"));
    }
    if !(p.tolerance_mm.is_finite() && p.tolerance_mm >= 0.0 && p.tolerance_mm < p.min_wall_mm) {
        return Err(invalid(
            "tolerance_mm",
            "must be finite, nonnegative and below min_wall_mm",
        ));
    }
    if !(p.opposite_max_angle_deg.is_finite()
        && p.opposite_max_angle_deg > 0.0
        && p.opposite_max_angle_deg < 90.0)
    {
        return Err(invalid(
            "opposite_max_angle_deg",
            "must be finite and strictly between 0 and 90 degrees",
        ));
    }
    if p.smoothing_iterations > 64 {
        return Err(invalid("smoothing_iterations", "must be 0..=64"));
    }
    if !(1..=16).contains(&p.max_passes) {
        return Err(invalid("max_passes", "must be 1..=16"));
    }
    if p.permit.len() > MAX_PERMITS {
        return Err(invalid("permit", "at most 16 permitted protected features"));
    }
    for (i, permit) in p.permit.iter().enumerate() {
        if permit.feature.is_empty() || permit.feature.len() > 160 {
            return Err(invalid("permit.feature", "feature names are 1..=160 bytes"));
        }
        if p.permit[..i].iter().any(|q| q.feature == permit.feature) {
            return Err(invalid("permit.feature", "a feature is permitted twice"));
        }
        if !positive(permit.max_displacement_mm) {
            return Err(invalid(
                "permit.max_displacement_mm",
                "must be finite and positive",
            ));
        }
    }
    if let Some(source) = &p.min_wall_source {
        if source.pointers.is_empty() || source.pointers.len() > 8 {
            return Err(invalid("min_wall_source.pointers", "declare 1..=8 pointers"));
        }
        if !source.path.is_absolute() {
            return Err(invalid("min_wall_source.path", "profile path must be absolute"));
        }
    }
    Ok(())
}

/// Read the bound profile bytes, check their digest and prove that the pointed values sum to
/// `min_wall_mm`. A changed profile is a conflict (exit 5); a different sum is invalid input.
pub fn verify_wall_source(p: &InflateParams) -> ModelResult<Option<serde_json::Value>> {
    const MAX_PROFILE_BYTES: u64 = 256 * 1024;
    let Some(source) = &p.min_wall_source else {
        return Ok(None);
    };
    validate(p)?;
    let metadata = std::fs::metadata(&source.path).map_err(|e| {
        invalid(
            "min_wall_source.path",
            format!("cannot read {}: {e}", source.path.display()),
        )
    })?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_PROFILE_BYTES {
        return Err(invalid(
            "min_wall_source.path",
            "profile must be a nonempty regular file of at most 256 KiB",
        ));
    }
    let raw = std::fs::read(&source.path)
        .map_err(|e| invalid("min_wall_source.path", e.to_string()))?;
    let digest = crate::evidence::digest_bytes(&raw);
    if digest != source.sha256 {
        return Err(edit_error(
            "edit_profile_conflict",
            "min_wall_source.sha256",
            format!(
                "profile {} has sha256 {digest}, not the bound {}",
                source.path.display(),
                source.sha256
            ),
            5,
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&raw)
        .map_err(|e| invalid("min_wall_source.path", format!("invalid JSON profile: {e}")))?;
    let mut total = 0.0;
    let mut terms = Vec::new();
    for pointer in &source.pointers {
        let found = value.pointer(pointer).ok_or_else(|| {
            invalid(
                "min_wall_source.pointers",
                format!("pointer {pointer} is absent"),
            )
        })?;
        let number = found
            .as_f64()
            .or_else(|| found.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or_else(|| {
                invalid(
                    "min_wall_source.pointers",
                    format!("pointer {pointer} is not a positive number"),
                )
            })?;
        total += number;
        terms.push(serde_json::json!({"pointer":pointer,"value":number}));
    }
    // The request carries the decimal the author read from the profile; allow only the
    // rounding of that decimal sum, never a different value.
    if (total - p.min_wall_mm).abs() > 1e-9 * total.max(1.0) {
        return Err(invalid(
            "min_wall_mm",
            format!(
                "min_wall_mm {} differs from the bound profile sum {total}",
                p.min_wall_mm
            ),
        ));
    }
    Ok(Some(serde_json::json!({
        "path": source.path, "sha256": digest, "terms": terms, "sum_mm": total
    })))
}

// ------------------------------------------------------------------ entry

/// Thicken one object's selected thin region. `permits` are protected features explicitly
/// released for this edit; every other protected face in the selection refuses.
pub fn inflate(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    permits: &[Permit<'_>],
    params: &InflateParams,
) -> ModelResult<InflateResult> {
    candidate.usable()?;
    let result = run(candidate, parent_faces, permits, params);
    if result.is_err() {
        candidate.failed = true;
    }
    result
}

#[derive(Clone, Copy)]
struct Corner {
    group: u32,
    sel: u32,
}

#[derive(Clone, Copy)]
struct Edge {
    a: u32,
    b: u32,
    sel: u32,
}

#[derive(PartialEq)]
struct HeapItem(f64, u32);
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        // Min-heap on distance.
        other.0.total_cmp(&self.0).then(other.1.cmp(&self.1))
    }
}

fn root(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        parent[x as usize] = parent[parent[x as usize] as usize];
        x = parent[x as usize];
    }
    x
}
fn join(parent: &mut [u32], a: u32, b: u32) {
    let (a, b) = (root(parent, a), root(parent, b));
    if a != b {
        parent[a.max(b) as usize] = a.min(b);
    }
}

struct Geometry<'m> {
    mesh: &'m Mesh,
    transform: Matrix4,
    /// Selected current face indices, sorted.
    faces: Vec<usize>,
    ids: HashMap<[u64; 3], u32>,
    local: Vec<[f64; 3]>,
    /// Pin reason, `None` for a free group.
    pinned: Vec<Option<&'static str>>,
    /// Selected faces as group triples.
    face_groups: Vec<[u32; 3]>,
    nbr_start: Vec<usize>,
    nbrs: Vec<u32>,
}

/// Eigenvalues of a vertex's constraint matrix below this fraction of its largest one are
/// treated as absent (method constant): two needy face planes closer than about 37 degrees
/// act as one averaged plane instead of intersecting far away.
const PLANE_RANK_CUTOFF: f64 = 0.1;
/// Displacement smoothing does not mix vertices whose normals differ by 60 degrees or more
/// (method constant; the weight falls linearly from 1 at equal normals to 0 at 60 degrees).
const SMOOTH_MIN_COSINE: f64 = 0.5;
/// Halvings of a folding corner's per-pass increment before it is dropped (method constant).
const MAX_FOLD_RELAXATIONS: u32 = 8;

fn run(
    c: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    permits: &[Permit<'_>],
    p: &InflateParams,
) -> ModelResult<InflateResult> {
    validate(p)?;
    if permits.len() != p.permit.len() {
        return Err(invalid("permit", "every permitted feature must be resolved"));
    }
    if parent_faces.is_empty() {
        return Err(invalid("faces", "inflate needs a nonempty selection"));
    }
    let object = parent_faces.faces()[0].object;
    if parent_faces.faces().iter().any(|f| f.object != object) {
        return Err(invalid(
            "faces",
            "inflate operates on one object per request; split the selection by object",
        ));
    }
    for &f in parent_faces.faces() {
        c.work.step(1)?;
        if c.protected.contains(f) {
            return Err(edit_error(
                "edit_protected_overlap",
                "faces",
                format!(
                    "selection includes protected object {} face {} without an explicit permit; name its feature in parameters.permit to reshape it",
                    f.object, f.face
                ),
                1,
            ));
        }
    }
    let steps_before = c.work.steps();
    let current = c.map_selection(parent_faces)?;
    let current_bytes = current.allocated_bytes();
    let mut effect = Effect::new("inflate");
    effect.selected_faces = current.len() as u64;
    if c.realize_object(object)?.is_some() {
        let realized = *c.realized.last().expect("realization recorded");
        effect.realized_meshes.push(realized);
        c.work.admit(size_of::<RealizedMesh>() as u64)?;
    }
    let mesh_id = c.asset.objects[object].mesh;
    let transform = c.asset.objects[object].transform;

    // Per selected face: the smallest travel cap and the permits it touches.
    let n_sel = current.len();
    let mut face_cap = c.work.vec::<f64>(n_sel)?;
    let mut face_permits = c.work.vec::<u16>(n_sel)?;
    for &pf in parent_faces.faces() {
        c.work.step(1 + permits.len() as u64)?;
        let mut cap = p.max_displacement_mm;
        let mut mask = 0u16;
        for (i, permit) in permits.iter().enumerate() {
            if permit.faces.contains(pf) {
                cap = cap.min(permit.max_displacement_mm);
                mask |= 1 << i;
            }
        }
        face_cap.push(cap);
        face_permits.push(mask);
    }

    // Charges that outlive this kernel: `allowed` growth and realized meshes. The mapped
    // current set is this kernel's temporary.
    let retained_resident = c.work.resident_bytes().saturating_sub(current_bytes);
    let work = &mut c.work;
    let mut geometry = build_geometry(&c.asset.meshes[mesh_id], work, transform, &current)?;
    let groups = geometry.local.len();
    let n_faces = geometry.faces.len();
    for reason in geometry.pinned.iter().flatten() {
        effect.pin(reason, 1);
    }

    // World positions and caps per group.
    let mut orig_world = work.vec::<[f64; 3]>(groups)?;
    orig_world.extend(geometry.local.iter().map(|&q| world(&transform, q)));
    let mut cap = work.vec::<f64>(groups)?;
    cap.resize(groups, p.max_displacement_mm);
    let mut group_permits = work.vec::<u16>(groups)?;
    group_permits.resize(groups, 0);
    for (i, fg) in geometry.face_groups.iter().enumerate() {
        for &g in fg {
            cap[g as usize] = cap[g as usize].min(face_cap[i]);
            group_permits[g as usize] |= face_permits[i];
        }
    }

    // Area-weighted world vertex normals, then pin groups without one.
    let mut normal = work.vec::<[f64; 3]>(groups)?;
    normal.resize(groups, [0.0; 3]);
    let mut face_normal = work.vec::<[f64; 3]>(n_faces)?;
    for fg in &geometry.face_groups {
        work.step(1)?;
        let n = tri_normal(fg.map(|g| orig_world[g as usize]));
        face_normal.push(unit(n).unwrap_or([0.0; 3]));
        for &g in fg {
            normal[g as usize] = add(normal[g as usize], n);
        }
    }
    for g in 0..groups {
        match unit(normal[g]) {
            Some(u) => normal[g] = u,
            None => {
                if geometry.pinned[g].is_none() {
                    geometry.pinned[g] = Some("no_normal");
                    effect.pin("no_normal", 1);
                }
                normal[g] = [0.0; 3];
            }
        }
    }

    // Geodesic distance (world mm) from pinned groups, bounded by the falloff.
    let mut distance = work.vec::<f64>(groups)?;
    distance.resize(groups, f64::INFINITY);
    let mut heap = BinaryHeap::new();
    for g in 0..groups {
        if geometry.pinned[g].is_some() {
            distance[g] = 0.0;
            heap.push(HeapItem(0.0, g as u32));
        }
    }
    work.admit(bytes(geometry.nbrs.len() + groups, 16)?)?;
    while let Some(HeapItem(d, g)) = heap.pop() {
        work.step(1)?;
        if d > distance[g as usize] || d >= p.falloff_mm {
            continue;
        }
        let g = g as usize;
        for &n in &geometry.nbrs[geometry.nbr_start[g]..geometry.nbr_start[g + 1]] {
            let nd = d + norm(sub(orig_world[g], orig_world[n as usize]));
            if nd < distance[n as usize] {
                distance[n as usize] = nd;
                heap.push(HeapItem(nd, n));
            }
        }
    }
    drop(heap);
    let mut weight = work.vec::<f64>(groups)?;
    weight.extend((0..groups).map(|g| {
        if geometry.pinned[g].is_some() {
            0.0
        } else {
            smoothstep(distance[g] / p.falloff_mm)
        }
    }));
    let mut free = work.vec::<usize>(groups)?;
    free.extend((0..groups).filter(|&g| geometry.pinned[g].is_none()));
    if free.is_empty() {
        return Err(edit_error(
            "edit_no_change",
            "faces",
            format!(
                "every selected vertex group is pinned (pins: {:?}); select an interior region",
                effect.pins
            ),
            1,
        ));
    }
    // Sample faces: selected faces with a free corner. Core: every corner at full weight.
    let mut sample = work.vec::<usize>(n_faces)?;
    sample.extend((0..n_faces).filter(|&i| {
        unit(face_normal[i]).is_some()
            && geometry.face_groups[i]
                .iter()
                .any(|&g| geometry.pinned[g as usize].is_none())
    }));
    let core_face = |i: usize| {
        geometry.face_groups[i]
            .iter()
            .all(|&g| weight[g as usize] >= 1.0)
    };

    // Region of the object's mesh that rays can reach: the selection bounds grown by the
    // probe depth plus every possible travel.
    let probe = PROBE_DEPTH_FACTOR * p.min_wall_mm;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for w in &orig_world {
        for k in 0..3 {
            lo[k] = lo[k].min(w[k]);
            hi[k] = hi[k].max(w[k]);
        }
    }
    let margin = probe + 2.0 * p.max_displacement_mm + p.tolerance_mm;
    lo = lo.map(|v| v - margin);
    hi = hi.map(|v| v + margin);
    let mesh = geometry.mesh;
    let mut region = work.vec::<usize>(mesh.triangles.len())?;
    for (f, tri) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        let w = tri.map(|v| world(&transform, mesh.positions[v as usize]));
        let inside = (0..3).all(|k| {
            let a = w[0][k].min(w[1][k]).min(w[2][k]);
            let b = w[0][k].max(w[1][k]).max(w[2][k]);
            b >= lo[k] && a <= hi[k]
        });
        if inside {
            region.push(f);
        }
    }

    let mut current_world = work.vec::<[f64; 3]>(groups)?;
    current_world.extend_from_slice(&orig_world);
    // Accumulated world displacement per group, and this pass's constraint systems.
    let mut disp = work.vec::<[f64; 3]>(groups)?;
    disp.resize(groups, [0.0; 3]);
    let mut system = work.vec::<([[f64; 3]; 3], [f64; 3])>(groups)?;
    system.resize(groups, ([[0.0; 3]; 3], [0.0; 3]));
    let mut delta = work.vec::<[f64; 3]>(groups)?;
    delta.resize(groups, [0.0; 3]);
    let mut filled = work.vec::<[f64; 3]>(groups)?;
    filled.resize(groups, [0.0; 3]);
    let mut constrained = work.vec::<bool>(groups)?;
    constrained.resize(groups, false);
    let mut attenuation = work.vec::<f64>(groups)?;
    attenuation.resize(groups, 1.0);
    let mut next_disp = work.vec::<[f64; 3]>(groups)?;
    next_disp.resize(groups, [0.0; 3]);
    let mut next_world = work.vec::<[f64; 3]>(groups)?;
    next_world.extend_from_slice(&orig_world);
    let mut attenuated_groups = 0u64;
    let cos_limit = p.opposite_max_angle_deg.to_radians().cos();
    let short = |s: &Sample| matches!(s, Sample::Opposite { thickness, .. } if *thickness < p.min_wall_mm - p.tolerance_mm);

    let mut before: Vec<Sample> = Vec::new();
    let mut samples: Vec<Sample>;
    let mut passes = 0u32;
    let mut index_faces = 0u64;
    loop {
        samples = measure(
            work,
            &geometry,
            &region,
            &current_world,
            &sample,
            &face_normal,
            probe,
            cos_limit,
            &mut index_faces,
        )?;
        if passes == 0 {
            before = samples.clone();
            if !samples.iter().any(short) {
                return Err(edit_error(
                    "edit_no_change",
                    "faces",
                    format!(
                        "no qualified sample of the selection is below min_wall_mm {} (thinnest {}); nothing to thicken",
                        p.min_wall_mm,
                        fmt_opt(samples.iter().filter_map(thickness).reduce(f64::min))
                    ),
                    1,
                ));
            }
        }
        let core_short = sample
            .iter()
            .zip(&samples)
            .zip(&before)
            .any(|((&i, s), b)| {
                core_face(i)
                    && thickness(b).is_some()
                    && conservative(s).is_some_and(|(t, _)| t < p.min_wall_mm - p.tolerance_mm)
            });
        if passes == p.max_passes || (passes > 0 && !core_short) {
            break;
        }
        passes += 1;
        // Each short face asks its plane to move outward by its remaining deficit (halved when
        // the opposite wall also moves). A free vertex takes the minimum-norm least-squares
        // displacement satisfying its short incident planes (area weighted): a mitred offset
        // that moves only along constrained directions, so rims and ends do not grow.
        for e in system.iter_mut() {
            *e = ([[0.0; 3]; 3], [0.0; 3]);
        }
        constrained.iter_mut().for_each(|c| *c = false);
        for ((&i, s), b) in sample.iter().zip(&samples).zip(&before) {
            // A qualified reading drives growth; an oblique one only for a face that was a
            // qualified wall before the edit (its conservative plane distance).
            let Some((thickness, movable)) = (match s {
                Sample::Opposite { .. } => conservative(s),
                Sample::Uncertain(Uncertain::Oblique(..)) if thickness(b).is_some() => {
                    conservative(s)
                }
                _ => None,
            }) else {
                continue;
            };
            // Transition faces are attenuated on purpose; after the first pass only core
            // faces ask for more, so later passes do not overshoot the core through smoothing.
            if thickness >= p.min_wall_mm || (passes > 1 && !core_face(i)) {
                continue;
            }
            let deficit = p.min_wall_mm - thickness;
            let face_need = if movable { 0.5 * deficit } else { deficit };
            let corners = geometry.face_groups[i].map(|g| current_world[g as usize]);
            let area_normal = tri_normal(corners);
            let Some(n) = unit(area_normal) else {
                continue;
            };
            let area = 0.5 * norm(area_normal);
            for &g in &geometry.face_groups[i] {
                let g = g as usize;
                if geometry.pinned[g].is_some() {
                    continue;
                }
                let (m, b) = &mut system[g];
                for r in 0..3 {
                    for k in 0..3 {
                        m[r][k] += area * n[r] * n[k];
                    }
                    b[r] += area * face_need * n[r];
                }
                constrained[g] = true;
            }
        }
        work.step(groups as u64 * 64)?;
        for &g in &free {
            delta[g] = if constrained[g] {
                min_norm_solve(&system[g].0, system[g].1)
            } else {
                [0.0; 3]
            };
        }
        // Smooth this pass's displacement field over the free edge graph. Neighbours whose
        // vertex normals differ by 60 degrees or more, or whose displacements oppose (the two
        // faces of a thin rim or corner), do not mix; unconstrained vertices (uncertain or already thick faces
        // around them) take their neighbours' weighted mean, so a measurement gap does not
        // leave a dimple and dense organic meshes do not fold.
        for _ in 0..p.smoothing_iterations {
            work.step(geometry.nbrs.len() as u64 + groups as u64)?;
            for &g in &free {
                let own = if constrained[g] { 1.0 } else { 0.0 };
                let mut total = scale(delta[g], own);
                let mut weights = own;
                for &q in &geometry.nbrs[geometry.nbr_start[g]..geometry.nbr_start[g + 1]] {
                    let q = q as usize;
                    if geometry.pinned[q].is_some() {
                        continue;
                    }
                    let mut w = ((dot(normal[g], normal[q]) - SMOOTH_MIN_COSINE)
                        / (1.0 - SMOOTH_MIN_COSINE))
                        .max(0.0);
                    // Opposing displacements (the two walls of one thin feature meeting at
                    // a rim or corner) never average each other away.
                    let (a, b) = (norm(delta[g]), norm(delta[q]));
                    if a > 0.0 && b > 0.0 {
                        w *= (dot(delta[g], delta[q]) / (a * b)).max(0.0);
                    }
                    total = add(total, scale(delta[q], w));
                    weights += w;
                }
                filled[g] = if weights > 0.0 {
                    scale(total, 1.0 / weights)
                } else {
                    delta[g]
                };
            }
            for &g in &free {
                delta[g] = filled[g];
            }
        }
        // Apply this pass. A concave crease tighter than the offset folds: faces that would
        // turn over halve their corners' increment (then drop it) and the pass is retried, so
        // the fold becomes a local shortfall that the gate measures instead of a broken mesh.
        attenuation.iter_mut().for_each(|a| *a = 1.0);
        let mut attempt = 0u32;
        loop {
            for &g in &free {
                let mut d = add(disp[g], scale(delta[g], weight[g] * attenuation[g]));
                let length = norm(d);
                if length > cap[g] {
                    d = scale(d, cap[g] / length);
                }
                next_disp[g] = if d.iter().all(|v| v.is_finite()) { d } else { disp[g] };
                next_world[g] = if bits(next_disp[g]) == bits(disp[g]) {
                    current_world[g]
                } else {
                    let local = inverse_linear(&transform, next_disp[g])?;
                    let moved = add(geometry.local[g], local);
                    if !moved.iter().all(|v| v.is_finite()) {
                        return Err(edit_error(
                            "edit_nonfinite_offset",
                            "max_displacement_mm",
                            "inflate produced a nonfinite position",
                            1,
                        ));
                    }
                    world(&transform, moved)
                };
            }
            work.step(n_faces as u64)?;
            let mut folded = 0u64;
            for fg in &geometry.face_groups {
                if fg.iter().all(|&g| bits(next_world[g as usize]) == bits(current_world[g as usize])) {
                    continue;
                }
                let b = tri_normal(fg.map(|g| orig_world[g as usize]));
                let a = tri_normal(fg.map(|g| next_world[g as usize]));
                if norm(a).is_finite() && norm(a) > 0.0 && dot(a, b) > 0.0 {
                    continue;
                }
                folded += 1;
                for &g in fg {
                    let g = g as usize;
                    if geometry.pinned[g].is_none() && attenuation[g] > 0.0 {
                        if attenuation[g] == 1.0 {
                            attenuated_groups += 1;
                        }
                        attenuation[g] = if attempt + 1 >= MAX_FOLD_RELAXATIONS {
                            0.0
                        } else {
                            0.5 * attenuation[g]
                        };
                    }
                }
            }
            if folded == 0 {
                break;
            }
            attempt += 1;
            if attempt > 2 * MAX_FOLD_RELAXATIONS {
                // Every folding corner already has no increment in this pass: the fold is
                // not this pass's doing (unreachable while the previous state was unfolded).
                return Err(edit_error(
                    "edit_local_foldover",
                    "faces",
                    format!("{folded} faces fold over even without this pass's increment"),
                    1,
                ));
            }
        }
        for &g in &free {
            disp[g] = next_disp[g];
            current_world[g] = next_world[g];
        }
    }
    let after = samples;
    let moved = |g: usize| disp[g] != [0.0; 3];
    let capped = free
        .iter()
        .filter(|&&g| norm(disp[g]) >= cap[g] * (1.0 - 1e-12))
        .count() as u64;

    // Fold-over: every selected face with a moved corner keeps a positive world orientation.
    for (i, fg) in geometry.face_groups.iter().enumerate() {
        work.step(1)?;
        if fg
            .iter()
            .all(|&g| bits(current_world[g as usize]) == bits(orig_world[g as usize]))
        {
            continue;
        }
        let b = tri_normal(fg.map(|g| orig_world[g as usize]));
        let a = tri_normal(fg.map(|g| current_world[g as usize]));
        if !(norm(a).is_finite() && norm(a) > 0.0 && dot(a, b) > 0.0) {
            return Err(edit_error(
                "edit_local_foldover",
                "faces",
                format!(
                    "object {object} face {} folds over or degenerates after inflation (area-normal before {:?}, after {:?})",
                    geometry.faces[i], b, a
                ),
                1,
            ));
        }
    }

    // Report on the same sample set before and after.
    let positions: Vec<usize> = (0..sample.len()).collect();
    let in_core = |k: usize| core_face(sample[k]);
    let in_transition = |k: usize| !core_face(sample[k]);
    let core_before = stats(&before, &positions, in_core, p);
    let core_after = stats(&after, &positions, in_core, p);
    let transition_before = stats(&before, &positions, in_transition, p);
    let transition_after = stats(&after, &positions, in_transition, p);
    let tracked = |k: usize| in_core(k) && thickness(&before[k]).is_some();
    let projected_reaches = |s: &Sample| {
        matches!(s, Sample::Uncertain(Uncertain::Oblique(d, _)) if *d >= p.min_wall_mm - p.tolerance_mm)
    };
    let mut gate = GateStats::default();
    for &k in &positions {
        let after_t = thickness(&after[k]);
        if tracked(k) {
            gate.tracked += 1;
            match after_t {
                // Deeper than the probe (twice the wall) is thick enough.
                None if after[k] == Sample::Clear => gate.reached += 1,
                // An oblique exit wall whose plane is at least the wall away bounds the
                // wall from below; it verifies the sample conservatively.
                None if projected_reaches(&after[k]) => {
                    gate.reached += 1;
                    gate.reached_by_projection += 1;
                }
                // A nearer oblique plane is a conservative short reading.
                None if conservative(&after[k]).is_some() => {
                    let (t, _) = conservative(&after[k]).expect("checked");
                    gate.min_after_mm = Some(gate.min_after_mm.map_or(t, |m: f64| m.min(t)));
                    gate.below_min_wall += 1;
                    gate.below_by_projection += 1;
                }
                None => gate.lost_qualification += 1,
                Some(t) => {
                    gate.min_after_mm = Some(gate.min_after_mm.map_or(t, |m: f64| m.min(t)));
                    if short(&after[k]) {
                        gate.below_min_wall += 1;
                    } else {
                        gate.reached += 1;
                    }
                }
            }
        } else if in_core(k) && short(&after[k]) {
            gate.newly_short += 1;
        }
    }
    let mut max_disp = 0.0_f64;
    let mut permitted: Vec<PermitReport> = permits
        .iter()
        .map(|permit| PermitReport {
            feature: permit.name.to_string(),
            declared_max_displacement_mm: permit.max_displacement_mm,
            moved_groups: 0,
            measured_max_displacement_mm: 0.0,
        })
        .collect();
    for &g in &free {
        let travel = norm(sub(current_world[g], orig_world[g]));
        max_disp = max_disp.max(travel);
        for (i, report) in permitted.iter_mut().enumerate() {
            if group_permits[g] & (1 << i) != 0 && moved(g) {
                report.moved_groups += 1;
                report.measured_max_displacement_mm =
                    report.measured_max_displacement_mm.max(travel);
            }
        }
    }
    // Measured travel, not the requested one, is bounded (rounding of the transform only).
    for (report, permit) in permitted.iter().zip(permits) {
        if report.measured_max_displacement_mm > permit.max_displacement_mm * (1.0 + 1e-9) {
            return Err(edit_error(
                "edit_displacement_exceeded",
                "permit.max_displacement_mm",
                format!(
                    "permitted feature {} moved {:.6} mm, above its bound {:.6} mm",
                    permit.name, report.measured_max_displacement_mm, permit.max_displacement_mm
                ),
                1,
            ));
        }
    }
    if max_disp > p.max_displacement_mm * (1.0 + 1e-9) {
        return Err(edit_error(
            "edit_displacement_exceeded",
            "max_displacement_mm",
            format!(
                "measured travel {max_disp:.6} mm exceeds max_displacement_mm {:.6}",
                p.max_displacement_mm
            ),
            1,
        ));
    }
    let centroid = |i: usize, w: &[[f64; 3]]| -> [f64; 3] {
        let g = geometry.face_groups[i];
        std::array::from_fn(|k| {
            (w[g[0] as usize][k] + w[g[1] as usize][k] + w[g[2] as usize][k]) / 3.0
        })
    };
    let located = |k: usize| {
        let i = sample[k];
        LocatedSample {
            face: FaceRef {
                object,
                mesh: mesh_id,
                face: geometry.faces[i],
            },
            world_mm: centroid(i, &orig_world),
            normal: face_normal[i],
            before_mm: thickness(&before[k]),
            after_mm: thickness(&after[k]),
            displacement_mm: norm(sub(centroid(i, &current_world), centroid(i, &orig_world))),
            core: core_face(i),
        }
    };
    let thinnest = |set: &[Sample]| -> Vec<LocatedSample> {
        let mut order: Vec<usize> = positions
            .iter()
            .copied()
            .filter(|&k| thickness(&set[k]).is_some())
            .collect();
        order.sort_by(|&a, &b| {
            thickness(&set[a])
                .unwrap()
                .total_cmp(&thickness(&set[b]).unwrap())
                .then(a.cmp(&b))
        });
        order.into_iter().take(MAX_REPORT_EXAMPLES).map(located).collect()
    };
    let thinnest_before = thinnest(&before);
    let thinnest_after = thinnest(&after);
    let thinnest_core_after = positions
        .iter()
        .copied()
        .filter(|&k| tracked(k) && thickness(&after[k]).is_some())
        .min_by(|&a, &b| {
            thickness(&after[a])
                .unwrap()
                .total_cmp(&thickness(&after[b]).unwrap())
                .then(a.cmp(&b))
        })
        .map(located);
    let lost_after: Vec<(LocatedSample, String)> = positions
        .iter()
        .copied()
        .filter(|&k| {
            tracked(k)
                && matches!(
                    after[k],
                    Sample::Uncertain(Uncertain::Entered | Uncertain::Numerical)
                )
        })
        .take(MAX_REPORT_EXAMPLES)
        .map(|k| {
            let why = match after[k] {
                Sample::Uncertain(Uncertain::Entered) => "entered",
                Sample::Uncertain(Uncertain::Oblique(..)) => "oblique",
                _ => "numerical",
            };
            (located(k), why.to_string())
        })
        .collect();
    let report = InflateReport {
        schema: INFLATE_REPORT_SCHEMA.into(),
        estimator: "one ray per selected face from its centroid along the inward face normal; local bounded estimate on the candidate (no whole-model thickness map)".into(),
        min_wall_mm: p.min_wall_mm,
        tolerance_mm: p.tolerance_mm,
        probe_depth_mm: probe,
        falloff_mm: p.falloff_mm,
        max_displacement_mm: p.max_displacement_mm,
        passes,
        groups: groups as u64,
        free_groups: free.len() as u64,
        sample_faces: sample.len() as u64,
        core_faces: positions.iter().filter(|&&k| in_core(k)).count() as u64,
        transition_faces: positions.iter().filter(|&&k| in_transition(k)).count() as u64,
        index_faces,
        capped_groups: capped,
        fold_attenuated_groups: attenuated_groups,
        gate,
        core_before,
        core_after,
        transition_before,
        transition_after,
        max_world_displacement_mm: max_disp,
        permitted,
        thinnest_before,
        thinnest_after,
        thinnest_core_after,
        lost_after,
        min_wall_source: None,
    };

    // Stage and apply writes: every selected corner of a moved group.
    let mut writes: Vec<(u32, [f64; 3])> = Vec::new();
    let write_bytes = bytes(n_faces * 3, size_of::<(u32, [f64; 3])>())?;
    work.admit(write_bytes)?;
    writes
        .try_reserve_exact(n_faces * 3)
        .map_err(|_| budget("allocation"))?;
    let mut new_local = work.vec::<[f64; 3]>(groups)?;
    for g in 0..groups {
        new_local.push(if moved(g) {
            add(geometry.local[g], inverse_linear(&transform, disp[g])?)
        } else {
            geometry.local[g]
        });
    }
    let moved_groups = (0..groups)
        .filter(|&g| bits(new_local[g]) != bits(geometry.local[g]))
        .count() as u64;
    let mut changed_faces = 0u64;
    for (i, &f) in geometry.faces.iter().enumerate() {
        work.step(1)?;
        let mut changed = false;
        for (k, &v) in mesh.triangles[f].iter().enumerate() {
            let g = geometry.face_groups[i][k] as usize;
            if bits(new_local[g]) != bits(geometry.local[g]) {
                writes.push((v, new_local[g]));
                changed = true;
            }
        }
        changed_faces += u64::from(changed);
    }
    writes.sort_unstable_by_key(|w| w.0);
    writes.dedup_by_key(|w| w.0);
    let example_face = geometry.faces.first().copied();
    drop(geometry);
    let positions = &mut c.asset.meshes[mesh_id].positions;
    for &(v, q) in &writes {
        positions[v as usize] = q;
    }
    effect.moved_groups = moved_groups;
    effect.moved_vertices = writes.len() as u64;
    effect.max_world_displacement_mm = max_disp;
    effect.iterations = passes;
    effect.add_object(object);
    if c.asset.meshes[mesh_id].corner_normals.is_some() {
        effect.stale_authored_normals += changed_faces;
    }
    if let Some(face) = example_face {
        let max_examples = c.work.limits().max_examples;
        effect.note(
            max_examples,
            EditExample {
                kind: "inflated_region".into(),
                parent_face: Some(parent_faces.faces()[0]),
                face: Some(FaceRef {
                    object,
                    mesh: mesh_id,
                    face,
                }),
                detail: format!(
                    "{} free groups, {} moved, {} passes, core min {} -> {} mm",
                    report.free_groups,
                    moved_groups,
                    passes,
                    fmt_opt(report.core_before.min_mm),
                    fmt_opt(report.core_after.min_mm)
                ),
            },
        );
    }
    drop(current);
    // Release every transient charge of this kernel, keeping the retained candidate data.
    let transient = c.work.resident_bytes().saturating_sub(retained_resident);
    c.work.release(transient);
    effect.work_steps = c.work.steps() - steps_before;
    effect.peak_bytes = c.work.peak_bytes();
    Ok(InflateResult { effect, report })
}

/// The thickness goal, judged by the caller only after the candidate passed its mandatory
/// geometry checks (a collision is reported as the collision, not as a thickness reading).
pub fn inflate_gate(report: &InflateReport) -> ModelResult<()> {
    let g = &report.gate;
    if g.tracked == 0 {
        return Err(edit_error(
            "edit_thickness_unmeasured",
            "faces",
            format!(
                "no qualified thickness sample in the full-weight core before the edit ({} core faces, {} transition); select beyond the thin area by at least falloff_mm {}",
                report.core_faces, report.transition_faces, report.falloff_mm
            ),
            1,
        ));
    }
    if g.below_min_wall > 0 || g.lost_qualification > 0 {
        let worst = report.thinnest_core_after.clone();
        let after_min = g.min_after_mm.unwrap_or(f64::NAN);
        return Err(edit_error(
            "edit_thickness_shortfall",
            "min_wall_mm",
            format!(
                "{} of {} tracked core samples stay below min_wall_mm {} and {} lost their qualified reading after {} passes (before: {} below, min {}, median {}); thinnest {:.4} mm (shortfall {:.4} mm){}; {} groups reached their displacement cap {} mm",
                g.below_min_wall,
                g.tracked,
                report.min_wall_mm,
                g.lost_qualification,
                report.passes,
                report.core_before.below_min_wall,
                fmt_opt(report.core_before.min_mm),
                fmt_opt(report.core_before.median_mm),
                after_min,
                report.min_wall_mm - after_min,
                worst
                    .map(|s| format!(
                        " at world [{:.3}, {:.3}, {:.3}] face {} (before {})",
                        s.world_mm[0],
                        s.world_mm[1],
                        s.world_mm[2],
                        s.face.face,
                        fmt_opt(s.before_mm)
                    ))
                    .unwrap_or_default(),
                report.capped_groups,
                report.max_displacement_mm
            ) + &report
                .lost_after
                .first()
                .map(|(s, why)| {
                    format!(
                        "; first unverified sample ({why}) at world [{:.3}, {:.3}, {:.3}] face {} (before {})",
                        s.world_mm[0],
                        s.world_mm[1],
                        s.world_mm[2],
                        s.face.face,
                        fmt_opt(s.before_mm)
                    )
                })
                .unwrap_or_default(),
            1,
        ));
    }
    Ok(())
}

fn fmt_opt(v: Option<f64>) -> String {
    v.map_or_else(|| "none".into(), |x| format!("{x:.4}"))
}

/// A qualified thickness, or an oblique reading's conservative plane distance.
fn conservative(s: &Sample) -> Option<(f64, bool)> {
    match *s {
        Sample::Opposite { thickness, movable } => Some((thickness, movable)),
        Sample::Uncertain(Uncertain::Oblique(d, movable)) => Some((d, movable)),
        _ => None,
    }
}

fn thickness(s: &Sample) -> Option<f64> {
    match s {
        Sample::Opposite { thickness, .. } => Some(*thickness),
        _ => None,
    }
}

fn stats(
    samples: &[Sample],
    positions: &[usize],
    filter: impl Fn(usize) -> bool,
    p: &InflateParams,
) -> ThicknessStats {
    let mut s = ThicknessStats::default();
    let mut values = Vec::new();
    for &k in positions.iter().filter(|&&k| filter(k)) {
        s.samples += 1;
        match samples[k] {
            Sample::Opposite { thickness, .. } => {
                s.qualified += 1;
                values.push(thickness);
                if thickness < p.min_wall_mm - p.tolerance_mm {
                    s.below_min_wall += 1;
                }
            }
            Sample::Clear => s.clear += 1,
            Sample::Uncertain(Uncertain::Entered) => s.uncertain_entered += 1,
            Sample::Uncertain(Uncertain::Oblique(..)) => s.uncertain_oblique += 1,
            Sample::Uncertain(Uncertain::Numerical) => s.uncertain_numerical += 1,
        }
    }
    values.sort_by(f64::total_cmp);
    if !values.is_empty() {
        s.min_mm = values.first().copied();
        s.max_mm = values.last().copied();
        s.median_mm = Some(values[values.len() / 2]);
    }
    s
}

/// Group the selection by exact position and pin every group that is not an interior vertex
/// of a closed manifold selected fan.
fn build_geometry<'m>(
    mesh: &'m Mesh,
    work: &mut super::Work,
    transform: Matrix4,
    current: &FaceSet,
) -> ModelResult<Geometry<'m>> {
    let n = current.len();
    let bound = n.checked_mul(3).ok_or_else(|| budget("max_bytes"))?;
    if bound > u32::MAX as usize {
        return Err(budget("max_bytes"));
    }
    let mut faces = work.vec::<usize>(n)?;
    faces.extend(current.faces().iter().map(|f| f.face));
    work.admit(bytes(bound, 96)?)?;
    let mut ids: HashMap<[u64; 3], u32> = HashMap::new();
    ids.try_reserve(bound).map_err(|_| budget("allocation"))?;
    let mut local = work.vec::<[f64; 3]>(bound)?;
    let mut face_groups = work.vec::<[u32; 3]>(n)?;
    let mut corners = work.vec::<Corner>(bound)?;
    let mut edges = work.vec::<Edge>(bound)?;
    for (i, &f) in faces.iter().enumerate() {
        work.step(4)?;
        let tri = *mesh
            .triangles
            .get(f)
            .ok_or_else(|| invalid("faces", "face is out of range"))?;
        let mut g = [0u32; 3];
        for k in 0..3 {
            let q = *mesh
                .positions
                .get(tri[k] as usize)
                .ok_or_else(|| invalid("faces", "vertex is out of range"))?;
            if !q.iter().all(|v| v.is_finite()) {
                return Err(invalid("faces", "selected position is nonfinite"));
            }
            let id = *ids.entry(key(q)).or_insert_with(|| {
                local.push(q);
                (local.len() - 1) as u32
            });
            g[k] = id;
            corners.push(Corner {
                group: id,
                sel: i as u32,
            });
        }
        face_groups.push(g);
        if g[0] != g[1] && g[1] != g[2] && g[0] != g[2] {
            for (a, b) in [(g[0], g[1]), (g[1], g[2]), (g[2], g[0])] {
                edges.push(Edge {
                    a: a.min(b),
                    b: a.max(b),
                    sel: i as u32,
                });
            }
        }
    }
    let groups = local.len();
    let mut pinned: Vec<Option<&'static str>> = work.vec(groups)?;
    pinned.resize(groups, None);
    // Collapsed or zero-area selected faces pin their corners.
    for (i, g) in face_groups.iter().enumerate() {
        let degenerate = g[0] == g[1] || g[1] == g[2] || g[0] == g[2] || {
            let w = g.map(|x| world(&transform, local[x as usize]));
            unit(tri_normal(w)).is_none()
        };
        if degenerate {
            let _ = i;
            for &x in g {
                pinned[x as usize].get_or_insert("degenerate");
            }
        }
    }
    // Same-position corners of unselected faces fix the group (STL soup seams included).
    for (f, tri) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        if faces.binary_search(&f).is_ok() {
            continue;
        }
        for &v in tri {
            if let Some(&g) = ids.get(&key(mesh.positions[v as usize])) {
                pinned[g as usize] = Some("boundary");
            }
        }
    }
    work.step(edges.len() as u64 * 20 + corners.len() as u64 * 20)?;
    corners.sort_unstable_by_key(|c| (c.group, c.sel));
    edges.sort_unstable_by_key(|e| (e.a, e.b, e.sel));
    let corner_at = |corners: &[Corner], g: u32, sel: u32| -> Option<u32> {
        corners
            .binary_search_by(|c| (c.group, c.sel).cmp(&(g, sel)))
            .ok()
            .map(|i| i as u32)
    };
    let mut fan = work.vec::<u32>(corners.len())?;
    fan.extend(0..corners.len() as u32);
    let mut unique = work.vec::<(u32, u32)>(edges.len())?;
    let mut e = 0;
    while e < edges.len() {
        work.step(1)?;
        let first = e;
        while e < edges.len() && (edges[e].a, edges[e].b) == (edges[first].a, edges[first].b) {
            e += 1;
        }
        let (a, b) = (edges[first].a, edges[first].b);
        unique.push((a, b));
        match e - first {
            1 => {
                pinned[a as usize].get_or_insert("open_edge");
                pinned[b as usize].get_or_insert("open_edge");
            }
            2 => {
                for g in [a, b] {
                    match (
                        corner_at(&corners, g, edges[first].sel),
                        corner_at(&corners, g, edges[first + 1].sel),
                    ) {
                        (Some(x), Some(y)) => join(&mut fan, x, y),
                        _ => {
                            pinned[g as usize].get_or_insert("nonmanifold");
                        }
                    }
                }
            }
            _ => {
                pinned[a as usize].get_or_insert("nonmanifold");
                pinned[b as usize].get_or_insert("nonmanifold");
            }
        }
    }
    // A free group's corners form one closed fan.
    let mut lo = 0;
    while lo < corners.len() {
        let g = corners[lo].group;
        let hi = lo + corners[lo..].partition_point(|c| c.group == g);
        if pinned[g as usize].is_none() {
            let r = root(&mut fan, lo as u32);
            if (lo + 1..hi).any(|i| root(&mut fan, i as u32) != r) {
                pinned[g as usize] = Some("multi_fan");
            }
        }
        lo = hi;
    }
    drop(fan);
    drop(corners);
    drop(edges);
    // Neighbour CSR from unique edges.
    let mut degree = work.vec::<usize>(groups + 1)?;
    degree.resize(groups + 1, 0);
    for &(a, b) in &unique {
        degree[a as usize + 1] += 1;
        degree[b as usize + 1] += 1;
    }
    for g in 0..groups {
        degree[g + 1] += degree[g];
    }
    work.admit(bytes(groups + 1, size_of::<usize>())?)?;
    let mut fill = degree.clone();
    let mut nbrs = work.vec::<u32>(degree[groups])?;
    nbrs.resize(degree[groups], 0);
    for &(a, b) in &unique {
        nbrs[fill[a as usize]] = b;
        fill[a as usize] += 1;
        nbrs[fill[b as usize]] = a;
        fill[b as usize] += 1;
    }
    Ok(Geometry {
        mesh,
        transform,
        faces,
        ids,
        local,
        pinned,
        face_groups,
        nbr_start: degree,
        nbrs,
    })
}

/// One ray per sample face, from its current centroid along its current inward normal,
/// against a world index of the reachable region with the current (possibly moved) groups.
#[allow(clippy::too_many_arguments)]
fn measure(
    work: &mut super::Work,
    geometry: &Geometry<'_>,
    region: &[usize],
    current_world: &[[f64; 3]],
    sample: &[usize],
    original_normal: &[[f64; 3]],
    probe: f64,
    cos_limit: f64,
    index_faces: &mut u64,
) -> ModelResult<Vec<Sample>> {
    let mesh = geometry.mesh;
    let t = geometry.transform;
    let n = region.len();
    let mut positions = Vec::new();
    let mut triangles = Vec::new();
    let staged = bytes(n, 3 * size_of::<[f64; 3]>() + size_of::<[u32; 3]>() + 8)?;
    work.admit(staged)?;
    positions
        .try_reserve_exact(n * 3)
        .map_err(|_| budget("allocation"))?;
    triangles
        .try_reserve_exact(n)
        .map_err(|_| budget("allocation"))?;
    for (i, &f) in region.iter().enumerate() {
        work.step(1)?;
        for &v in &mesh.triangles[f] {
            let q = mesh.positions[v as usize];
            let w = match geometry.ids.get(&key(q)) {
                Some(&g) => current_world[g as usize],
                None => world(&t, q),
            };
            positions.push(w);
        }
        let b = (i * 3) as u32;
        triangles.push([b, b + 1, b + 2]);
    }
    let sub_mesh = Mesh {
        id: "inflate-region".into(),
        positions,
        triangles,
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
        face_materials: vec![None; n],
    };
    let asset = ModelAsset {
        meshes: vec![sub_mesh],
        objects: vec![ModelObject {
            id: "inflate-region".into(),
            name: "inflate-region".into(),
            mesh: 0,
            transform: IDENTITY,
        }],
        materials: vec![],
        textures: vec![],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: vec![],
    };
    let limits = SpatialLimits {
        max_bytes: work.remaining_bytes(),
        max_elapsed_ms: work.remaining_ms().max(1),
        cancellation: work.limits().cancellation.clone(),
        ..SpatialLimits::default()
    };
    let (built, stats) = SpatialIndex::build_observed(&asset, &limits);
    work.step(stats.node_visits + stats.candidate_tests)?;
    let index = built?;
    let index_bytes = index.allocated_bytes();
    work.admit(index_bytes)?;
    *index_faces = n as u64;
    let is_selected = |f: usize| geometry.faces.binary_search(&f).is_ok();
    let cast = |work: &mut super::Work,
                    origin: [f64; 3],
                    dir: [f64; 3]|
     -> ModelResult<Sample> {
        let ray_limits = SpatialLimits {
            max_elapsed_ms: work.remaining_ms().max(1),
            ..limits.clone()
        };
        let (result, stats) = index.ray_hits_clipped_observed(
            origin,
            dir,
            RAY_NEAR_MM,
            probe,
            MAX_RAY_HITS,
            &[],
            &ray_limits,
        );
        work.step(1 + stats.node_visits + stats.candidate_tests)?;
        let hits = match result {
            Ok(hits) => hits,
            Err(e) if e.code == "spatial_numerical_ambiguity" => {
                return Ok(Sample::Uncertain(Uncertain::Numerical));
            }
            Err(e) => return Err(e),
        };
        let Some(first) = hits.first() else {
            return Ok(Sample::Clear);
        };
        let tri = index
            .triangle(first.face)
            .ok_or_else(|| invalid("faces", "ray hit an unknown region face"))?;
        let Some(hit_normal) = unit(tri_normal(tri.positions)) else {
            return Ok(Sample::Uncertain(Uncertain::Numerical));
        };
        let c = dot(hit_normal, dir);
        let f = region[first.face.face];
        // The opposite wall moves when it is selected and has a free corner; it then covers
        // its own half of the deficit (attenuated with it in the transition).
        let movable = is_selected(f) && {
            let tri = mesh.triangles[f];
            tri.iter().any(|&v| {
                geometry
                    .ids
                    .get(&key(mesh.positions[v as usize]))
                    .is_some_and(|&q| geometry.pinned[q as usize].is_none())
            })
        };
        Ok(if c >= cos_limit {
            Sample::Opposite {
                thickness: first.distance_mm,
                movable,
            }
        } else if c <= 0.0 {
            Sample::Uncertain(Uncertain::Entered)
        } else {
            Sample::Uncertain(Uncertain::Oblique(first.distance_mm * c, movable))
        })
    };
    let mut out = work.vec::<Sample>(sample.len())?;
    for &i in sample {
        work.check()?;
        let corners = geometry.face_groups[i].map(|g| current_world[g as usize]);
        let origin: [f64; 3] =
            std::array::from_fn(|k| (corners[0][k] + corners[1][k] + corners[2][k]) / 3.0);
        let current = unit(tri_normal(corners));
        let mut reading = match current {
            Some(outward) => cast(work, origin, scale(outward, -1.0))?,
            None => Sample::Uncertain(Uncertain::Numerical),
        };
        // A moved face may tilt; when its own normal no longer gives a qualified reading,
        // the wall is re-measured along the direction it was measured in before the edit.
        if matches!(reading, Sample::Uncertain(_))
            && current.is_none_or(|n| bits(n) != bits(original_normal[i]))
            && unit(original_normal[i]).is_some()
        {
            let again = cast(work, origin, scale(original_normal[i], -1.0))?;
            if !matches!(again, Sample::Uncertain(_)) {
                reading = again;
            }
        }
        out.push(reading);
    }
    drop(index);
    drop(asset);
    work.release(index_bytes + staged);
    Ok(out)
}

/// Minimum-norm least-squares solution of the symmetric positive semidefinite `m x = b`,
/// ignoring eigen-directions weaker than `PLANE_RANK_CUTOFF` of the strongest (Jacobi).
fn min_norm_solve(m: &[[f64; 3]; 3], b: [f64; 3]) -> [f64; 3] {
    let mut a = *m;
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..32 {
        let off = a[0][1].abs() + a[0][2].abs() + a[1][2].abs();
        let scale_ = a[0][0].abs() + a[1][1].abs() + a[2][2].abs();
        if !(off > 1e-15 * scale_) {
            break;
        }
        for (p, q) in [(0usize, 1usize), (0, 2), (1, 2)] {
            if a[p][q] == 0.0 {
                continue;
            }
            let theta = (a[q][q] - a[p][p]) / (2.0 * a[p][q]);
            let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
            let t = if theta == 0.0 { 1.0 } else { t };
            let c = 1.0 / (t * t + 1.0).sqrt();
            let s = t * c;
            for k in 0..3 {
                let (akp, akq) = (a[k][p], a[k][q]);
                a[k][p] = c * akp - s * akq;
                a[k][q] = s * akp + c * akq;
            }
            for k in 0..3 {
                let (apk, aqk) = (a[p][k], a[q][k]);
                a[p][k] = c * apk - s * aqk;
                a[q][k] = s * apk + c * aqk;
            }
            for row in v.iter_mut() {
                let (vp, vq) = (row[p], row[q]);
                row[p] = c * vp - s * vq;
                row[q] = s * vp + c * vq;
            }
        }
    }
    let eig = [a[0][0], a[1][1], a[2][2]];
    let largest = eig.iter().fold(0.0_f64, |m, &e| m.max(e));
    if !(largest > 0.0 && largest.is_finite()) {
        return [0.0; 3];
    }
    let mut x = [0.0; 3];
    for k in 0..3 {
        if eig[k] <= PLANE_RANK_CUTOFF * largest {
            continue;
        }
        let e = [v[0][k], v[1][k], v[2][k]];
        let coefficient = dot(e, b) / eig[k];
        x = add(x, scale(e, coefficient));
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f64; 3], b: [f64; 3]) -> bool {
        (0..3).all(|k| (a[k] - b[k]).abs() < 1e-12)
    }
    fn system(planes: &[([f64; 3], f64)]) -> ([[f64; 3]; 3], [f64; 3]) {
        let mut m = [[0.0; 3]; 3];
        let mut b = [0.0; 3];
        for &(n, need) in planes {
            for r in 0..3 {
                for k in 0..3 {
                    m[r][k] += n[r] * n[k];
                }
                b[r] += need * n[r];
            }
        }
        (m, b)
    }

    #[test]
    fn one_plane_moves_only_along_its_normal() {
        let (m, b) = system(&[([1.0, 0.0, 0.0], 0.3), ([1.0, 0.0, 0.0], 0.3)]);
        assert!(close(min_norm_solve(&m, b), [0.3, 0.0, 0.0]));
    }

    #[test]
    fn a_box_corner_meets_all_three_offset_planes() {
        let (m, b) = system(&[
            ([1.0, 0.0, 0.0], 0.3),
            ([0.0, 1.0, 0.0], 0.1),
            ([0.0, 0.0, 1.0], 0.2),
        ]);
        assert!(close(min_norm_solve(&m, b), [0.3, 0.1, 0.2]));
        // A rotated corner: the planes are met exactly, whatever the frame.
        let (c, s) = (0.6_f64, 0.8_f64);
        let (m, b) = system(&[([c, s, 0.0], 0.3), ([-s, c, 0.0], 0.1)]);
        let x = min_norm_solve(&m, b);
        assert!((dot(x, [c, s, 0.0]) - 0.3).abs() < 1e-12);
        assert!((dot(x, [-s, c, 0.0]) - 0.1).abs() < 1e-12);
        assert!(x[2].abs() < 1e-15);
    }

    #[test]
    fn nearly_parallel_planes_act_as_one_averaged_plane() {
        let t = 10f64.to_radians();
        let (m, b) = system(&[([t.cos(), t.sin(), 0.0], 0.3), ([t.cos(), -t.sin(), 0.0], 0.3)]);
        let x = min_norm_solve(&m, b);
        // The weak direction (y) is dropped instead of amplified.
        assert!(x[1].abs() < 1e-12, "{x:?}");
        assert!((x[0] * t.cos() - 0.3).abs() < 1e-12, "{x:?}");
        // Without the cutoff two different needs would intersect far away; with it, bounded.
        let (m, b) = system(&[([t.cos(), t.sin(), 0.0], 0.3), ([t.cos(), -t.sin(), 0.0], 0.0)]);
        assert!(norm(min_norm_solve(&m, b)) < 0.3);
    }

    #[test]
    fn an_empty_system_does_not_move() {
        assert_eq!(min_norm_solve(&[[0.0; 3]; 3], [0.0; 3]), [0.0; 3]);
    }
}
