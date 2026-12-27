//! FM02 native selection kernel: composable queries that return exact, sorted
//! (object, mesh, face) sets on one revision of a `ModelAsset`.
//!
//! Geometry is world millimetres: each `ModelObject.transform` is applied once; import
//! provenance matrices are never reapplied. Connectivity is an explicit policy that never
//! crosses objects or instances, vertex-only contacts, non-manifold edges or repeated-vertex
//! faces, and never welds stored geometry. Seed growth is a bounded face-graph distance, not
//! a continuous geodesic. Names are exact membership only; nothing here interprets anatomy.
//! Persistence, feature naming, saved-view polygon picking, highlighting and CLI transport
//! are integrated separately; an external selector can build a `FaceSet` directly and bind
//! it into queries (`Query::Bound`) or report on it (`report`).
mod graph;
mod metrics;
mod part;

pub use graph::Connectivity;
pub use part::{
    DEFAULT_PART_PROFILE, PART_METHOD, PART_PROFILE_SCHEMA, Neck, PartCandidate, PartProfile,
    PartReport, ProbeRow, ProbeSummary, RefineSummary, SettleRow, SettleSummary, SweepSummary,
};

use super::import::validate_asset;
use super::mesh::{ImportLimits, Matrix4, ModelAsset, ModelError, ModelResult};
use super::spatial::FaceRef;
use graph::{Graph, Slot};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const SELECTION_SCHEMA: &str = "3dp/model-selection-result/1";
pub const GROWTH_METHOD: &str = "Dijkstra over the face-adjacency graph of the stated connectivity policy. \
A step between faces a and b across shared edge e costs |c_a - m_e| + |m_e - c_b| (world face centroids c, \
edge midpoint m). This is a bounded piecewise-linear graph distance, not an exact continuous geodesic.";
const FACE_SET_DOMAIN: &[u8] = b"3dp/face-set/1\0";
pub const NORMAL_SIDE_CONVENTION: &str = "normal_cone uses the source face side: in the world frame the normal is \
sign(det(object linear transform)) x the transformed-winding cross product, i.e. the inverse-transpose direction \
of the stored winding's side, so mirrored instances keep their source side. It is outward only where the source \
winding is outward (not guaranteed on damaged meshes). Faces of singular or sign-unresolved transforms are \
undefined and diagnosed, never kept. The object_local frame uses the stored winding directly.";

// ------------------------------------------------------------------ requests

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SelectLimits {
    /// Instanced faces the asset may present to a query.
    pub max_faces: usize,
    /// Estimated working bytes for adjacency, distance and membership tables.
    pub max_bytes: u64,
    /// Face scans, adjacency steps and heap operations.
    pub max_work_steps: u64,
    /// The work bound of a query that contains a `part` node, in place of `max_work_steps`
    /// (a part query sweeps the whole object several times).
    pub max_part_work_steps: u64,
    pub max_query_nodes: usize,
    pub max_query_depth: usize,
    pub max_examples: usize,
    pub max_object_summaries: usize,
    pub max_elapsed_ms: u64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}

impl Default for SelectLimits {
    fn default() -> Self {
        Self {
            max_faces: 5_000_000,
            max_bytes: 1024 * 1024 * 1024,
            max_work_steps: 200_000_000,
            // Part queries on million-face figurines measured up to 2.8 G steps (X1 with settling:
            // a seed off the tip probes its own sweep and then the tip's).
            max_part_work_steps: 4_000_000_000,
            max_query_nodes: 256,
            max_query_depth: 16,
            max_examples: 16,
            max_object_summaries: 64,
            max_elapsed_ms: 30_000,
            cancellation: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SelectOptions {
    pub limits: SelectLimits,
    /// Policy for the report's components and boundary metrics.
    pub metrics_connectivity: Connectivity,
}

impl Default for SelectOptions {
    fn default() -> Self {
        Self {
            limits: SelectLimits::default(),
            metrics_connectivity: Connectivity::ExactPosition,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Frame {
    /// Mesh positions under their object's transform, applied once.
    #[default]
    World,
    /// Only this object's faces, in its mesh-local coordinates.
    ObjectLocal { object: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CornerRule {
    AllCorners,
    AnyCorner,
    Centroid,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Query {
    All,
    Objects {
        objects: Vec<usize>,
    },
    Materials {
        materials: Vec<u32>,
        #[serde(default)]
        unassigned: bool,
    },
    Faces {
        faces: Vec<FaceRef>,
    },
    /// An in-memory set supplied by the caller (for example a visible-polygon selection),
    /// referenced by name so that large memberships never pass through query JSON.
    Bound {
        name: String,
    },
    Bounds {
        #[serde(default)]
        frame: Frame,
        lo_mm: [f64; 3],
        hi_mm: [f64; 3],
        rule: CornerRule,
    },
    HalfSpace {
        #[serde(default)]
        frame: Frame,
        normal: [f64; 3],
        offset_mm: f64,
        rule: CornerRule,
    },
    Slab {
        #[serde(default)]
        frame: Frame,
        normal: [f64; 3],
        offset_mm: f64,
        half_width_mm: f64,
        rule: CornerRule,
    },
    NormalCone {
        #[serde(default)]
        frame: Frame,
        direction: [f64; 3],
        max_angle_degrees: f64,
    },
    Components {
        seeds: Vec<FaceRef>,
        connectivity: Connectivity,
    },
    /// The whole protrusion containing the seed, cut at its neck (see `part.rs`). Ambiguous
    /// seeds (on a junction) and seeds on no protrusion are refused with ranked candidates;
    /// `choose` selects a ranked candidate explicitly.
    Part {
        seed: FaceRef,
        #[serde(default = "exact_position")]
        connectivity: Connectivity,
        #[serde(default)]
        choose: Option<usize>,
        #[serde(default)]
        profile: Option<Box<PartProfile>>,
    },
    Grow {
        seeds: Vec<FaceRef>,
        connectivity: Connectivity,
        max_distance_mm: f64,
        #[serde(default)]
        max_normal_turn_degrees: Option<f64>,
        #[serde(default)]
        exclude: Option<Box<Query>>,
        #[serde(default)]
        within: Option<Box<Query>>,
        #[serde(default = "yes")]
        require_single_component: bool,
    },
    Union {
        of: Vec<Query>,
    },
    Intersection {
        of: Vec<Query>,
    },
    Difference {
        base: Box<Query>,
        minus: Box<Query>,
    },
}

fn yes() -> bool {
    true
}
fn exact_position() -> Connectivity {
    Connectivity::ExactPosition
}

/// Every `Query` kind with its meaning, as capabilities.native_model.vocabulary lists them.
/// A contract test fails when a variant of `Query` is missing here.
pub const QUERY_KINDS: &[(&str, &str)] = &[
    ("all", "every face of every object"),
    ("objects", "every face of the listed object indices"),
    ("materials", "faces with the listed material indices (unassigned: true adds faces without one)"),
    ("faces", "an explicit list of {object, mesh, face}"),
    ("bound", "a set named in the request's bindings: a stored selection, a view polygon or a named feature"),
    ("bounds", "faces inside an axis-aligned box (frame, lo_mm, hi_mm, rule all_corners | any_corner | centroid)"),
    ("half_space", "faces on the positive side of a plane (normal, offset_mm, rule)"),
    ("slab", "faces within half_width_mm of a plane (normal, offset_mm, rule)"),
    ("normal_cone", "faces whose normal lies within max_angle_degrees of direction"),
    ("components", "whole connected components containing the seed faces"),
    ("part", "the whole protrusion containing the seed face, cut at its neck (horn, ear, leg, flower head); ambiguous or body seeds refuse with ranked candidates, choose selects one"),
    ("grow", "geodesic growth from seed faces up to max_distance_mm, optionally limited by max_normal_turn_degrees, within and exclude sub-queries"),
    ("union", "faces in any query of `of`"),
    ("intersection", "faces in every query of `of`"),
    ("difference", "faces of `base` that are not in `minus`"),
];

// ------------------------------------------------------------------ results

/// Exact membership: sorted, unique face references valid on the asset they were built for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FaceSet {
    faces: Vec<FaceRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ObjectSummary {
    pub object: usize,
    pub mesh: usize,
    pub faces: u64,
    pub area_mm2: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Located {
    pub kind: String,
    pub face: Option<FaceRef>,
    pub location_mm: Option<[f64; 3]>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GrowthReport {
    pub seeds: usize,
    pub connectivity: Connectivity,
    pub max_distance_mm: f64,
    pub max_normal_turn_degrees: Option<f64>,
    pub reached: u64,
    pub farthest_mm: f64,
    pub blocked_distance_crossings: u64,
    pub blocked_normal_crossings: u64,
    pub blocked_exclusion_crossings: u64,
    pub blocked_within_crossings: u64,
    pub blocked_boundary_crossings: u64,
    pub blocked_nonmanifold_crossings: u64,
    /// The grow reached the edge of its `within` set: the selection boundary there is that
    /// set's cut, not a natural boundary. `cuts` locates it.
    pub within_truncated: bool,
    /// The grow stopped on `max_distance_mm` somewhere: that boundary is a distance cut.
    pub distance_truncated: bool,
    /// Final boundary of this grow by the reason the neighbour was not reached.
    pub cuts: Vec<CutReport>,
    pub method: &'static str,
}

/// One kind of boundary: where, how long, and which faces lie on it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CutReport {
    /// within, distance, exclusion, normal_turn (grows); bounds, half_space, slab (selection
    /// boundaries decided by a geometric predicate).
    pub kind: String,
    pub faces_on_cut: u64,
    pub cut_edges: u64,
    pub cut_length_mm: f64,
    pub centroid_mm: Option<[f64; 3]>,
    pub bounds_mm: Option<[[f64; 3]; 2]>,
    pub examples: Vec<FaceRef>,
}

/// How the final selection's boundary was formed. `cut_*` counts edges where a box, plane,
/// slab, grow `within` set or grow distance limit decided membership; the rest of the boundary
/// is natural (a part neck, a component edge, an explicit face list or exclusion).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BoundaryReport {
    pub boundary_edges: u64,
    pub boundary_length_mm: f64,
    pub cut_edges: u64,
    pub cut_length_mm: f64,
    pub natural_edges: u64,
    pub cuts: Vec<CutReport>,
    /// Set when the classification stopped on a budget.
    pub unchecked: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SelectionReport {
    pub schema: &'static str,
    /// sha256 of the canonical query JSON plus (name, membership_sha256) of bound sets.
    pub query_sha256: String,
    pub membership_sha256: String,
    pub faces: u64,
    pub objects: u64,
    pub per_object: Vec<ObjectSummary>,
    pub per_object_truncated: bool,
    pub area_mm2: f64,
    pub bounds_mm: Option<[[f64; 3]; 2]>,
    pub metrics_connectivity: Connectivity,
    pub components: Option<u64>,
    pub boundary_edges: Option<u64>,
    pub boundary_length_mm: Option<f64>,
    /// Set when topology metrics stopped on a budget; then those fields are `None`.
    pub metrics_unchecked: Option<String>,
    pub growth: Vec<GrowthReport>,
    pub boundary: Option<BoundaryReport>,
    pub parts: Vec<PartReport>,
    pub notes: Vec<String>,
    pub diagnostics: BTreeMap<String, u64>,
    pub examples: Vec<Located>,
    pub examples_truncated: bool,
    pub work_steps: u64,
    /// Cumulative working bytes charged against `max_bytes`: a conservative worst-case
    /// estimate (scans charge their whole scope, merges len(a)+len(b)), not measured RSS.
    pub charged_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct Selection {
    pub set: FaceSet,
    pub report: SelectionReport,
}

// ------------------------------------------------------------------ cut accounting

#[derive(Default)]
struct CutAcc {
    edges: u64,
    length: f64,
    weighted: [f64; 3],
    bounds: Option<[[f64; 3]; 2]>,
    faces: u64,
    last: Option<FaceRef>,
    examples: Vec<FaceRef>,
}

#[derive(Default)]
pub(super) struct Cuts {
    by_kind: BTreeMap<String, CutAcc>,
}

impl Cuts {
    /// One boundary edge a-b of `inside`, decided by `kind`.
    fn add(&mut self, kind: &str, inside: FaceRef, a: [f64; 3], b: [f64; 3], max_examples: usize) {
        let acc = self.by_kind.entry(kind.to_string()).or_default();
        let len = norm(sub(a, b));
        acc.edges += 1;
        acc.length += len;
        for k in 0..3 {
            acc.weighted[k] += len * 0.5 * (a[k] + b[k]);
        }
        for p in [a, b] {
            let bb = acc.bounds.get_or_insert([p, p]);
            for k in 0..3 {
                bb[0][k] = bb[0][k].min(p[k]);
                bb[1][k] = bb[1][k].max(p[k]);
            }
        }
        if acc.last != Some(inside) {
            acc.faces += 1;
            acc.last = Some(inside);
            if acc.examples.len() < max_examples {
                acc.examples.push(inside);
            }
        }
    }
    fn count(&self, kind: &str) -> u64 {
        self.by_kind.get(kind).map_or(0, |a| a.edges)
    }
    fn reports(self) -> Vec<CutReport> {
        self.by_kind
            .into_iter()
            .map(|(kind, a)| CutReport {
                kind,
                faces_on_cut: a.faces,
                cut_edges: a.edges,
                cut_length_mm: a.length,
                centroid_mm: (a.length > 0.0).then(|| a.weighted.map(|x| x / a.length)),
                bounds_mm: a.bounds,
                examples: a.examples,
            })
            .collect()
    }
}

/// Kinds whose boundary is a geometric cut rather than a natural one.
pub const CUT_KINDS: [&str; 5] = ["bounds", "half_space", "slab", "within", "distance"];

// ------------------------------------------------------------------ errors and helpers

pub(super) fn error(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint =
        "The selection was not made; correct the query or supply an explicit sufficient budget."
            .into();
    e
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    error("selection_invalid", field, message, 2)
}
pub(super) fn budget_error(field: &str) -> ModelError {
    error(
        "selection_budget_exceeded",
        field,
        format!("Selection work exceeds {field}"),
        2,
    )
}

pub(super) fn try_filled<T: Clone>(n: usize, fill: T) -> ModelResult<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| budget_error("allocation"))?;
    v.resize(n, fill);
    Ok(v)
}

/// Sign (+1/-1) of the linear part's determinant, or 0 when it is singular or cannot be
/// resolved beyond its floating-point error bound. The matrix is first scaled by its largest
/// entry, so tiny or huge well-conditioned transforms keep their sign.
fn det_sign(m: &Matrix4) -> f64 {
    let mut max = 0.0_f64;
    for row in &m[..3] {
        for &v in &row[..3] {
            if !v.is_finite() {
                return 0.0;
            }
            max = max.max(v.abs());
        }
    }
    if max == 0.0 {
        return 0.0;
    }
    let a: [[f64; 3]; 3] = std::array::from_fn(|r| std::array::from_fn(|c| m[r][c] / max));
    let det = a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]);
    let mut bound = 0.0;
    for (i, j, k) in [
        (0, 1, 2),
        (0, 2, 1),
        (1, 0, 2),
        (1, 2, 0),
        (2, 0, 1),
        (2, 1, 0),
    ] {
        bound += (a[0][i] * a[1][j] * a[2][k]).abs();
    }
    if !det.is_finite() || det.abs() <= 16.0 * f64::EPSILON * bound {
        0.0
    } else {
        det.signum()
    }
}

pub(super) fn apply(m: &Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}
pub(super) fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub(super) fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub(super) fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub(super) fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}
/// Face centroid. The plain sum is used when finite (unchanged values for ordinary geometry);
/// if it overflows, each coordinate is divided first, which is finite for finite inputs.
fn centroid(p: &[[f64; 3]; 3]) -> [f64; 3] {
    std::array::from_fn(|k| {
        let sum = p[0][k] + p[1][k] + p[2][k];
        if sum.is_finite() {
            sum / 3.0
        } else {
            p[0][k] / 3.0 + p[1][k] / 3.0 + p[2][k] / 3.0
        }
    })
}
fn unit(v: [f64; 3], field: &str) -> ModelResult<[f64; 3]> {
    let n = norm(v);
    if !n.is_finite() || n == 0.0 || v.iter().any(|x| !x.is_finite()) {
        return Err(invalid(field, "direction must be finite and nonzero"));
    }
    Ok(v.map(|x| x / n))
}
fn finite(value: f64, field: &str) -> ModelResult<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(invalid(field, "value must be finite"))
    }
}

pub(super) struct Budget {
    start: Instant,
    limit: Duration,
    cancel: Option<Arc<AtomicBool>>,
    max_steps: u64,
    /// The limit field named when `max_steps` is exceeded.
    steps_field: &'static str,
    max_bytes: u64,
    pub steps: u64,
    bytes: u64,
}

impl Budget {
    fn new(limits: &SelectLimits) -> Self {
        Self {
            start: Instant::now(),
            limit: Duration::from_millis(limits.max_elapsed_ms),
            cancel: limits.cancellation.clone(),
            max_steps: limits.max_work_steps,
            steps_field: "max_work_steps",
            max_bytes: limits.max_bytes,
            steps: 0,
            bytes: 0,
        }
    }

    pub(super) fn check(&self) -> ModelResult<()> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(error(
                "selection_cancelled",
                "cancellation",
                "Selection was cancelled",
                130,
            ));
        }
        if self.start.elapsed() > self.limit {
            return Err(budget_error("max_elapsed_ms"));
        }
        Ok(())
    }

    pub(super) fn step(&mut self, n: u64) -> ModelResult<()> {
        let before = self.steps;
        self.steps = self.steps.saturating_add(n);
        if self.steps > self.max_steps {
            return Err(budget_error(self.steps_field));
        }
        if before >> 12 != self.steps >> 12 {
            self.check()?;
        }
        Ok(())
    }

    /// Charge estimated working bytes before an allocation is attempted. Charges are
    /// cumulative for the whole request and never released: a conservative upper bound on
    /// the working set, not a measurement.
    pub(super) fn charge(&mut self, bytes: u64, field: &str) -> ModelResult<()> {
        let proposed = self
            .bytes
            .checked_add(bytes)
            .ok_or_else(|| budget_error(field))?;
        if proposed > self.max_bytes {
            return Err(budget_error(field));
        }
        self.bytes = proposed;
        Ok(())
    }

    /// Charge `n` face-reference slots (24 B each) before reserving them.
    pub(super) fn charge_faces(&mut self, n: usize) -> ModelResult<()> {
        self.charge((n as u64).saturating_mul(FACE_BYTES), "max_bytes")
    }

    pub(super) fn charged(&self) -> u64 {
        self.bytes
    }
}

const FACE_BYTES: u64 = std::mem::size_of::<FaceRef>() as u64;

/// Room for `additional` more faces, charging exactly the capacity growth before an exact
/// reservation (no amortized over-allocation beyond the charge).
fn reserve_faces(
    budget: &mut Budget,
    out: &mut Vec<FaceRef>,
    additional: usize,
) -> ModelResult<()> {
    let target = out.len().saturating_add(additional);
    budget.charge_faces(target.saturating_sub(out.capacity()))?;
    out.try_reserve_exact(additional)
        .map_err(|_| budget_error("allocation"))
}

/// A face buffer whose capacity was charged to the budget before it was reserved.
fn charged_faces(budget: &mut Budget, n: usize) -> ModelResult<Vec<FaceRef>> {
    budget.charge_faces(n)?;
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| budget_error("allocation"))?;
    Ok(v)
}

#[derive(Default)]
struct Diagnostics {
    counts: BTreeMap<String, u64>,
    examples: Vec<Located>,
    truncated: bool,
}

impl Diagnostics {
    fn note(
        &mut self,
        max: usize,
        kind: &str,
        face: Option<FaceRef>,
        location: Option<[f64; 3]>,
        detail: Option<String>,
    ) {
        *self.counts.entry(kind.to_string()).or_insert(0) += 1;
        if self.examples.len() < max {
            self.examples.push(Located {
                kind: kind.into(),
                face,
                location_mm: location,
                detail,
            });
        } else {
            self.truncated = true;
        }
    }
}

// ------------------------------------------------------------------ FaceSet

fn check_face(asset: &ModelAsset, f: FaceRef) -> ModelResult<()> {
    let object = asset.objects.get(f.object).ok_or_else(|| {
        invalid(
            "faces.object",
            format!("object {} does not exist on this revision", f.object),
        )
    })?;
    if object.mesh != f.mesh {
        return Err(invalid(
            "faces.mesh",
            format!(
                "face reference names mesh {} but object {} now uses mesh {}; a selection never transfers to a replaced mesh",
                f.mesh, f.object, object.mesh
            ),
        ));
    }
    if f.face >= asset.meshes[f.mesh].triangles.len() {
        return Err(invalid(
            "faces.face",
            format!("face {} is outside mesh {}", f.face, f.mesh),
        ));
    }
    Ok(())
}

impl FaceSet {
    /// Validate every reference against `asset`, then sort and deduplicate.
    pub fn from_faces(
        asset: &ModelAsset,
        faces: impl IntoIterator<Item = FaceRef>,
    ) -> ModelResult<Self> {
        let mut v: Vec<FaceRef> = Vec::new();
        for f in faces {
            check_face(asset, f)?;
            v.try_reserve(1).map_err(|_| budget_error("allocation"))?;
            v.push(f);
        }
        v.sort_unstable();
        v.dedup();
        Ok(Self { faces: v })
    }

    /// For selectors that already produce sorted unique references (for example per-object
    /// face scans); still validated, and refused if not strictly increasing.
    pub fn from_sorted_unique(asset: &ModelAsset, faces: Vec<FaceRef>) -> ModelResult<Self> {
        for (i, &f) in faces.iter().enumerate() {
            check_face(asset, f)?;
            if i > 0 && faces[i - 1] >= f {
                return Err(invalid("faces", "references are not strictly increasing"));
            }
        }
        Ok(Self { faces })
    }

    fn trusted(faces: Vec<FaceRef>) -> Self {
        debug_assert!(faces.windows(2).all(|w| w[0] < w[1]));
        Self { faces }
    }

    /// `from_faces` under a budget: every supplied slot, duplicates included, is charged
    /// before the buffer is reserved.
    fn budgeted_from_faces(
        asset: &ModelAsset,
        faces: &[FaceRef],
        budget: &mut Budget,
    ) -> ModelResult<Self> {
        let mut v = charged_faces(budget, faces.len())?;
        for (i, &f) in faces.iter().enumerate() {
            if i % 4096 == 0 {
                budget.check()?;
            }
            check_face(asset, f)?;
            v.push(f);
        }
        budget.step(faces.len() as u64)?;
        v.sort_unstable();
        v.dedup();
        Ok(Self { faces: v })
    }

    /// A fallible copy whose slots were charged before allocation.
    fn budgeted_clone(&self, budget: &mut Budget) -> ModelResult<Self> {
        let mut v = charged_faces(budget, self.len())?;
        v.extend_from_slice(&self.faces);
        Ok(Self { faces: v })
    }

    pub fn faces(&self) -> &[FaceRef] {
        &self.faces
    }
    pub fn len(&self) -> usize {
        self.faces.len()
    }
    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }
    /// Bytes actually reserved for the membership (capacity, not length), for callers that
    /// charge retained sets against a shared budget. Saturates instead of overflowing.
    pub fn allocated_bytes(&self) -> u64 {
        u64::try_from(self.faces.capacity())
            .unwrap_or(u64::MAX)
            .saturating_mul(std::mem::size_of::<FaceRef>() as u64)
    }
    pub fn contains(&self, f: FaceRef) -> bool {
        self.faces.binary_search(&f).is_ok()
    }
    /// A bounded window of the sorted membership for paginated transport.
    pub fn page(&self, offset: usize, limit: usize) -> &[FaceRef] {
        let start = offset.min(self.faces.len());
        &self.faces[start..start.saturating_add(limit).min(self.faces.len())]
    }

    pub fn membership_sha256(&self) -> String {
        self.hash_membership(|_| Ok(()))
            .expect("an infallible checkpoint cannot stop hashing")
    }

    /// The membership digest, calling `checkpoint(faces)` every 4096 faces so a budgeted
    /// caller can charge work and observe cancellation/deadlines while hashing.
    fn hash_membership(
        &self,
        mut checkpoint: impl FnMut(u64) -> ModelResult<()>,
    ) -> ModelResult<String> {
        let mut h = Sha256::new();
        h.update(FACE_SET_DOMAIN);
        h.update((self.faces.len() as u64).to_le_bytes());
        for chunk in self.faces.chunks(4096) {
            checkpoint(chunk.len() as u64)?;
            for f in chunk {
                for v in [f.object, f.mesh, f.face] {
                    h.update((v as u64).to_le_bytes());
                }
            }
        }
        Ok(crate::evidence::hex_lower(&h.finalize()))
    }

    /// Exact linear merge. With a budget, the worst-case output (len(a) + len(b) slots) is
    /// charged before the buffer is reserved.
    fn merge(
        &self,
        other: &Self,
        keep_left: bool,
        keep_both: bool,
        keep_right: bool,
        budget: Option<&mut Budget>,
    ) -> ModelResult<Self> {
        let capacity = self.len().saturating_add(other.len());
        if let Some(budget) = budget {
            budget.charge_faces(capacity)?;
        }
        let mut out = Vec::new();
        out.try_reserve_exact(capacity)
            .map_err(|_| budget_error("allocation"))?;
        let (a, b) = (&self.faces, &other.faces);
        let (mut i, mut j) = (0, 0);
        while i < a.len() || j < b.len() {
            let order = match (a.get(i), b.get(j)) {
                (Some(x), Some(y)) => x.cmp(y),
                (Some(_), None) => CmpOrdering::Less,
                _ => CmpOrdering::Greater,
            };
            match order {
                CmpOrdering::Less => {
                    if keep_left {
                        out.push(a[i]);
                    }
                    i += 1;
                }
                CmpOrdering::Greater => {
                    if keep_right {
                        out.push(b[j]);
                    }
                    j += 1;
                }
                CmpOrdering::Equal => {
                    if keep_both {
                        out.push(a[i]);
                    }
                    i += 1;
                    j += 1;
                }
            }
        }
        out.shrink_to_fit();
        Ok(Self::trusted(out))
    }
    pub fn union(&self, other: &Self) -> ModelResult<Self> {
        self.merge(other, true, true, true, None)
    }
    pub fn intersection(&self, other: &Self) -> ModelResult<Self> {
        self.merge(other, false, true, false, None)
    }
    pub fn difference(&self, other: &Self) -> ModelResult<Self> {
        self.merge(other, true, false, false, None)
    }
}

// ------------------------------------------------------------------ evaluation

enum Keep {
    Yes,
    No,
    Undefined(&'static str),
}

pub(super) struct Ctx<'a> {
    pub asset: &'a ModelAsset,
    pub limits: &'a SelectLimits,
    pub budget: Budget,
    bindings: &'a BTreeMap<String, FaceSet>,
    graphs: HashMap<(usize, Connectivity), Rc<Graph>>,
    diag: Diagnostics,
    growth: Vec<GrowthReport>,
    parts: Vec<PartReport>,
    part_graphs: HashMap<(usize, Connectivity), Rc<part::ObjectGraph>>,
    /// Elapsed milliseconds per part-query phase (reported, never used for decisions).
    part_timings: BTreeMap<&'static str, f64>,
    /// Geometric predicate results whose edges are cuts, and grow boundary pairs
    /// (kind, inside face, outside face) for within/distance cuts.
    cut_leaves: Vec<(&'static str, FaceSet)>,
    grow_cuts: Vec<(&'static str, FaceRef, FaceRef)>,
    nodes: usize,
    normal_cone_used: bool,
}

#[derive(PartialEq)]
struct Item(f64, u32);
impl Eq for Item {}
impl Ord for Item {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        // BinaryHeap is a max-heap: reverse so the smallest distance, then face, pops first.
        other.0.total_cmp(&self.0).then(other.1.cmp(&self.1))
    }
}
impl PartialOrd for Item {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl<'a> Ctx<'a> {
    fn new(
        asset: &'a ModelAsset,
        limits: &'a SelectLimits,
        bindings: &'a BTreeMap<String, FaceSet>,
    ) -> Self {
        Self {
            asset,
            limits,
            budget: Budget::new(limits),
            bindings,
            graphs: HashMap::new(),
            diag: Diagnostics::default(),
            growth: Vec::new(),
            parts: Vec::new(),
            part_graphs: HashMap::new(),
            part_timings: BTreeMap::new(),
            cut_leaves: Vec::new(),
            grow_cuts: Vec::new(),
            nodes: 0,
            normal_cone_used: false,
        }
    }

    fn part_graph(&mut self, object: usize, policy: Connectivity) -> ModelResult<Rc<part::ObjectGraph>> {
        if let Some(g) = self.part_graphs.get(&(object, policy)) {
            return Ok(Rc::clone(g));
        }
        let start = Instant::now();
        let g = Rc::new(part::ObjectGraph::build(self, object, policy)?);
        *self.part_timings.entry("graph").or_default() += start.elapsed().as_secs_f64() * 1e3;
        self.part_graphs.insert((object, policy), Rc::clone(&g));
        Ok(g)
    }

    fn record_cut_leaf(&mut self, kind: &'static str, set: &FaceSet) -> ModelResult<()> {
        let copy = set.budgeted_clone(&mut self.budget)?;
        self.cut_leaves.push((kind, copy));
        Ok(())
    }

    fn graph(&mut self, mesh: usize, policy: Connectivity) -> ModelResult<Rc<Graph>> {
        if let Some(g) = self.graphs.get(&(mesh, policy)) {
            return Ok(Rc::clone(g));
        }
        let g = Rc::new(graph::build(
            &self.asset.meshes[mesh],
            policy,
            &mut self.budget,
        )?);
        self.graphs.insert((mesh, policy), Rc::clone(&g));
        Ok(g)
    }

    fn world_corners(&self, f: FaceRef) -> [[f64; 3]; 3] {
        let object = &self.asset.objects[f.object];
        let mesh = &self.asset.meshes[f.mesh];
        mesh.triangles[f.face].map(|v| apply(&object.transform, mesh.positions[v as usize]))
    }

    fn note(&mut self, kind: &str, face: Option<FaceRef>, detail: Option<String>) {
        let location = face.map(|f| centroid(&self.world_corners(f)));
        self.diag
            .note(self.limits.max_examples, kind, face, location, detail);
    }

    /// `keep` receives the face corners in `frame`, its material slot, and the frame's
    /// orientation sign for this object: sign(det) of the linear transform in the world frame
    /// (0 when singular or unresolved), 1 in the object-local frame.
    fn scan(
        &mut self,
        frame: Frame,
        keep: impl Fn(&[[f64; 3]; 3], Option<u32>, f64) -> Keep,
    ) -> ModelResult<FaceSet> {
        let asset = self.asset;
        // A range, never a collected object list.
        let objects = match frame {
            Frame::World => 0..asset.objects.len(),
            Frame::ObjectLocal { object } => {
                if object >= asset.objects.len() {
                    return Err(invalid(
                        "frame.object",
                        format!("object {object} does not exist"),
                    ));
                }
                object..object + 1
            }
        };
        // Worst case: every face in scope is kept. Charge and reserve that once, before scanning.
        let scope: usize = objects
            .clone()
            .map(|oi| asset.meshes[asset.objects[oi].mesh].triangles.len())
            .fold(0_usize, usize::saturating_add);
        let mut out = charged_faces(&mut self.budget, scope)?;
        let mut undefined: Vec<(FaceRef, &'static str)> = Vec::new();
        for oi in objects {
            let object = &asset.objects[oi];
            let mesh = &asset.meshes[object.mesh];
            let side = match frame {
                Frame::World => det_sign(&object.transform),
                Frame::ObjectLocal { .. } => 1.0,
            };
            for (fi, t) in mesh.triangles.iter().enumerate() {
                self.budget.step(1)?;
                let local = t.map(|v| mesh.positions[v as usize]);
                let p = match frame {
                    Frame::World => local.map(|q| apply(&object.transform, q)),
                    Frame::ObjectLocal { .. } => local,
                };
                let face = FaceRef {
                    object: oi,
                    mesh: object.mesh,
                    face: fi,
                };
                match keep(&p, mesh.face_materials[fi], side) {
                    Keep::Yes => out.push(face), // within the charged, reserved scope
                    Keep::No => {}
                    Keep::Undefined(kind) => {
                        if undefined.len() < self.limits.max_examples.max(1) * 4 {
                            undefined.push((face, kind));
                        } else {
                            *self.diag.counts.entry(kind.to_string()).or_insert(0) += 1;
                        }
                    }
                }
            }
        }
        for (face, kind) in undefined {
            self.note(kind, Some(face), None);
        }
        // Objects ascend, and each object's mesh and faces ascend: already sorted.
        Ok(FaceSet::trusted(out))
    }

    fn eval(&mut self, q: &Query, depth: usize) -> ModelResult<FaceSet> {
        self.nodes += 1;
        if self.nodes > self.limits.max_query_nodes {
            return Err(invalid(
                "query",
                format!("more than {} query nodes", self.limits.max_query_nodes),
            ));
        }
        if depth > self.limits.max_query_depth {
            return Err(invalid(
                "query",
                format!("query nesting exceeds {}", self.limits.max_query_depth),
            ));
        }
        self.budget.check()?;
        match q {
            Query::All => self.scan(Frame::World, |_, _, _| Keep::Yes),
            Query::Objects { objects } => {
                // The working copy is charged (duplicates included) before its exact reservation.
                self.budget.charge(
                    (objects.len() as u64).saturating_mul(std::mem::size_of::<usize>() as u64),
                    "max_bytes",
                )?;
                let mut sorted: Vec<usize> = Vec::new();
                sorted
                    .try_reserve_exact(objects.len())
                    .map_err(|_| budget_error("allocation"))?;
                sorted.extend_from_slice(objects);
                self.budget.step(objects.len() as u64)?;
                sorted.sort_unstable();
                sorted.dedup();
                let mut total = 0_usize;
                for &oi in &sorted {
                    let object =
                        self.asset.objects.get(oi).ok_or_else(|| {
                            invalid("objects", format!("object {oi} does not exist"))
                        })?;
                    total = total.saturating_add(self.asset.meshes[object.mesh].triangles.len());
                }
                let mut out = charged_faces(&mut self.budget, total)?;
                for &oi in &sorted {
                    let object = &self.asset.objects[oi];
                    let n = self.asset.meshes[object.mesh].triangles.len();
                    self.budget.step(n as u64)?;
                    out.extend((0..n).map(|face| FaceRef {
                        object: oi,
                        mesh: object.mesh,
                        face,
                    }));
                }
                Ok(FaceSet::trusted(out))
            }
            Query::Materials {
                materials,
                unassigned,
            } => {
                self.budget.charge(
                    (materials.len() as u64).saturating_mul(std::mem::size_of::<u32>() as u64),
                    "max_bytes",
                )?;
                let mut copy: Vec<u32> = Vec::new();
                copy.try_reserve_exact(materials.len())
                    .map_err(|_| budget_error("allocation"))?;
                copy.extend_from_slice(materials);
                self.budget.step(materials.len() as u64)?;
                let (materials, unassigned) = (copy, *unassigned);
                for &m in &materials {
                    if m as usize >= self.asset.materials.len() {
                        return Err(invalid("materials", format!("material {m} does not exist")));
                    }
                }
                self.scan(Frame::World, move |_, material, _| match material {
                    Some(m) if materials.contains(&m) => Keep::Yes,
                    None if unassigned => Keep::Yes,
                    _ => Keep::No,
                })
            }
            Query::Faces { faces } => {
                FaceSet::budgeted_from_faces(self.asset, faces, &mut self.budget)
            }
            Query::Bound { name } => {
                let set = self.bindings.get(name).ok_or_else(|| {
                    invalid("bound.name", format!("no bound face set named {name:?}"))
                })?;
                // Revalidate: a bound set built on another revision must not be accepted.
                for (i, &f) in set.faces().iter().enumerate() {
                    if i % 4096 == 0 {
                        self.budget.check()?;
                    }
                    check_face(self.asset, f)?;
                }
                self.budget.step(set.len() as u64)?;
                set.budgeted_clone(&mut self.budget)
            }
            Query::Bounds {
                frame,
                lo_mm,
                hi_mm,
                rule,
            } => {
                for k in 0..3 {
                    finite(lo_mm[k], "lo_mm")?;
                    finite(hi_mm[k], "hi_mm")?;
                    if lo_mm[k] > hi_mm[k] {
                        return Err(invalid("bounds", "lo_mm must not exceed hi_mm"));
                    }
                }
                let (lo, hi, rule) = (*lo_mm, *hi_mm, *rule);
                let set = self.scan(*frame, move |p, _, _| {
                    keep_by(p, rule, |q| {
                        Some((0..3).all(|k| lo[k] <= q[k] && q[k] <= hi[k]))
                    })
                })?;
                self.record_cut_leaf("bounds", &set)?;
                Ok(set)
            }
            Query::HalfSpace {
                frame,
                normal,
                offset_mm,
                rule,
            } => {
                let (n, d, rule) = (
                    unit(*normal, "normal")?,
                    finite(*offset_mm, "offset_mm")?,
                    *rule,
                );
                let set = self.scan(*frame, move |p, _, _| {
                    keep_by(p, rule, |q| {
                        let v = dot(n, q);
                        v.is_finite().then_some(v >= d)
                    })
                })?;
                self.record_cut_leaf("half_space", &set)?;
                Ok(set)
            }
            Query::Slab {
                frame,
                normal,
                offset_mm,
                half_width_mm,
                rule,
            } => {
                let (n, d) = (unit(*normal, "normal")?, finite(*offset_mm, "offset_mm")?);
                let w = finite(*half_width_mm, "half_width_mm")?;
                if w < 0.0 {
                    return Err(invalid(
                        "half_width_mm",
                        "half_width_mm must be nonnegative",
                    ));
                }
                let rule = *rule;
                let set = self.scan(*frame, move |p, _, _| {
                    keep_by(p, rule, |q| {
                        let v = dot(n, q) - d;
                        v.is_finite().then_some(v.abs() <= w)
                    })
                })?;
                self.record_cut_leaf("slab", &set)?;
                Ok(set)
            }
            Query::NormalCone {
                frame,
                direction,
                max_angle_degrees,
            } => {
                let dir = unit(*direction, "direction")?;
                let angle = finite(*max_angle_degrees, "max_angle_degrees")?;
                if !(0.0..=180.0).contains(&angle) {
                    return Err(invalid(
                        "max_angle_degrees",
                        "angle must be within [0, 180]",
                    ));
                }
                let threshold = angle.to_radians().cos();
                self.normal_cone_used = true;
                // Source face side: (Mb-Ma)x(Mc-Ma) = det(M) M^-T n, so multiplying by
                // sign(det) gives the inverse-transpose direction of the stored winding's side.
                // It is outward only where the source winding is outward (not on damaged meshes).
                self.scan(*frame, move |p, _, side| {
                    if side == 0.0 {
                        return Keep::Undefined("undefined_face_side_singular_transform");
                    }
                    let n = cross(sub(p[1], p[0]), sub(p[2], p[0])).map(|v| v * side);
                    let len = norm(n);
                    if !len.is_finite() || len == 0.0 {
                        return Keep::Undefined("undefined_face_normal");
                    }
                    if dot(n, dir) / len >= threshold {
                        Keep::Yes
                    } else {
                        Keep::No
                    }
                })
            }
            Query::Components {
                seeds,
                connectivity,
            } => self.components(seeds, *connectivity),
            Query::Part {
                seed,
                connectivity,
                choose,
                profile,
            } => part::evaluate(self, *seed, *connectivity, *choose, profile.as_deref()),
            Query::Grow {
                seeds,
                connectivity,
                max_distance_mm,
                max_normal_turn_degrees,
                exclude,
                within,
                require_single_component,
            } => {
                let exclude = match exclude {
                    Some(q) => Some(self.eval(q, depth + 1)?),
                    None => None,
                };
                let within = match within {
                    Some(q) => Some(self.eval(q, depth + 1)?),
                    None => None,
                };
                self.grow(
                    seeds,
                    *connectivity,
                    *max_distance_mm,
                    *max_normal_turn_degrees,
                    exclude.as_ref(),
                    within.as_ref(),
                    *require_single_component,
                )
            }
            Query::Union { of } => self.fold(of, depth, true),
            Query::Intersection { of } => self.fold(of, depth, false),
            Query::Difference { base, minus } => {
                let (a, b) = (self.eval(base, depth + 1)?, self.eval(minus, depth + 1)?);
                self.budget.step((a.len() + b.len()) as u64)?;
                a.merge(&b, true, false, false, Some(&mut self.budget))
            }
        }
    }
}

/// `inside` returns None when its arithmetic is non-finite; that point is then undecided,
/// never inside. A face is kept or rejected only when the defined corners decide the rule.
fn keep_by(p: &[[f64; 3]; 3], rule: CornerRule, inside: impl Fn([f64; 3]) -> Option<bool>) -> Keep {
    const UNDECIDED: &str = "unresolved_predicate_overflow";
    let decide = |values: &[Option<bool>], all: bool| {
        if all {
            if values.contains(&Some(false)) {
                Keep::No
            } else if values.contains(&None) {
                Keep::Undefined(UNDECIDED)
            } else {
                Keep::Yes
            }
        } else if values.contains(&Some(true)) {
            Keep::Yes
        } else if values.contains(&None) {
            Keep::Undefined(UNDECIDED)
        } else {
            Keep::No
        }
    };
    match rule {
        CornerRule::AllCorners => decide(&p.map(&inside), true),
        CornerRule::AnyCorner => decide(&p.map(&inside), false),
        CornerRule::Centroid => decide(&[inside(centroid(p))], true),
    }
}

fn ambiguous(seeds: &[FaceRef], why: &str) -> ModelError {
    let shown: Vec<String> = seeds
        .iter()
        .take(8)
        .map(|s| format!("{}/{}/{}", s.object, s.mesh, s.face))
        .collect();
    error(
        "selection_ambiguous_seeds",
        "seeds",
        format!(
            "{why}; seeds (object/mesh/face): {}{}",
            shown.join(", "),
            if seeds.len() > 8 { ", ..." } else { "" }
        ),
        2,
    )
}

impl<'a> Ctx<'a> {
    fn fold(&mut self, of: &[Query], depth: usize, union: bool) -> ModelResult<FaceSet> {
        let (first, rest) = of
            .split_first()
            .ok_or_else(|| invalid("of", "requires at least one query"))?;
        let mut acc = self.eval(first, depth + 1)?;
        for q in rest {
            let next = self.eval(q, depth + 1)?;
            self.budget.step((acc.len() + next.len()) as u64)?;
            // Worst-case output is charged before the merged buffer exists.
            acc = if union {
                acc.merge(&next, true, true, true, Some(&mut self.budget))?
            } else {
                acc.merge(&next, false, true, false, Some(&mut self.budget))?
            };
        }
        Ok(acc)
    }

    /// Grow the heap geometrically to an explicit target (max(16, 2 x capacity)), charging
    /// exactly the capacity growth before `try_reserve_exact`; the push then never reallocates.
    fn push_heap(&mut self, heap: &mut BinaryHeap<Item>, item: Item) -> ModelResult<()> {
        if heap.len() == heap.capacity() {
            let target = heap.capacity().saturating_mul(2).max(16);
            let growth = (target - heap.capacity()) as u64;
            self.budget.charge(
                growth.saturating_mul(std::mem::size_of::<Item>() as u64),
                "max_bytes",
            )?;
            heap.try_reserve_exact(target - heap.len())
                .map_err(|_| budget_error("allocation"))?;
        }
        heap.push(item);
        Ok(())
    }

    fn seeds(&mut self, seeds: &[FaceRef]) -> ModelResult<FaceSet> {
        if seeds.is_empty() {
            return Err(error(
                "selection_invalid_seed",
                "seeds",
                "at least one seed face is required",
                2,
            ));
        }
        // Seeds are charged including duplicates. A budget stop keeps its own code.
        FaceSet::budgeted_from_faces(self.asset, seeds, &mut self.budget).map_err(|mut e| {
            if e.code == "selection_invalid" {
                e.code = "selection_invalid_seed".into();
            }
            e
        })
    }

    fn components(&mut self, seeds: &[FaceRef], policy: Connectivity) -> ModelResult<FaceSet> {
        let seeds = self.seeds(seeds)?;
        let seeds = seeds.faces();
        let mut out: Vec<FaceRef> = Vec::new();
        let mut i = 0;
        while i < seeds.len() {
            let (object, mesh) = (seeds[i].object, seeds[i].mesh);
            let graph = self.graph(mesh, policy)?;
            let n = graph.slots.len();
            // Per-query tables (the cached graph charge covers adjacency only):
            // visited flags (1 B) and the component list (4 B) per face, worst case.
            self.budget
                .charge((n as u64).saturating_mul(5), "max_bytes")?;
            let mut visited = try_filled(n, false)?;
            let mut faces: Vec<u32> = Vec::new();
            faces
                .try_reserve_exact(n)
                .map_err(|_| budget_error("allocation"))?;
            while i < seeds.len() && seeds[i].object == object {
                graph::component(
                    &graph,
                    seeds[i].face as u32,
                    &mut visited,
                    &mut self.budget,
                    &mut faces,
                )?;
                i += 1;
            }
            faces.sort_unstable();
            reserve_faces(&mut self.budget, &mut out, faces.len())?;
            out.extend(faces.into_iter().map(|face| FaceRef {
                object,
                mesh,
                face: face as usize,
            }));
        }
        Ok(FaceSet::trusted(out))
    }

    /// Refuse seeds that do not share one unconstrained component of one object.
    fn require_single_component(
        &mut self,
        seeds: &[FaceRef],
        policy: Connectivity,
    ) -> ModelResult<()> {
        let first = seeds[0];
        if seeds.iter().any(|s| s.object != first.object) {
            return Err(ambiguous(
                seeds,
                "seeds lie on more than one object and connectivity never crosses objects",
            ));
        }
        if seeds.len() == 1 {
            return Ok(());
        }
        let graph = self.graph(first.mesh, policy)?;
        let n = graph.slots.len();
        self.budget
            .charge((n as u64).saturating_mul(5), "max_bytes")?;
        let mut visited = try_filled(n, false)?;
        let mut faces = Vec::new();
        faces
            .try_reserve_exact(n)
            .map_err(|_| budget_error("allocation"))?;
        graph::component(
            &graph,
            first.face as u32,
            &mut visited,
            &mut self.budget,
            &mut faces,
        )?;
        if seeds.iter().any(|s| !visited[s.face]) {
            return Err(ambiguous(
                seeds,
                &format!("seeds lie in more than one connected component under {policy:?}"),
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn grow(
        &mut self,
        seeds: &[FaceRef],
        policy: Connectivity,
        max_distance_mm: f64,
        max_turn_degrees: Option<f64>,
        exclude: Option<&FaceSet>,
        within: Option<&FaceSet>,
        single: bool,
    ) -> ModelResult<FaceSet> {
        let limit = finite(max_distance_mm, "max_distance_mm")?;
        if limit < 0.0 {
            return Err(invalid(
                "max_distance_mm",
                "max_distance_mm must be nonnegative",
            ));
        }
        let cos_turn = match max_turn_degrees {
            Some(t) => {
                let t = finite(t, "max_normal_turn_degrees")?;
                if !(0.0..=180.0).contains(&t) {
                    return Err(invalid(
                        "max_normal_turn_degrees",
                        "angle must be within [0, 180]",
                    ));
                }
                Some(t.to_radians().cos())
            }
            None => None,
        };
        let seeds = self.seeds(seeds)?;
        for &s in seeds.faces() {
            if exclude.is_some_and(|x| x.contains(s)) {
                return Err(error(
                    "selection_invalid_seed",
                    "seeds",
                    format!("seed {s:?} is in the exclusion set"),
                    2,
                ));
            }
            if within.is_some_and(|w| !w.contains(s)) {
                return Err(error(
                    "selection_invalid_seed",
                    "seeds",
                    format!("seed {s:?} is outside the within set"),
                    2,
                ));
            }
        }
        if single {
            self.require_single_component(seeds.faces(), policy)?;
        }
        let mut report = GrowthReport {
            seeds: seeds.len(),
            connectivity: policy,
            max_distance_mm: limit,
            max_normal_turn_degrees: max_turn_degrees,
            reached: 0,
            farthest_mm: 0.0,
            blocked_distance_crossings: 0,
            blocked_normal_crossings: 0,
            blocked_exclusion_crossings: 0,
            blocked_within_crossings: 0,
            blocked_boundary_crossings: 0,
            blocked_nonmanifold_crossings: 0,
            within_truncated: false,
            distance_truncated: false,
            cuts: Vec::new(),
            method: GROWTH_METHOD,
        };
        let mut cuts = Cuts::default();
        let faces = seeds.faces();
        let mut out: Vec<FaceRef> = Vec::new();
        let mut i = 0;
        while i < faces.len() {
            let (object, mesh) = (faces[i].object, faces[i].mesh);
            let graph = self.graph(mesh, policy)?;
            let n = graph.slots.len();
            // Per-query tables (the cached graph charge covers adjacency only):
            // distances (8 B) and the reached list (4 B) per face, worst case.
            self.budget
                .charge((n as u64).saturating_mul(12), "max_bytes")?;
            let mut dist = try_filled(n, f64::INFINITY)?;
            let mut reached: Vec<u32> = Vec::new();
            reached
                .try_reserve_exact(n)
                .map_err(|_| budget_error("allocation"))?;
            let mut heap = BinaryHeap::new();
            while i < faces.len() && faces[i].object == object {
                dist[faces[i].face] = 0.0;
                self.push_heap(&mut heap, Item(0.0, faces[i].face as u32))?;
                i += 1;
            }
            while let Some(Item(d, f)) = heap.pop() {
                self.budget.step(1)?;
                if d > dist[f as usize] {
                    continue; // stale entry
                }
                reached.push(f); // each face is finalized once; capacity n was reserved
                report.farthest_mm = report.farthest_mm.max(d);
                let pf = self.world_corners(FaceRef {
                    object,
                    mesh,
                    face: f as usize,
                });
                for (k, slot) in graph.slots[f as usize].iter().enumerate() {
                    self.budget.step(1)?;
                    let g = match *slot {
                        Slot::Shared(g) => g,
                        Slot::Boundary => {
                            report.blocked_boundary_crossings += 1;
                            continue;
                        }
                        Slot::Nonmanifold => {
                            report.blocked_nonmanifold_crossings += 1;
                            continue;
                        }
                        Slot::Degenerate => continue,
                    };
                    let there = FaceRef {
                        object,
                        mesh,
                        face: g as usize,
                    };
                    if exclude.is_some_and(|x| x.contains(there)) {
                        report.blocked_exclusion_crossings += 1;
                        continue;
                    }
                    if within.is_some_and(|w| !w.contains(there)) {
                        report.blocked_within_crossings += 1;
                        continue;
                    }
                    let pg = self.world_corners(there);
                    if let Some(cos_turn) = cos_turn {
                        let a = cross(sub(pf[1], pf[0]), sub(pf[2], pf[0]));
                        let b = cross(sub(pg[1], pg[0]), sub(pg[2], pg[0]));
                        let (la, lb) = (norm(a), norm(b));
                        if !(la.is_finite() && lb.is_finite() && la > 0.0 && lb > 0.0) {
                            report.blocked_normal_crossings += 1;
                            self.note(
                                "undefined_normal_at_barrier",
                                Some(there),
                                Some("a normal barrier cannot be evaluated across this edge; not crossed".into()),
                            );
                            continue;
                        }
                        if dot(a, b) / (la * lb) < cos_turn {
                            report.blocked_normal_crossings += 1;
                            continue;
                        }
                    }
                    let m: [f64; 3] =
                        std::array::from_fn(|c| 0.5 * (pf[k][c] + pf[(k + 1) % 3][c]));
                    let next = d + norm(sub(centroid(&pf), m)) + norm(sub(m, centroid(&pg)));
                    if next > limit {
                        report.blocked_distance_crossings += 1;
                        continue;
                    }
                    if next < dist[g as usize] {
                        dist[g as usize] = next;
                        self.push_heap(&mut heap, Item(next, g))?;
                    }
                }
            }
            // Classify the final boundary by why each neighbour was not reached.
            for &f in &reached {
                let here = FaceRef {
                    object,
                    mesh,
                    face: f as usize,
                };
                let pf = self.world_corners(here);
                for (k, slot) in graph.slots[f as usize].iter().enumerate() {
                    let Slot::Shared(h) = *slot else { continue };
                    if dist[h as usize].is_finite() {
                        continue;
                    }
                    self.budget.step(1)?;
                    let there = FaceRef {
                        object,
                        mesh,
                        face: h as usize,
                    };
                    let kind = if exclude.is_some_and(|x| x.contains(there)) {
                        "exclusion"
                    } else if within.is_some_and(|w| !w.contains(there)) {
                        "within"
                    } else if cos_turn.is_some_and(|c| {
                        let pg = self.world_corners(there);
                        let a = cross(sub(pf[1], pf[0]), sub(pf[2], pf[0]));
                        let b = cross(sub(pg[1], pg[0]), sub(pg[2], pg[0]));
                        let (la, lb) = (norm(a), norm(b));
                        !(la.is_finite() && lb.is_finite() && la > 0.0 && lb > 0.0)
                            || dot(a, b) / (la * lb) < c
                    }) {
                        "normal_turn"
                    } else {
                        "distance"
                    };
                    cuts.add(kind, here, pf[k], pf[(k + 1) % 3], self.limits.max_examples);
                    if kind == "within" || kind == "distance" {
                        self.grow_cuts.push((kind, here, there));
                    }
                }
            }
            reached.sort_unstable();
            report.reached += reached.len() as u64;
            reserve_faces(&mut self.budget, &mut out, reached.len())?;
            out.extend(reached.into_iter().map(|face| FaceRef {
                object,
                mesh,
                face: face as usize,
            }));
        }
        report.within_truncated = cuts.count("within") > 0;
        report.distance_truncated = cuts.count("distance") > 0;
        report.cuts = cuts.reports();
        self.growth.push(report);
        Ok(FaceSet::trusted(out))
    }
}

// ------------------------------------------------------------------ public entry points

fn unbounded() -> ImportLimits {
    ImportLimits {
        max_source_bytes: u64::MAX,
        max_decoded_bytes: u64::MAX,
        max_vertices: usize::MAX,
        max_triangles: usize::MAX,
        max_objects: usize::MAX,
        max_texture_bytes: u64::MAX,
    }
}

fn begin<'a>(
    asset: &'a ModelAsset,
    options: &'a SelectOptions,
    bindings: &'a BTreeMap<String, FaceSet>,
) -> ModelResult<Ctx<'a>> {
    let limits = &options.limits;
    if limits.max_elapsed_ms == 0 || limits.max_query_nodes == 0 {
        return Err(invalid(
            "limits",
            "max_elapsed_ms and max_query_nodes must be positive",
        ));
    }
    if limits.max_examples > 256 || limits.max_object_summaries > 256 {
        return Err(invalid(
            "limits",
            "Compact results allow at most 256 examples and object summaries.",
        ));
    }
    let ctx = Ctx::new(asset, limits, bindings);
    ctx.budget.check()?;
    validate_asset(asset, &unbounded())?;
    let faces: u64 = asset
        .objects
        .iter()
        .map(|o| asset.meshes[o.mesh].triangles.len() as u64)
        .sum();
    if faces > limits.max_faces as u64 {
        return Err(budget_error("max_faces"));
    }
    Ok(ctx)
}

fn finish(
    mut ctx: Ctx<'_>,
    set: &FaceSet,
    query_sha256: String,
    membership_sha256: String,
    options: &SelectOptions,
) -> ModelResult<SelectionReport> {
    let policy = options.metrics_connectivity;
    let m = metrics::measure(&mut ctx, set, policy)?;
    let boundary = match classify_boundary(&mut ctx, set, policy, &m) {
        Ok(b) => b,
        Err(e) if e.code == "selection_budget_exceeded" => BoundaryReport {
            boundary_edges: m.boundary_edges.unwrap_or(0),
            boundary_length_mm: m.boundary_length_mm.unwrap_or(0.0),
            cut_edges: 0,
            cut_length_mm: 0.0,
            natural_edges: 0,
            cuts: Vec::new(),
            unchecked: Some(format!("boundary classification stopped: {}", e.message)),
        },
        Err(e) => return Err(e),
    };
    let mut notes = vec![
        "frame world: mesh positions under ModelObject.transform applied once; import provenance matrices are not reapplied".to_string(),
        "charged_bytes is cumulative numeric-buffer admission, excluding bounded diagnostic/string metadata and allocator overhead; examples and object summaries are capped at 256".to_string(),
        format!(
            "metrics connectivity {policy:?}: components and boundary never cross objects, vertex-only contacts, non-manifold edges or repeated-vertex faces"
        ),
    ];
    if ctx.normal_cone_used {
        notes.push(NORMAL_SIDE_CONVENTION.to_string());
    }
    let mut keys: Vec<(usize, Connectivity)> = ctx.graphs.keys().copied().collect();
    keys.sort_unstable();
    for key in keys.into_iter().take(ctx.limits.max_object_summaries) {
        let g = &ctx.graphs[&key];
        notes.push(format!(
            "mesh {} under {:?}: {} shared edges, {} boundary edges, {} non-manifold edges, {} repeated-vertex faces",
            key.0, key.1, g.shared_edges, g.boundary_edges, g.nonmanifold_edges, g.degenerate_faces
        ));
    }
    // No success after a cancellation or deadline passed during the last stretch of work.
    ctx.budget.check()?;
    Ok(SelectionReport {
        schema: SELECTION_SCHEMA,
        query_sha256,
        membership_sha256,
        faces: set.len() as u64,
        objects: m.objects,
        per_object: m.per_object,
        per_object_truncated: m.per_object_truncated,
        area_mm2: m.area_mm2,
        bounds_mm: m.bounds_mm,
        metrics_connectivity: policy,
        components: m.components,
        boundary_edges: m.boundary_edges,
        boundary_length_mm: m.boundary_length_mm,
        metrics_unchecked: m.unchecked,
        growth: ctx.growth,
        boundary: Some(boundary),
        parts: ctx.parts,
        notes,
        diagnostics: ctx.diag.counts,
        examples: ctx.diag.examples,
        examples_truncated: ctx.diag.truncated,
        work_steps: ctx.budget.steps,
        charged_bytes: ctx.budget.charged(),
    })
}

/// Classify every boundary edge of the final set: a cut where a box/plane/slab predicate or a
/// grow's within/distance limit separated the two faces, natural otherwise.
fn classify_boundary(
    ctx: &mut Ctx<'_>,
    set: &FaceSet,
    policy: Connectivity,
    m: &metrics::Metrics,
) -> ModelResult<BoundaryReport> {
    if ctx.cut_leaves.is_empty() && ctx.grow_cuts.is_empty() {
        let edges = m.boundary_edges.unwrap_or(0);
        return Ok(BoundaryReport {
            boundary_edges: edges,
            boundary_length_mm: m.boundary_length_mm.unwrap_or(0.0),
            cut_edges: 0,
            cut_length_mm: 0.0,
            natural_edges: edges,
            cuts: Vec::new(),
            unchecked: m.unchecked.clone(),
        });
    }
    let mut pairs = std::mem::take(&mut ctx.grow_cuts);
    pairs.sort_unstable_by(|a, b| (a.1, a.2).cmp(&(b.1, b.2)));
    let leaves = std::mem::take(&mut ctx.cut_leaves);
    let mut cuts = Cuts::default();
    let (mut edges, mut length, mut natural) = (0_u64, 0.0, 0_u64);
    let faces = set.faces();
    let mut start = 0;
    while start < faces.len() {
        let object = faces[start].object;
        let mut end = start;
        while end < faces.len() && faces[end].object == object {
            end += 1;
        }
        let mesh = faces[start].mesh;
        let graph = ctx.graph(mesh, policy)?;
        for &here in &faces[start..end] {
            let p = ctx.world_corners(here);
            for (k, slot) in graph.slots[here.face].iter().enumerate() {
                let Slot::Shared(g) = *slot else { continue };
                let there = FaceRef {
                    object,
                    mesh,
                    face: g as usize,
                };
                if set.contains(there) {
                    continue;
                }
                ctx.budget.step(1 + leaves.len() as u64)?;
                let (a, b) = (p[k], p[(k + 1) % 3]);
                edges += 1;
                length += norm(sub(a, b));
                let kind = pairs
                    .binary_search_by(|x| (x.1, x.2).cmp(&(here, there)))
                    .ok()
                    .map(|i| pairs[i].0)
                    .or_else(|| {
                        leaves
                            .iter()
                            .find(|(_, l)| l.contains(here) != l.contains(there))
                            .map(|(kind, _)| *kind)
                    });
                match kind {
                    Some(kind) => cuts.add(kind, here, a, b, ctx.limits.max_examples),
                    None => natural += 1,
                }
            }
        }
        start = end;
    }
    let reports = cuts.reports();
    Ok(BoundaryReport {
        boundary_edges: edges,
        boundary_length_mm: length,
        cut_edges: reports.iter().map(|c| c.cut_edges).sum(),
        cut_length_mm: reports.iter().map(|c| c.cut_length_mm).sum(),
        natural_edges: natural,
        cuts: reports,
        unchecked: None,
    })
}

const QUERY_DOMAIN: &[u8] = b"3dp/selection-query/1\0";
const REPORT_DOMAIN: &[u8] = b"3dp/selection-report/1\0";
/// Serialized provenance bytes per charged work step.
const PROVENANCE_BYTES_PER_STEP: u64 = 64;

/// A digest fed directly by a serializer: nothing is materialized, and every written byte is
/// charged as work (one step per 64 bytes), so oversized provenance meets max_work_steps,
/// the deadline and cancellation instead of growing a buffer.
struct HashWriter<'b> {
    hash: Sha256,
    budget: &'b mut Budget,
    pending: u64,
    stopped: Option<ModelError>,
}

impl<'b> HashWriter<'b> {
    fn new(budget: &'b mut Budget, domain: &[u8]) -> Self {
        let mut hash = Sha256::new();
        hash.update(domain);
        Self {
            hash,
            budget,
            pending: 0,
            stopped: None,
        }
    }

    /// Stream `value` as compact JSON followed by a NUL separator (serialized JSON never
    /// contains a raw NUL, so the encoding is unambiguous).
    fn json<T: Serialize + ?Sized>(&mut self, value: &T, field: &str) -> ModelResult<()> {
        if let Err(e) = serde_json::to_writer(&mut *self, value) {
            return Err(self.stopped.take().unwrap_or_else(|| {
                invalid(field, format!("cannot encode selection provenance: {e}"))
            }));
        }
        self.hash.update([0_u8]);
        Ok(())
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.hash.update((bytes.len() as u64).to_le_bytes());
        self.hash.update(bytes);
    }

    fn finish(self) -> ModelResult<String> {
        self.budget.check()?;
        Ok(crate::evidence::hex_lower(&self.hash.finalize()))
    }
}

impl std::io::Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pending = self.pending.saturating_add(buf.len() as u64);
        let steps = self.pending / PROVENANCE_BYTES_PER_STEP;
        self.pending %= PROVENANCE_BYTES_PER_STEP;
        if let Err(e) = self.budget.step(steps) {
            self.stopped = Some(e);
            return Err(std::io::Error::other(
                "selection budget stopped provenance hashing",
            ));
        }
        self.hash.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Query digest: domain, query JSON, then each binding (name, membership digest) in name
/// order. Bound memberships are hashed under the same budget.
fn query_digest(
    budget: &mut Budget,
    query: &Query,
    bindings: &BTreeMap<String, FaceSet>,
) -> ModelResult<String> {
    let mut w = HashWriter::new(budget, QUERY_DOMAIN);
    w.json(query, "query")?;
    w.hash.update((bindings.len() as u64).to_le_bytes());
    for (name, set) in bindings {
        let membership = set.hash_membership(|n| w.budget.step(n))?;
        w.bytes(name.as_bytes());
        w.bytes(membership.as_bytes());
    }
    w.finish()
}

/// Report digest: domain, the caller's provenance JSON, then the membership digest.
fn report_digest(
    budget: &mut Budget,
    provenance: &serde_json::Value,
    membership_sha256: &str,
) -> ModelResult<String> {
    let mut w = HashWriter::new(budget, REPORT_DOMAIN);
    w.json(provenance, "provenance")?;
    w.bytes(membership_sha256.as_bytes());
    w.finish()
}

/// Whether any node of the query is a `part` query (which then works within
/// `max_part_work_steps`).
pub fn contains_part(query: &Query) -> bool {
    match query {
        Query::Part { .. } => true,
        Query::Grow { exclude, within, .. } => {
            exclude.as_deref().is_some_and(contains_part) || within.as_deref().is_some_and(contains_part)
        }
        Query::Union { of } | Query::Intersection { of } => of.iter().any(contains_part),
        Query::Difference { base, minus } => contains_part(base) || contains_part(minus),
        _ => false,
    }
}

/// Evaluate a query that uses no bound sets.
pub fn select(
    asset: &ModelAsset,
    query: &Query,
    options: &SelectOptions,
) -> ModelResult<Selection> {
    select_bound(asset, query, &BTreeMap::new(), options)
}

/// Evaluate a query whose `Query::Bound { name }` leaves resolve to caller-built sets, for
/// example a visible-polygon selection. Bound sets are revalidated against this asset;
/// their membership enters the provenance digest, not the query JSON.
pub fn select_bound(
    asset: &ModelAsset,
    query: &Query,
    bindings: &BTreeMap<String, FaceSet>,
    options: &SelectOptions,
) -> ModelResult<Selection> {
    let mut ctx = begin(asset, options, bindings)?;
    if contains_part(query) {
        ctx.budget.max_steps = options.limits.max_part_work_steps;
        ctx.budget.steps_field = "max_part_work_steps";
    }
    let query_sha256 = query_digest(&mut ctx.budget, query, bindings)?;
    let set = ctx.eval(query, 0)?;
    let membership_sha256 = set.hash_membership(|n| ctx.budget.step(n))?;
    let report = finish(ctx, &set, query_sha256, membership_sha256, options)?;
    Ok(Selection { set, report })
}

/// Report on a set assembled elsewhere. `provenance` is the caller's description of how
/// the set was produced (for example a saved-view id and polygon); it is hashed with the
/// membership digest and never interpreted here.
pub fn report(
    asset: &ModelAsset,
    set: &FaceSet,
    provenance: &serde_json::Value,
    options: &SelectOptions,
) -> ModelResult<SelectionReport> {
    let empty = BTreeMap::new();
    let mut ctx = begin(asset, options, &empty)?;
    for (i, &f) in set.faces().iter().enumerate() {
        if i % 4096 == 0 {
            ctx.budget.check()?;
        }
        check_face(asset, f)?;
    }
    ctx.budget.step(set.len() as u64)?;
    let membership_sha256 = set.hash_membership(|n| ctx.budget.step(n))?;
    let query_sha256 = report_digest(&mut ctx.budget, provenance, &membership_sha256)?;
    finish(ctx, set, query_sha256, membership_sha256, options)
}

#[cfg(test)]
mod tests;
