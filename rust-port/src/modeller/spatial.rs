//! Full-resolution world-space triangle BVH. Import provenance matrices are never reapplied.
//! Query limits cover traversal as well as narrow-phase work; exhaustion is never an empty hit.
use super::mesh::{ModelAsset, ModelError, ModelResult};
use serde::{Deserialize, Serialize};
use std::{
    mem::size_of,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FaceRef {
    pub object: usize,
    pub mesh: usize,
    pub face: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WorldTriangle {
    pub face: FaceRef,
    pub positions: [[f64; 3]; 3],
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RayHit {
    pub face: FaceRef,
    pub distance_mm: f64,
    pub barycentric: [f64; 3],
    pub position_mm: [f64; 3],
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RayQueryStats {
    pub node_visits: u64,
    pub candidate_tests: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpatialLimits {
    pub max_triangles: usize,
    pub max_bytes: u64,
    pub max_nodes: usize,
    pub max_candidate_tests: u64,
    pub max_node_visits: u64,
    pub max_elapsed_ms: u64,
    pub leaf_size: usize,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}
impl Default for SpatialLimits {
    fn default() -> Self {
        Self {
            max_triangles: 5_000_000,
            max_bytes: 1024 * 1024 * 1024,
            max_nodes: 2_000_000,
            max_candidate_tests: 20_000_000,
            max_node_visits: 100_000_000,
            max_elapsed_ms: 30_000,
            leaf_size: 8,
            cancellation: None,
        }
    }
}
pub(crate) fn failure(code: &str, field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new(code, message, 2);
    e.field = Some(field.into());
    e.hint = "Keep this query unchecked; correct its inputs or retry with an explicit sufficient resource budget.".into();
    e
}
fn budget_error(field: &str) -> ModelError {
    failure(
        "spatial_budget_exceeded",
        field,
        format!("Spatial query exceeds {field}"),
    )
}
fn checked_bytes(count: usize, width: usize) -> ModelResult<u64> {
    count
        .checked_mul(width)
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| budget_error("max_bytes"))
}
fn reserve<T>(v: &mut Vec<T>, count: usize) -> ModelResult<()> {
    v.try_reserve_exact(count)
        .map_err(|_| budget_error("allocation"))
}
pub(crate) struct Work<'a> {
    limits: &'a SpatialLimits,
    start: Instant,
    pub candidates: u64,
    pub nodes: u64,
}
impl<'a> Work<'a> {
    pub fn new(limits: &'a SpatialLimits) -> ModelResult<Self> {
        if limits.leaf_size == 0 {
            return Err(failure(
                "spatial_invalid_input",
                "leaf_size",
                "Leaf size must be positive",
            ));
        }
        let w = Self {
            limits,
            start: Instant::now(),
            candidates: 0,
            nodes: 0,
        };
        w.check_now()?;
        Ok(w)
    }
    pub fn check_now(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            let mut e = failure(
                "spatial_cancelled",
                "cancellation",
                "Spatial operation was cancelled",
            );
            e.exit_code = 130;
            return Err(e);
        }
        if self.start.elapsed() >= Duration::from_millis(self.limits.max_elapsed_ms) {
            return Err(budget_error("max_elapsed_ms"));
        }
        Ok(())
    }
    pub fn node(&mut self) -> ModelResult<()> {
        if self.nodes >= self.limits.max_node_visits {
            return Err(budget_error("max_node_visits"));
        }
        self.nodes += 1;
        if self.nodes & 255 == 0 {
            self.check_now()?;
        }
        Ok(())
    }
    pub fn candidate(&mut self) -> ModelResult<()> {
        if self.candidates >= self.limits.max_candidate_tests {
            return Err(budget_error("max_candidate_tests"));
        }
        self.candidates += 1;
        if self.candidates & 255 == 0 {
            self.check_now()?;
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct Aabb {
    pub lo: [f64; 3],
    pub hi: [f64; 3],
}
impl Aabb {
    pub(crate) fn triangle(t: &WorldTriangle) -> Self {
        Self {
            lo: std::array::from_fn(|k| {
                t.positions
                    .iter()
                    .map(|p| p[k])
                    .fold(f64::INFINITY, f64::min)
            }),
            hi: std::array::from_fn(|k| {
                t.positions
                    .iter()
                    .map(|p| p[k])
                    .fold(f64::NEG_INFINITY, f64::max)
            }),
        }
    }
    fn include(&mut self, b: Self) {
        for k in 0..3 {
            self.lo[k] = self.lo[k].min(b.lo[k]);
            self.hi[k] = self.hi[k].max(b.hi[k]);
        }
    }
    fn center(self, k: usize) -> f64 {
        self.lo[k] * 0.5 + self.hi[k] * 0.5
    }
    pub(crate) fn overlaps(self, b: Self, padding: f64) -> bool {
        // Subtract only ordered separated endpoints. Overflow means definitely farther than a
        // finite padding; unlike adding padding to coordinates, it cannot hide an overlap.
        (0..3).all(|k| {
            !((self.hi[k] < b.lo[k] && (b.lo[k] - self.hi[k]).next_down() > padding)
                || (b.hi[k] < self.lo[k] && (self.lo[k] - b.hi[k]).next_down() > padding))
        })
    }
    fn ray(self, origin: [f64; 3], direction: [f64; 3], mut near: f64, mut far: f64) -> bool {
        for k in 0..3 {
            if direction[k] == 0.0 {
                if origin[k] < self.lo[k] || origin[k] > self.hi[k] {
                    return false;
                }
            } else {
                let a = (self.lo[k] - origin[k]).next_down() / direction[k];
                let b = (self.hi[k] - origin[k]).next_up() / direction[k];
                near = near.max(a.min(b).next_down());
                far = far.min(a.max(b).next_up());
                if near > far {
                    return false;
                }
            }
        }
        true
    }
}
#[derive(Debug)]
struct Node {
    bounds: Aabb,
    begin: usize,
    end: usize,
    max_triangle_index: usize,
    children: Option<[usize; 2]>,
}
#[derive(Debug)]
struct ObjectRange {
    mesh: usize,
    begin: usize,
    count: usize,
}
#[derive(Debug)]
pub struct SpatialIndex {
    triangles: Vec<WorldTriangle>,
    boxes: Vec<Aabb>,
    order: Vec<usize>,
    nodes: Vec<Node>,
    objects: Vec<ObjectRange>,
    max_depth: usize,
    allocated_bytes: u64,
}
impl SpatialIndex {
    pub fn build(asset: &ModelAsset, limits: &SpatialLimits) -> ModelResult<Self> {
        Self::build_observed(asset, limits).0
    }
    /// Preserve the ordinary build and its resource refusals while exposing the
    /// work actually spent, including failed builds. Composite callers can clamp
    /// the sum of node/candidate caps to their remaining allowance before entry.
    pub fn build_observed(
        asset: &ModelAsset,
        limits: &SpatialLimits,
    ) -> (ModelResult<Self>, RayQueryStats) {
        let mut work = match Work::new(limits) {
            Ok(work) => work,
            Err(error) => return (Err(error), RayQueryStats::default()),
        };
        let result = (|| -> ModelResult<Self> {
            let mut count = 0usize;
            for (oi, object) in asset.objects.iter().enumerate() {
                work.node()?;
                let mesh = asset.meshes.get(object.mesh).ok_or_else(|| {
                    failure(
                        "spatial_invalid_input",
                        &format!("objects[{oi}].mesh"),
                        "Missing mesh",
                    )
                })?;
                if object.transform.iter().flatten().any(|x| !x.is_finite())
                    || object.transform[3] != [0., 0., 0., 1.]
                {
                    return Err(failure(
                        "spatial_invalid_input",
                        &format!("objects[{oi}].transform"),
                        "Expected a finite affine transform",
                    ));
                }
                count = count
                    .checked_add(mesh.triangles.len())
                    .ok_or_else(|| budget_error("max_triangles"))?;
                if count > limits.max_triangles {
                    return Err(budget_error("max_triangles"));
                }
            }
            let leaves = count.div_ceil(limits.leaf_size);
            let node_capacity = if count == 0 {
                0
            } else {
                leaves
                    .checked_next_power_of_two()
                    .and_then(|n| n.checked_mul(2))
                    .and_then(|n| n.checked_sub(1))
                    .ok_or_else(|| budget_error("max_nodes"))?
            };
            if node_capacity > limits.max_nodes {
                return Err(budget_error("max_nodes"));
            }
            let bytes = checked_bytes(
                count,
                size_of::<WorldTriangle>() + size_of::<Aabb>() + size_of::<usize>(),
            )?
            .checked_add(checked_bytes(node_capacity, size_of::<Node>())?)
            .and_then(|n| {
                checked_bytes(asset.objects.len(), size_of::<ObjectRange>())
                    .ok()
                    .and_then(|b| n.checked_add(b))
            })
            .ok_or_else(|| budget_error("max_bytes"))?;
            if bytes > limits.max_bytes {
                return Err(budget_error("max_bytes"));
            }
            let mut index = Self {
                triangles: Vec::new(),
                boxes: Vec::new(),
                order: Vec::new(),
                nodes: Vec::new(),
                objects: Vec::new(),
                max_depth: 0,
                allocated_bytes: bytes,
            };
            reserve(&mut index.triangles, count)?;
            reserve(&mut index.boxes, count)?;
            reserve(&mut index.order, count)?;
            reserve(&mut index.nodes, node_capacity)?;
            reserve(&mut index.objects, asset.objects.len())?;
            for (oi, object) in asset.objects.iter().enumerate() {
                let mesh = &asset.meshes[object.mesh];
                index.objects.push(ObjectRange {
                    mesh: object.mesh,
                    begin: index.triangles.len(),
                    count: mesh.triangles.len(),
                });
                for (fi, face) in mesh.triangles.iter().enumerate() {
                    work.node()?;
                    let mut positions = [[0.; 3]; 3];
                    for k in 0..3 {
                        let p = mesh.positions.get(face[k] as usize).ok_or_else(|| {
                            failure(
                                "spatial_invalid_input",
                                &format!("meshes[{}].triangles[{fi}]", object.mesh),
                                "Invalid vertex index",
                            )
                        })?;
                        if p.iter().any(|x| !x.is_finite()) {
                            return Err(failure(
                                "spatial_invalid_input",
                                "positions",
                                "Nonfinite position",
                            ));
                        }
                        for r in 0..3 {
                            let m = object.transform[r];
                            positions[k][r] = m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3];
                            if !positions[k][r].is_finite() {
                                return Err(failure(
                                    "spatial_invalid_input",
                                    "objects.transform",
                                    "World position is nonfinite",
                                ));
                            }
                        }
                    }
                    let triangle = WorldTriangle {
                        face: FaceRef {
                            object: oi,
                            mesh: object.mesh,
                            face: fi,
                        },
                        positions,
                    };
                    index.boxes.push(Aabb::triangle(&triangle));
                    index.order.push(index.triangles.len());
                    index.triangles.push(triangle);
                }
            }
            if count > 0 {
                index.build_node(0, count, 1, &mut work)?;
            }
            work.check_now()?;
            Ok(index)
        })();
        (
            result,
            RayQueryStats {
                node_visits: work.nodes,
                candidate_tests: work.candidates,
            },
        )
    }
    fn build_node(
        &mut self,
        begin: usize,
        end: usize,
        depth: usize,
        work: &mut Work<'_>,
    ) -> ModelResult<usize> {
        work.check_now()?;
        let mut bounds = self.boxes[self.order[begin]];
        let center = std::array::from_fn(|k| bounds.center(k));
        let mut centers = Aabb {
            lo: center,
            hi: center,
        };
        let mut max_triangle_index = self.order[begin];
        for &i in &self.order[begin + 1..end] {
            work.node()?;
            bounds.include(self.boxes[i]);
            max_triangle_index = max_triangle_index.max(i);
            for k in 0..3 {
                let center = self.boxes[i].center(k);
                centers.lo[k] = centers.lo[k].min(center);
                centers.hi[k] = centers.hi[k].max(center);
            }
        }
        let n = self.nodes.len();
        if n >= work.limits.max_nodes {
            return Err(budget_error("max_nodes"));
        }
        self.nodes.push(Node {
            bounds,
            begin,
            end,
            max_triangle_index,
            children: None,
        });
        self.max_depth = self.max_depth.max(depth);
        if end - begin > work.limits.leaf_size {
            // Long triangles can share their center on the longest geometry axis.
            // Split on center spread so that separation on another axis is retained.
            // Pruning still uses the union of full triangle bounds, never centers.
            let axis = (0..3)
                .max_by(|&a, &b| {
                    (centers.hi[a] - centers.lo[a]).total_cmp(&(centers.hi[b] - centers.lo[b]))
                })
                .unwrap();
            let mid = begin + (end - begin) / 2;
            let boxes = &self.boxes;
            // Fallible median partition can stop *inside* selection. A standard-library
            // comparator cannot abort when its deadline/candidate budget has been exceeded.
            partition(&mut self.order[begin..end], mid - begin, boxes, axis, work)?;
            let left = self.build_node(begin, mid, depth + 1, work)?;
            let right = self.build_node(mid, end, depth + 1, work)?;
            self.nodes[n].children = Some([left, right]);
        }
        Ok(n)
    }
    /// Storage admitted for this index during construction. A caller that already
    /// accounts for the borrowed index adds only query scratch to its outer budget;
    /// SpatialLimits::max_bytes still includes this index for every native query.
    pub fn allocated_bytes(&self) -> u64 {
        self.allocated_bytes
    }

    pub fn triangles(&self) -> &[WorldTriangle] {
        &self.triangles
    }
    /// Constant-time identity lookup; references the same full-resolution triangle storage.
    pub fn triangle(&self, face: FaceRef) -> Option<&WorldTriangle> {
        let object = self.objects.get(face.object)?;
        if face.mesh != object.mesh || face.face >= object.count {
            return None;
        }
        self.triangles.get(object.begin.checked_add(face.face)?)
    }
    pub fn bounds(&self) -> Option<[[f64; 3]; 2]> {
        self.nodes.first().map(|n| [n.bounds.lo, n.bounds.hi])
    }
    fn query_bytes(&self, extra: u64, limits: &SpatialLimits) -> ModelResult<()> {
        if self.triangles.len() > limits.max_triangles {
            return Err(budget_error("max_triangles"));
        }
        if self.nodes.len() > limits.max_nodes {
            return Err(budget_error("max_nodes"));
        }
        if self
            .allocated_bytes
            .checked_add(extra)
            .is_none_or(|n| n > limits.max_bytes)
        {
            return Err(budget_error("max_bytes"));
        }
        Ok(())
    }
    pub fn ray_hits(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        near: f64,
        far: f64,
        max_hits: usize,
        limits: &SpatialLimits,
    ) -> ModelResult<Vec<RayHit>> {
        self.ray_hits_clipped(origin, direction, near, far, max_hits, &[], limits)
    }
    /// Conservatively excludes triangles wholly outside a supplied kept half-space
    /// dot(n, p) + d >= 0 before ray classification. Partly clipped and uncertain
    /// triangles remain candidates; callers must still clip the returned point hits.
    /// Plane validation and each triangle/plane test consume the candidate budget.
    pub fn ray_hits_clipped(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        near: f64,
        far: f64,
        max_hits: usize,
        clip_planes: &[[f64; 4]],
        limits: &SpatialLimits,
    ) -> ModelResult<Vec<RayHit>> {
        self.ray_hits_clipped_counted(origin, direction, near, far, max_hits, clip_planes, limits)
            .map(|(hits, _)| hits)
    }

    /// The same query and refusals, with actual successful-query work exposed so
    /// a bounded multi-ray operation can debit one aggregate budget.
    pub fn ray_hits_clipped_counted(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        near: f64,
        far: f64,
        max_hits: usize,
        clip_planes: &[[f64; 4]],
        limits: &SpatialLimits,
    ) -> ModelResult<(Vec<RayHit>, RayQueryStats)> {
        let (result, stats) = self.ray_hits_clipped_observed(
            origin,
            direction,
            near,
            far,
            max_hits,
            clip_planes,
            limits,
        );
        result.map(|hits| (hits, stats))
    }

    /// The same traversal and refusal rules, with actual work returned even when
    /// a ray is numerically unresolved or a limit stops it. Callers must handle
    /// the error; these counts do not turn a failed ray into a clear miss.
    pub fn ray_hits_clipped_observed(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        near: f64,
        far: f64,
        max_hits: usize,
        clip_planes: &[[f64; 4]],
        limits: &SpatialLimits,
    ) -> (ModelResult<Vec<RayHit>>, RayQueryStats) {
        let mut work = match Work::new(limits) {
            Ok(work) => work,
            Err(e) => return (Err(e), RayQueryStats::default()),
        };
        let result = (|| -> ModelResult<Vec<RayHit>> {
            let norm = direction.iter().map(|v| v * v).sum::<f64>();
            if origin
                .iter()
                .chain(direction.iter())
                .any(|v| !v.is_finite())
                || !norm.is_finite()
                || (norm - 1.).abs() > 64. * f64::EPSILON
                || !near.is_finite()
                || !far.is_finite()
                || near < 0.
                || far < near
            {
                return Err(failure(
                    "spatial_invalid_input",
                    "ray",
                    "Expected finite origin, normalized direction and 0 <= near <= far",
                ));
            }
            if max_hits == 0 {
                return Err(failure(
                    "spatial_invalid_input",
                    "max_hits",
                    "Hit limit must be positive",
                ));
            }
            for (i, plane) in clip_planes.iter().enumerate() {
                work.candidate()?;
                if plane.iter().any(|v| !v.is_finite()) || plane[..3].iter().all(|v| *v == 0.) {
                    return Err(failure(
                        "spatial_invalid_input",
                        &format!("clip_planes[{i}]"),
                        "Expected a finite clip plane with a nonzero normal",
                    ));
                }
            }
            let hit_capacity = max_hits.min(self.triangles.len());
            let extra = checked_bytes(hit_capacity, size_of::<RayHit>())?
                .checked_add(checked_bytes(self.max_depth + 1, size_of::<usize>())?)
                .ok_or_else(|| budget_error("max_bytes"))?;
            self.query_bytes(extra, limits)?;
            let mut hits = Vec::new();
            reserve(&mut hits, hit_capacity)?;
            let mut stack = Vec::new();
            reserve(&mut stack, self.max_depth + 1)?;
            if !self.nodes.is_empty() {
                stack.push(0);
            }
            while let Some(id) = stack.pop() {
                work.node()?;
                let node = &self.nodes[id];
                if !node.bounds.ray(origin, direction, near, far) {
                    continue;
                }
                if let Some([left, right]) = node.children {
                    stack.push(right);
                    stack.push(left);
                } else {
                    'candidate: for &i in &self.order[node.begin..node.end] {
                        work.candidate()?;
                        if !self.boxes[i].ray(origin, direction, near, far) {
                            continue;
                        }
                        for &plane in clip_planes {
                            work.candidate()?;
                            if triangle_outside_plane(&self.triangles[i], plane) {
                                continue 'candidate;
                            }
                        }
                        if let Some(hit) =
                            ray_triangle(&self.triangles[i], origin, direction, near, far)?
                        {
                            if hits.len() == max_hits {
                                return Err(budget_error("max_hits"));
                            }
                            hits.push(hit);
                        }
                    }
                }
            }
            hits.sort_unstable_by(|a, b| {
                a.distance_mm
                    .total_cmp(&b.distance_mm)
                    .then(a.face.cmp(&b.face))
            });
            work.check_now()?;
            Ok(hits)
        })();
        (
            result,
            RayQueryStats {
                node_visits: work.nodes,
                candidate_tests: work.candidates,
            },
        )
    }
    /// Visits unordered distinct triangle pairs whose closed boxes overlap within padding.
    /// Candidate count includes per-leaf pair box tests, not only narrow-phase callbacks.
    pub(crate) fn visit_pairs(
        &self,
        padding: f64,
        work: &mut Work<'_>,
        extra_bytes: u64,
        mut visit: impl FnMut(&WorldTriangle, &WorldTriangle) -> ModelResult<()>,
    ) -> ModelResult<()> {
        if !padding.is_finite() || padding < 0. {
            return Err(failure(
                "spatial_invalid_input",
                "padding",
                "Expected finite nonnegative padding",
            ));
        }
        let bytes = extra_bytes
            .checked_add(checked_bytes(self.max_depth + 1, size_of::<usize>())?)
            .ok_or_else(|| budget_error("max_bytes"))?;
        self.query_bytes(bytes, work.limits)?;
        let mut stack = Vec::new();
        reserve(&mut stack, self.max_depth + 1)?;
        for i in 0..self.triangles.len() {
            if !self.nodes.is_empty() {
                stack.push(0);
            }
            while let Some(id) = stack.pop() {
                work.node()?;
                let node = &self.nodes[id];
                // Every descendant of this node would fail the j > i condition.
                // Charge the visit, then skip the entire already-processed subtree.
                if node.max_triangle_index <= i || !self.boxes[i].overlaps(node.bounds, padding) {
                    continue;
                }
                if let Some([left, right]) = node.children {
                    stack.push(right);
                    stack.push(left);
                } else {
                    for &j in &self.order[node.begin..node.end] {
                        if j <= i {
                            continue;
                        }
                        work.candidate()?;
                        if self.boxes[i].overlaps(self.boxes[j], padding) {
                            visit(&self.triangles[i], &self.triangles[j])?;
                        }
                    }
                }
            }
        }
        work.check_now()
    }
}
fn partition(
    order: &mut [usize],
    target: usize,
    boxes: &[Aabb],
    axis: usize,
    work: &mut Work<'_>,
) -> ModelResult<()> {
    let (mut lo, mut hi) = (0, order.len());
    while hi - lo > 1 {
        work.check_now()?;
        let pivot = lo + (hi - lo) / 2;
        order.swap(pivot, hi - 1);
        let key = order[hi - 1];
        let mut at = lo;
        for i in lo..hi - 1 {
            work.node()?;
            let value = order[i];
            if boxes[value]
                .center(axis)
                .total_cmp(&boxes[key].center(axis))
                .then(value.cmp(&key))
                .is_lt()
            {
                order.swap(at, i);
                at += 1;
            }
        }
        order.swap(at, hi - 1);
        if at == target {
            break;
        }
        if at < target {
            lo = at + 1;
        } else {
            hi = at;
        }
    }
    Ok(())
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|k| a[k] - b[k])
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
/// Outcome of a nearest-hit probe. `Unresolved` covers a numerically ambiguous candidate
/// (edge/vertex or grazing contact inside the searched interval), invalid input or an
/// exhausted per-ray node allowance; it is never reported as a miss.
#[derive(Debug, Clone, PartialEq)]
pub enum FirstHit {
    Hit(RayHit),
    Miss,
    Unresolved,
}
impl SpatialIndex {
    /// Nearest hit in [near, far] with front-to-back traversal and a shrinking far bound.
    /// Designed for dense multi-ray screens: no allocation per ray (the caller owns `stack`),
    /// no clock read; the caller bounds the number of rays and elapsed time, and each ray is
    /// bounded by `max_node_visits`. Work is added to `stats`.
    pub fn first_hit(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        near: f64,
        far: f64,
        max_node_visits: u64,
        stack: &mut Vec<(usize, f64)>,
        stats: &mut RayQueryStats,
    ) -> FirstHit {
        let norm = direction.iter().map(|v| v * v).sum::<f64>();
        if origin.iter().chain(direction.iter()).any(|v| !v.is_finite())
            || (norm - 1.).abs() > 1e-9
            || !near.is_finite()
            || !far.is_finite()
            || near < 0.
            || far < near
        {
            return FirstHit::Unresolved;
        }
        stack.clear();
        let mut best: Option<RayHit> = None;
        let mut limit = far;
        // Ambiguous candidates are re-tested against the final nearest distance: one lying
        // wholly beyond the accepted hit cannot change it. More than 8 stays unresolved.
        let mut ambiguous = [usize::MAX; 8];
        let mut ambiguous_count = 0_usize;
        let mut visits = 0_u64;
        if let Some(root) = self.nodes.first() {
            if let Some(t) = root.bounds.ray_entry(origin, direction, near, limit) {
                stack.push((0, t));
            }
        }
        while let Some((id, entry)) = stack.pop() {
            if entry > limit {
                continue;
            }
            visits += 1;
            stats.node_visits += 1;
            if visits > max_node_visits {
                return FirstHit::Unresolved;
            }
            let node = &self.nodes[id];
            if let Some([left, right]) = node.children {
                let a = self.nodes[left].bounds.ray_entry(origin, direction, near, limit);
                let b = self.nodes[right].bounds.ray_entry(origin, direction, near, limit);
                match (a, b) {
                    (Some(ta), Some(tb)) => {
                        // Push the farther child first so the nearer one is visited next.
                        if ta <= tb {
                            stack.push((right, tb));
                            stack.push((left, ta));
                        } else {
                            stack.push((left, ta));
                            stack.push((right, tb));
                        }
                    }
                    (Some(ta), None) => stack.push((left, ta)),
                    (None, Some(tb)) => stack.push((right, tb)),
                    (None, None) => {}
                }
            } else {
                for &i in &self.order[node.begin..node.end] {
                    stats.candidate_tests += 1;
                    if !self.boxes[i].ray(origin, direction, near, limit) {
                        continue;
                    }
                    match ray_triangle(&self.triangles[i], origin, direction, near, limit) {
                        Ok(Some(hit)) => {
                            if best.as_ref().is_none_or(|b| {
                                hit.distance_mm < b.distance_mm
                                    || (hit.distance_mm == b.distance_mm && hit.face < b.face)
                            }) {
                                limit = hit.distance_mm;
                                best = Some(hit);
                            }
                        }
                        Ok(None) => {}
                        Err(_) => {
                            if ambiguous_count == ambiguous.len() {
                                return FirstHit::Unresolved;
                            }
                            ambiguous[ambiguous_count] = i;
                            ambiguous_count += 1;
                        }
                    }
                }
            }
        }
        for &i in &ambiguous[..ambiguous_count] {
            let Some(hit) = &best else {
                return FirstHit::Unresolved;
            };
            // Strictly before the accepted hit (with its own rounding allowance) or at it.
            let bound = hit.distance_mm * (1. - 1e-9) - 1e-12;
            if bound <= near
                || !matches!(
                    ray_triangle(&self.triangles[i], origin, direction, near, bound),
                    Ok(None)
                )
            {
                return FirstHit::Unresolved;
            }
        }
        match best {
            Some(hit) => FirstHit::Hit(hit),
            None => FirstHit::Miss,
        }
    }
}
impl Aabb {
    /// Conservative slab entry parameter, or None when the ray segment misses the box.
    fn ray_entry(self, origin: [f64; 3], direction: [f64; 3], near: f64, far: f64) -> Option<f64> {
        let (mut lo, mut hi) = (near, far);
        for k in 0..3 {
            if direction[k] == 0.0 {
                if origin[k] < self.lo[k] || origin[k] > self.hi[k] {
                    return None;
                }
            } else {
                let a = (self.lo[k] - origin[k]).next_down() / direction[k];
                let b = (self.hi[k] - origin[k]).next_up() / direction[k];
                lo = lo.max(a.min(b).next_down());
                hi = hi.min(a.max(b).next_up());
                if lo > hi {
                    return None;
                }
            }
        }
        Some(lo)
    }
}
// Outward rounding encloses exact arithmetic on represented inputs. Failed proofs
// stay uncertain; these bounds also serve intersection clearance checks.
#[derive(Clone, Copy)]
pub(crate) struct Interval {
    pub(crate) lo: f64,
    pub(crate) hi: f64,
}
impl Interval {
    fn bounds(lo: f64, hi: f64) -> Self {
        if lo.is_nan() || hi.is_nan() {
            Self {
                lo: f64::NEG_INFINITY,
                hi: f64::INFINITY,
            }
        } else {
            Self { lo, hi }
        }
    }
    pub(crate) fn point(v: f64) -> Self {
        Self { lo: v, hi: v }
    }
    pub(crate) fn add(self, b: Self) -> Self {
        Self::bounds((self.lo + b.lo).next_down(), (self.hi + b.hi).next_up())
    }
    pub(crate) fn sub(self, b: Self) -> Self {
        Self::bounds((self.lo - b.hi).next_down(), (self.hi - b.lo).next_up())
    }
    pub(crate) fn mul(self, b: Self) -> Self {
        let v = [
            self.lo * b.lo,
            self.lo * b.hi,
            self.hi * b.lo,
            self.hi * b.hi,
        ];
        if v.iter().any(|v| v.is_nan()) {
            return Self {
                lo: f64::NEG_INFINITY,
                hi: f64::INFINITY,
            };
        }
        Self {
            lo: v.into_iter().fold(f64::INFINITY, f64::min).next_down(),
            hi: v.into_iter().fold(f64::NEG_INFINITY, f64::max).next_up(),
        }
    }
}
pub(crate) fn difference(a: [f64; 3], b: [f64; 3]) -> [Interval; 3] {
    std::array::from_fn(|k| Interval::point(a[k]).sub(Interval::point(b[k])))
}
pub(crate) fn cross_interval(a: [Interval; 3], b: [Interval; 3]) -> [Interval; 3] {
    std::array::from_fn(|k| {
        a[(k + 1) % 3]
            .mul(b[(k + 2) % 3])
            .sub(a[(k + 2) % 3].mul(b[(k + 1) % 3]))
    })
}
pub(crate) fn dot_interval(a: [Interval; 3], b: [Interval; 3]) -> Interval {
    a[0].mul(b[0]).add(a[1].mul(b[1])).add(a[2].mul(b[2]))
}
fn triangle_outside_plane(t: &WorldTriangle, plane: [f64; 4]) -> bool {
    let normal = [plane[0], plane[1], plane[2]].map(Interval::point);
    t.positions.iter().all(|p| {
        dot_interval(p.map(Interval::point), normal)
            .add(Interval::point(plane[3]))
            .hi
            < 0.
    })
}
fn ray_segment_separated_from_plane(
    t: &WorldTriangle,
    origin: [f64; 3],
    direction: [f64; 3],
    near: f64,
    far: f64,
) -> bool {
    // Include edge subtraction and all ray parameters in the bound. A rounded zero
    // determinant alone cannot certify parallelism. A strict sign over this entire
    // segment proves a miss even for a parallel ray passing the triangle's AABB.
    let normal = cross_interval(
        difference(t.positions[1], t.positions[0]),
        difference(t.positions[2], t.positions[0]),
    );
    let offset = dot_interval(normal, difference(origin, t.positions[0]));
    let rate = dot_interval(normal, direction.map(Interval::point));
    let signed_distance = offset.add(rate.mul(Interval { lo: near, hi: far }));
    signed_distance.lo > 0. || signed_distance.hi < 0.
}
fn ray_triangle(
    t: &WorldTriangle,
    origin: [f64; 3],
    direction: [f64; 3],
    near: f64,
    far: f64,
) -> ModelResult<Option<RayHit>> {
    let ambiguous = || {
        failure(
            "spatial_numerical_ambiguity",
            "ray",
            format!(
                "Ray/triangle calculation is unresolved at object {}, mesh {}, face {}",
                t.face.object, t.face.mesh, t.face.face
            ),
        )
    };
    let e1 = sub(t.positions[1], t.positions[0]);
    let e2 = sub(t.positions[2], t.positions[0]);
    let p = cross(direction, e2);
    let det = dot(e1, p);
    // Bound the products *before* the cross-product subtraction. Using abs(p[k])
    // here would hide cancellation inside p and accept an ill-conditioned grazing ray.
    let determinant_scale: f64 = (0..3)
        .map(|k| {
            let i = (k + 1) % 3;
            let j = (k + 2) % 3;
            e1[k].abs() * ((direction[i] * e2[j]).abs() + (direction[j] * e2[i]).abs())
        })
        .sum();
    let det_bound = 64. * f64::EPSILON * determinant_scale;
    if !det.is_finite() || !det_bound.is_finite() || det.abs() <= det_bound {
        if ray_segment_separated_from_plane(t, origin, direction, near, far) {
            return Ok(None);
        }
        return Err(ambiguous());
    }
    let offset = sub(origin, t.positions[0]);
    let q = cross(offset, e1);
    let u = dot(offset, p) / det;
    let v = dot(direction, q) / det;
    let distance = dot(e2, q) / det;
    if [u, v, distance].iter().any(|x| !x.is_finite()) {
        return Err(ambiguous());
    }
    let condition = (determinant_scale / det.abs()).max(1.);
    let eps = 128. * f64::EPSILON * (1. + u.abs() + v.abs()) * condition;
    if u < -eps || v < -eps || u + v > 1. + eps {
        return Ok(None);
    }
    // A small negative barycentric could be a rounding-induced false first hit. Do not turn it
    // into unique success. Exact edge/vertex hits remain in the list for the picker's tie logic.
    if u < 0. || v < 0. || u + v > 1. {
        return Err(ambiguous());
    }
    if (u != 0. && u < eps) || (v != 0. && v < eps) || (u + v != 1. && 1. - u - v < eps) {
        return Err(ambiguous());
    }
    let numerator_scale: f64 = (0..3)
        .map(|k| {
            let i = (k + 1) % 3;
            let j = (k + 2) % 3;
            e2[k].abs() * ((offset[i] * e1[j]).abs() + (offset[j] * e1[i]).abs())
        })
        .sum();
    let distance_error =
        128. * f64::EPSILON * (numerator_scale / det.abs() + distance.abs() * condition);
    if !distance_error.is_finite() {
        return Err(ambiguous());
    }
    if distance < near || distance > far {
        if (distance + distance_error).next_up() < near
            || (distance - distance_error).next_down() > far
        {
            return Ok(None);
        }
        return Err(ambiguous());
    }
    let barycentric = [1. - u - v, u, v];
    let position_mm = std::array::from_fn(|k| origin[k] + distance * direction[k]);
    if position_mm.iter().any(|v| !v.is_finite()) {
        return Err(ambiguous());
    }
    Ok(Some(RayHit {
        face: t.face,
        distance_mm: distance,
        barycentric,
        position_mm,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelObject};
    use std::collections::BTreeSet;
    #[test]
    fn concise_limits_default_missing_fields_and_reject_unknown_fields() {
        let limits: SpatialLimits =
            serde_json::from_value(serde_json::json!({"max_candidate_tests":7})).unwrap();
        let defaults = SpatialLimits::default();
        assert_eq!(limits.max_candidate_tests, 7);
        assert_eq!(limits.max_bytes, defaults.max_bytes);
        assert_eq!(limits.leaf_size, defaults.leaf_size);
        assert!(limits.cancellation.is_none());
        assert!(
            serde_json::from_value::<SpatialLimits>(serde_json::json!({"max_candidate_test":7}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<SpatialLimits>(serde_json::json!({"max_candidate_tests":-1}))
                .is_err()
        );
        let invalid: SpatialLimits =
            serde_json::from_value(serde_json::json!({"leaf_size":0})).unwrap();
        assert_eq!(
            Work::new(&invalid).err().unwrap().code,
            "spatial_invalid_input"
        );
    }
    fn asset(triangles: &[[[f64; 3]; 3]]) -> ModelAsset {
        ModelAsset {
            meshes: vec![Mesh {
                id: "fixture".into(),
                positions: triangles.iter().flatten().copied().collect(),
                triangles: (0..triangles.len())
                    .map(|i| [(i * 3) as u32, (i * 3 + 1) as u32, (i * 3 + 2) as u32])
                    .collect(),
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None; triangles.len()],
            }],
            objects: vec![ModelObject {
                id: "object".into(),
                name: "fixture".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    fn triangle(z: f64) -> [[f64; 3]; 3] {
        [[0., 0., z], [1., 0., z], [0., 1., z]]
    }
    fn assert_close(a: [f64; 3], b: [f64; 3]) {
        for k in 0..3 {
            assert!((a[k] - b[k]).abs() < 1e-12, "{a:?} != {b:?}");
        }
    }
    type FacePairs = BTreeSet<(FaceRef, FaceRef)>;
    fn integer_box_pairs(triangles: &[WorldTriangle], padding: i64) -> FacePairs {
        // Independent exact integer interval oracle for these small authored inputs.
        // Do not use the production Aabb/overlaps functions to decide expected pairs.
        let bounds: Vec<_> = triangles
            .iter()
            .map(|t| {
                let p = t.positions.map(|p| {
                    p.map(|v| {
                        assert_eq!(v, v as i64 as f64);
                        v as i64
                    })
                });
                (
                    std::array::from_fn::<_, 3, _>(|k| p.iter().map(|p| p[k]).min().unwrap()),
                    std::array::from_fn::<_, 3, _>(|k| p.iter().map(|p| p[k]).max().unwrap()),
                )
            })
            .collect();
        let mut pairs = FacePairs::new();
        for i in 0..triangles.len() {
            for j in i + 1..triangles.len() {
                let ((lo_a, hi_a), (lo_b, hi_b)) = (bounds[i], bounds[j]);
                if (0..3).all(|k| lo_a[k] <= hi_b[k] + padding && lo_b[k] <= hi_a[k] + padding) {
                    pairs.insert((triangles[i].face, triangles[j].face));
                }
            }
        }
        pairs
    }
    fn collected_pairs(
        index: &SpatialIndex,
        padding: f64,
        limits: &SpatialLimits,
    ) -> (FacePairs, u64, u64) {
        let mut pairs = FacePairs::new();
        let mut work = Work::new(limits).unwrap();
        index
            .visit_pairs(padding, &mut work, 0, |a, b| {
                assert!(
                    a.face < b.face,
                    "Self/reversed original pair: {:?} {:?}",
                    a.face,
                    b.face
                );
                assert!(std::ptr::eq(index.triangle(a.face).unwrap(), a));
                assert!(std::ptr::eq(index.triangle(b.face).unwrap(), b));
                assert!(pairs.insert((a.face, b.face)), "Duplicate pair callback");
                Ok(())
            })
            .unwrap();
        (pairs, work.candidates, work.nodes)
    }
    fn assert_tree_ranges_and_bounds(index: &SpatialIndex) {
        let mut ids = index.order.clone();
        ids.sort_unstable();
        assert_eq!(ids, (0..index.triangles.len()).collect::<Vec<_>>());
        for node in &index.nodes {
            assert!(node.begin < node.end && node.end <= index.order.len());
            assert_eq!(
                node.max_triangle_index,
                *index.order[node.begin..node.end].iter().max().unwrap()
            );
            for &i in &index.order[node.begin..node.end] {
                for p in index.triangles[i].positions {
                    assert!((0..3).all(|k| node.bounds.lo[k] <= p[k] && p[k] <= node.bounds.hi[k]));
                }
            }
            if let Some([left, right]) = node.children {
                let (left, right) = (&index.nodes[left], &index.nodes[right]);
                assert_eq!((left.begin, left.end), (node.begin, right.begin));
                assert_eq!(right.end, node.end);
            }
        }
    }
    #[test]
    fn world_instances_and_constant_time_identity_lookup_apply_only_object_transform() {
        let mut model = asset(&[triangle(0.)]);
        model.source_to_mm_z_up[0][0] = 1000.;
        model.normalization[2][2] = 17.;
        model.objects[0].transform = [
            [2., 0., 0., 0.],
            [0., 3., 0., 0.],
            [0., 0., 4., 3.],
            [0., 0., 0., 1.],
        ];
        let mut instance = model.objects[0].clone();
        instance.transform = IDENTITY;
        instance.transform[2][3] = 7.;
        model.objects.push(instance);
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&model, &limits).unwrap();
        assert_eq!(index.triangles().len(), 2);
        assert_eq!(index.bounds(), Some([[0., 0., 3.], [2., 3., 7.]]));
        let face = FaceRef {
            object: 0,
            mesh: 0,
            face: 0,
        };
        assert!(std::ptr::eq(
            index.triangle(face).unwrap(),
            &index.triangles()[0]
        ));
        assert_eq!(
            index.triangle(face).unwrap().positions,
            [[0., 0., 3.], [2., 0., 3.], [0., 3., 3.]]
        );
        for face in [
            FaceRef { mesh: 1, ..face },
            FaceRef { face: 1, ..face },
            FaceRef { object: 2, ..face },
        ] {
            assert!(index.triangle(face).is_none());
        }
        let hits = index
            .ray_hits([0.2, 0.2, 10.], [0., 0., -1.], 0., 20., 8, &limits)
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].face,
            FaceRef {
                object: 1,
                mesh: 0,
                face: 0
            }
        );
        assert_eq!(hits[1].face, face);
        assert_eq!(hits[0].distance_mm, 3.);
        assert_eq!(hits[1].distance_mm, 7.);
        assert_close(hits[0].position_mm, [0.2, 0.2, 7.]);
        assert_close(hits[1].barycentric, [1. - 0.1 - 0.2 / 3., 0.1, 0.2 / 3.]);
    }
    #[test]
    fn observed_build_retains_work_on_success_and_mid_build_refusal() {
        let model = asset(&[triangle(3.)]);
        let (result, spent) = SpatialIndex::build_observed(&model, &SpatialLimits::default());
        let index = result.unwrap();
        assert_eq!(index.triangles()[0].positions, triangle(3.));
        assert_eq!(
            spent,
            RayQueryStats {
                node_visits: 2,
                candidate_tests: 0
            }
        );
        assert!(index.allocated_bytes() > 0);
        let limits = SpatialLimits {
            max_node_visits: 1,
            ..SpatialLimits::default()
        };
        let (result, spent) = SpatialIndex::build_observed(&model, &limits);
        assert_eq!(
            result.unwrap_err().field.as_deref(),
            Some("max_node_visits")
        );
        assert_eq!(
            spent,
            RayQueryStats {
                node_visits: 1,
                candidate_tests: 0
            }
        );
    }
    #[test]
    fn analytical_parallel_layers_are_sorted_without_losing_full_resolution_faces() {
        let model = asset(
            &(0..32)
                .rev()
                .map(|i| triangle(i as f64))
                .collect::<Vec<_>>(),
        );
        let limits = SpatialLimits {
            leaf_size: 2,
            ..SpatialLimits::default()
        };
        let index = SpatialIndex::build(&model, &limits).unwrap();
        let hits = index
            .ray_hits([0.25, 0.25, 40.], [0., 0., -1.], 0., 100., 32, &limits)
            .unwrap();
        assert_eq!(hits.len(), 32);
        for (i, h) in hits.iter().enumerate() {
            assert_eq!(h.distance_mm, 9. + i as f64);
            assert_eq!(h.face.face, i);
            assert_close(h.barycentric, [0.5, 0.25, 0.25]);
        }
        let clipped = index
            .ray_hits([0.25, 0.25, 40.], [0., 0., -1.], 15.5, 17.5, 32, &limits)
            .unwrap();
        assert_eq!(
            clipped.iter().map(|h| h.distance_mm).collect::<Vec<_>>(),
            vec![16., 17.]
        );
        assert!(
            index
                .ray_hits([2., 2., 40.], [0., 0., -1.], 0., 100., 32, &limits)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn shared_edge_ray_retains_both_hits_and_max_hits_is_not_silent_truncation() {
        let model = asset(&[triangle(0.), [[1., 1., 0.], [0., 1., 0.], [1., 0., 0.]]]);
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&model, &limits).unwrap();
        let hits = index
            .ray_hits([0.5, 0.5, 1.], [0., 0., -1.], 0., 2., 2, &limits)
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].distance_mm, hits[1].distance_mm);
        assert_ne!(hits[0].face, hits[1].face);
        assert!(hits.iter().all(|h| h.barycentric.contains(&0.)));
        let error = index
            .ray_hits([0.5, 0.5, 1.], [0., 0., -1.], 0., 2., 1, &limits)
            .unwrap_err();
        assert_eq!(error.code, "spatial_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_hits"));
    }
    #[test]
    fn counted_ray_preserves_hits_and_charges_exact_leaf_and_clip_work() {
        let model = asset(&[triangle(0.), triangle(1.)]);
        let limits = SpatialLimits::default(); // both faces in one leaf
        let index = SpatialIndex::build(&model, &limits).unwrap();
        let (hits, work) = index
            .ray_hits_clipped_counted([0.25, 0.25, 2.], [0., 0., -1.], 0., 3., 2, &[], &limits)
            .unwrap();
        assert_eq!(
            work,
            RayQueryStats {
                node_visits: 1,
                candidate_tests: 2
            }
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits,
            index
                .ray_hits_clipped([0.25, 0.25, 2.], [0., 0., -1.], 0., 3., 2, &[], &limits,)
                .unwrap()
        );
        let (_, clipped_work) = index
            .ray_hits_clipped_counted(
                [0.25, 0.25, 2.],
                [0., 0., -1.],
                0.,
                3.,
                2,
                &[[0., 0., 1., -0.5]],
                &limits,
            )
            .unwrap();
        // One plane validation, two candidate boxes and two triangle/plane tests.
        assert_eq!(
            clipped_work,
            RayQueryStats {
                node_visits: 1,
                candidate_tests: 5
            }
        );
        let remaining = SpatialLimits {
            max_candidate_tests: 1,
            ..limits.clone()
        };
        let error = index
            .ray_hits_clipped_counted([0.25, 0.25, 2.], [0., 0., -1.], 0., 3., 2, &[], &remaining)
            .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("max_candidate_tests"));
        let (miss, miss_work) = index
            .ray_hits_clipped_counted([10., 10., 2.], [0., 0., -1.], 0., 3., 2, &[], &limits)
            .unwrap();
        assert!(miss.is_empty());
        assert_eq!(
            miss_work,
            RayQueryStats {
                node_visits: 1,
                candidate_tests: 0
            }
        );
    }
    #[test]
    fn unresolved_ray_reports_completed_work_without_changing_counted_refusal() {
        let limits = SpatialLimits::default();
        let degenerate = SpatialIndex::build(
            &asset(&[[[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]]]),
            &limits,
        )
        .unwrap();
        let args = ([0.5, 0., 1.], [0., 0., -1.]);
        let (outcome, stats) =
            degenerate.ray_hits_clipped_observed(args.0, args.1, 0., 2., 2, &[], &limits);
        assert_eq!(outcome.unwrap_err().code, "spatial_numerical_ambiguity");
        assert_eq!(
            stats,
            RayQueryStats {
                node_visits: 1,
                candidate_tests: 1
            }
        );
        assert_eq!(
            degenerate
                .ray_hits_clipped_counted(args.0, args.1, 0., 2., 2, &[], &limits)
                .unwrap_err()
                .code,
            "spatial_numerical_ambiguity"
        );

        let bounded = SpatialLimits {
            max_candidate_tests: 0,
            ..limits
        };
        let (outcome, stats) =
            degenerate.ray_hits_clipped_observed(args.0, args.1, 0., 2., 2, &[], &bounded);
        let error = outcome.unwrap_err();
        assert_eq!(error.code, "spatial_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_candidate_tests"));
        assert_eq!(
            stats,
            RayQueryStats {
                node_visits: 1,
                candidate_tests: 0
            }
        );
    }
    #[test]
    fn invalid_ray_and_degenerate_candidate_are_not_clear_misses() {
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&asset(&[triangle(0.)]), &limits).unwrap();
        for (origin, dir, near, far) in [
            ([0., 0., 1.], [0., 0., -2.], 0., 2.),
            ([f64::NAN, 0., 1.], [0., 0., -1.], 0., 2.),
            ([0., 0., 1.], [0., 0., -1.], 2., 1.),
        ] {
            assert_eq!(
                index
                    .ray_hits(origin, dir, near, far, 2, &limits)
                    .unwrap_err()
                    .code,
                "spatial_invalid_input"
            );
        }
        let degenerate = SpatialIndex::build(
            &asset(&[[[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]]]),
            &limits,
        )
        .unwrap();
        assert_eq!(
            degenerate
                .ray_hits([0.5, 0., 1.], [0., 0., -1.], 0., 2., 2, &limits)
                .unwrap_err()
                .code,
            "spatial_numerical_ambiguity"
        );
        assert_eq!(
            index
                .ray_hits([0.25, 0.25, 0.], [1., 0., 0.], 0., 2., 2, &limits)
                .unwrap_err()
                .code,
            "spatial_numerical_ambiguity"
        );
    }
    #[test]
    fn parallel_disjoint_plane_is_a_miss_even_when_its_box_meets_the_ray() {
        // Sol2's exact repro: the ray has x+y=0, the triangle has x+y=1.
        let parallel = [[0., 1., 0.], [1., 0., 0.], [0., 1., 2.]];
        let origin = [0., 0., 10.];
        let direction = [0., 0., -1.];
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&asset(&[parallel]), &limits).unwrap();
        assert!(index.boxes[0].ray(origin, direction, 1., 30.));
        assert!(
            index
                .ray_hits(origin, direction, 1., 30., 1, &limits)
                .unwrap()
                .is_empty()
        );
        let visible = [[-4., -4., -2.], [4., -4., -2.], [0., 4., -2.]];
        let index = SpatialIndex::build(&asset(&[parallel, visible]), &limits).unwrap();
        let hits = index
            .ray_hits(origin, direction, 1., 30., 1, &limits)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].face,
            FaceRef {
                object: 0,
                mesh: 0,
                face: 1
            }
        );
        assert_eq!(hits[0].distance_mm, 12.);
        assert_eq!(hits[0].position_mm, [0., 0., -2.]);
        assert_eq!(hits[0].barycentric, [0.25, 0.25, 0.5]);
    }
    #[test]
    fn visibility_query_excludes_fully_clipped_coplanar_blocker_only() {
        let blocker = [[0., -1., 2.], [0., 1., 2.], [0., 0., 4.]];
        let visible = [[-4., -4., 0.], [4., -4., 0.], [0., 4., 0.]];
        let source = asset(&[blocker, visible]);
        let retained = source.clone();
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&source, &limits).unwrap();
        let query = |planes: &[[f64; 4]]| {
            index.ray_hits_clipped([0., 0., 10.], [0., 0., -1.], 1., 30., 1, planes, &limits)
        };
        // Scaling a plane by a positive factor leaves the kept half-space unchanged.
        let hits = query(&[[0., 0., -2., 2.]]).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].face,
            FaceRef {
                object: 0,
                mesh: 0,
                face: 1
            }
        );
        assert_eq!(hits[0].distance_mm, 10.);
        assert_eq!(hits[0].position_mm, [0.; 3]);
        assert_eq!(hits[0].barycentric, [0.25, 0.25, 0.5]);
        assert_eq!(index.triangles()[0].positions, blocker);
        assert_eq!(index.triangles()[1].positions, visible);
        assert_eq!(source, retained);
        // No clipping, partial clipping, and a retained boundary all leave a real
        // coplanar candidate. None may silently produce a unique/background result.
        for planes in [vec![], vec![[0., 0., -1., 3.]], vec![[1., 0., 0., 0.]]] {
            assert_eq!(
                query(&planes).unwrap_err().code,
                "spatial_numerical_ambiguity"
            );
        }
    }
    #[test]
    fn clip_plane_work_inputs_and_retained_hits_obey_limits() {
        let limits = SpatialLimits::default();
        let source = asset(&[triangle(0.), triangle(1.)]);
        let index = SpatialIndex::build(&source, &limits).unwrap();
        let plane = [[0., 0., 1., 2.]]; // Retains both faces.
        let query = |planes: &[[f64; 4]], max_hits, limits: &SpatialLimits| {
            index.ray_hits_clipped(
                [0.25, 0.25, 3.],
                [0., 0., -1.],
                0.,
                4.,
                max_hits,
                planes,
                limits,
            )
        };
        let mut bounded = limits.clone();
        // One plane validation, two triangle candidates, two triangle/plane checks.
        bounded.max_candidate_tests = 5;
        assert_eq!(query(&plane, 2, &bounded).unwrap().len(), 2);
        bounded.max_candidate_tests = 4;
        let e = query(&plane, 2, &bounded).unwrap_err();
        assert_eq!(e.code, "spatial_budget_exceeded");
        assert_eq!(e.field.as_deref(), Some("max_candidate_tests"));
        assert_eq!(
            query(&plane, 1, &limits).unwrap_err().field.as_deref(),
            Some("max_hits")
        );
        for bad in [[0.; 4], [f64::NAN, 0., 1., 0.], [0., 0., 1., f64::INFINITY]] {
            let e = query(&[bad], 2, &limits).unwrap_err();
            assert_eq!(e.code, "spatial_invalid_input");
            assert_eq!(e.field.as_deref(), Some("clip_planes[0]"));
        }
        bounded.max_candidate_tests = 1;
        // Even plane validation on an empty index is charged and cannot scan
        // unbounded input before the first traversal check.
        let empty = SpatialIndex::build(&asset(&[]), &limits).unwrap();
        assert_eq!(
            empty
                .ray_hits_clipped([0.; 3], [0., 0., 1.], 0., 1., 1, &[plane[0]; 2], &bounded)
                .unwrap_err()
                .field
                .as_deref(),
            Some("max_candidate_tests")
        );
    }
    #[test]
    fn uncertain_clip_plane_arithmetic_cannot_certify_exclusion() {
        let face = FaceRef {
            object: 0,
            mesh: 0,
            face: 0,
        };
        let t = WorldTriangle {
            face,
            positions: [
                [1e16, 1e16, 0.],
                [1e16, 1e16, 1.],
                [1e16 + 2., 1e16 + 2., 0.],
            ],
        };
        // Nominal x-y-1 is negative, but the outward bounds do not prove it.
        assert!(!triangle_outside_plane(&t, [1., -1., 0., -1.]));
        let huge = WorldTriangle {
            face,
            positions: [[f64::MAX, f64::MAX, 0.]; 3],
        };
        assert!(!triangle_outside_plane(&huge, [2., -2., 0., -1.]));
        let unresolved_sum = Interval::point(f64::INFINITY).add(Interval::point(f64::NEG_INFINITY));
        assert_eq!(unresolved_sum.lo, f64::NEG_INFINITY);
        assert_eq!(unresolved_sum.hi, f64::INFINITY);
    }
    #[test]
    fn cancellation_inside_ray_determinant_is_numerically_ambiguous() {
        // The triangle's plane is z=y. The two terms of direction × edge2 almost
        // cancel, although edge1 contains only x and cannot reveal that cancellation.
        let model = asset(&[[[0., 0., 0.], [1., 0., 0.], [0., 1., 1.]]]);
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&model, &limits).unwrap();
        let raw = [0., 1., 1. - f64::EPSILON];
        let length = dot(raw, raw).sqrt();
        let direction = raw.map(|v| v / length);
        let e = index
            .ray_hits(
                [0.25, 0.125, 0.125 + f64::EPSILON],
                direction,
                0.,
                2.,
                2,
                &limits,
            )
            .unwrap_err();
        assert_eq!(e.code, "spatial_numerical_ambiguity");
        // A well-conditioned transverse ray through the same face has a real hit.
        let hits = index
            .ray_hits([0.25, 0.25, 1.], [0., 0., -1.], 0., 2., 2, &limits)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_close(hits[0].position_mm, [0.25, 0.25, 0.25]);
        assert_close(hits[0].barycentric, [0.5, 0.25, 0.25]);
    }
    #[test]
    fn build_and_query_enforce_all_work_memory_and_cancellation_budgets() {
        let model = asset(&[triangle(0.), triangle(1.)]);
        for field in [
            "max_triangles",
            "max_bytes",
            "max_nodes",
            "max_node_visits",
            "max_elapsed_ms",
        ] {
            let mut limits = SpatialLimits::default();
            match field {
                "max_triangles" => limits.max_triangles = 1,
                "max_bytes" => limits.max_bytes = 1,
                "max_nodes" => limits.max_nodes = 0,
                "max_node_visits" => limits.max_node_visits = 0,
                _ => limits.max_elapsed_ms = 0,
            }
            let e = SpatialIndex::build(&model, &limits).unwrap_err();
            assert_eq!(e.code, "spatial_budget_exceeded");
            assert_eq!(e.field.as_deref(), Some(field));
        }
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&model, &limits).unwrap();
        for field in [
            "max_candidate_tests",
            "max_node_visits",
            "max_elapsed_ms",
            "max_bytes",
        ] {
            let mut limits = limits.clone();
            match field {
                "max_candidate_tests" => limits.max_candidate_tests = 0,
                "max_node_visits" => limits.max_node_visits = 0,
                "max_elapsed_ms" => limits.max_elapsed_ms = 0,
                _ => limits.max_bytes = index.allocated_bytes,
            }
            let e = index
                .ray_hits([0.2, 0.2, 3.], [0., 0., -1.], 0., 4., 3, &limits)
                .unwrap_err();
            assert_eq!(e.code, "spatial_budget_exceeded");
            assert_eq!(e.field.as_deref(), Some(field));
        }
        let cancel = Arc::new(AtomicBool::new(true));
        let limits = SpatialLimits {
            cancellation: Some(cancel),
            ..SpatialLimits::default()
        };
        assert_eq!(
            index
                .ray_hits([0.2, 0.2, 3.], [0., 0., -1.], 0., 4., 3, &limits)
                .unwrap_err()
                .code,
            "spatial_cancelled"
        );
        assert_eq!(
            SpatialIndex::build(&model, &limits).unwrap_err().exit_code,
            130
        );
    }
    #[test]
    fn spatial_validation_rejects_bad_references_nonfinite_and_nonaffine_geometry() {
        let limits = SpatialLimits::default();
        let good = asset(&[triangle(0.)]);
        let mut bad = good.clone();
        bad.meshes[0].triangles[0][2] = 999;
        assert_eq!(
            SpatialIndex::build(&bad, &limits).unwrap_err().code,
            "spatial_invalid_input"
        );
        let mut bad = good.clone();
        bad.objects[0].mesh = 9;
        assert_eq!(
            SpatialIndex::build(&bad, &limits).unwrap_err().code,
            "spatial_invalid_input"
        );
        let mut bad = good.clone();
        bad.meshes[0].positions[0][0] = f64::INFINITY;
        assert_eq!(
            SpatialIndex::build(&bad, &limits).unwrap_err().code,
            "spatial_invalid_input"
        );
        let mut bad = good;
        bad.objects[0].transform[3][0] = 1.;
        assert_eq!(
            SpatialIndex::build(&bad, &limits).unwrap_err().code,
            "spatial_invalid_input"
        );
    }
    #[test]
    fn spaced_triangle_bvh_prunes_pair_work_and_empty_index_has_no_bounds() {
        let triangles: Vec<_> = (0..1024)
            .map(|i| {
                let x = i as f64 * 3.;
                [[x, 0., 0.], [x + 1., 0., 0.], [x, 1., 0.]]
            })
            .collect();
        let limits = SpatialLimits {
            leaf_size: 4,
            max_candidate_tests: 8192,
            ..SpatialLimits::default()
        };
        let index = SpatialIndex::build(&asset(&triangles), &limits).unwrap();
        let mut work = Work::new(&limits).unwrap();
        let mut callbacks = 0;
        index
            .visit_pairs(0., &mut work, 0, |_, _| {
                callbacks += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(callbacks, 0);
        assert!(work.candidates < 8192); // All-pairs would require 523,776 tests.
        let empty = SpatialIndex::build(&asset(&[]), &limits).unwrap();
        assert_eq!(empty.bounds(), None);
        assert!(
            empty
                .ray_hits([0., 0., 1.], [0., 0., -1.], 0., 2., 1, &limits)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn pair_sets_match_exhaustive_integer_bounds_across_orders_instances_and_leaves() {
        let source = [
            [[-8., -1., 0.], [8., -1., 0.], [0., 1., 0.]],
            [[0., -2., -2.], [0., 2., 2.], [0., 2., -2.]],
            [[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.]],
            [[8., 0., 0.], [9., 0., 0.], [8., 1., 0.]],
            [[-8., -1., 0.], [8., -1., 0.], [0., 1., 0.]],
            [[10., 0., 0.], [11., 0., 0.], [10., 1., 0.]],
            [[-0., 0., 0.], [2., 0., 0.], [0., 2., 0.]],
            [[-1., -1., 1.], [1., -1., 1.], [0., 1., 1.]],
        ];
        for order in [
            [0, 1, 2, 3, 4, 5, 6, 7],
            [7, 6, 5, 4, 3, 2, 1, 0],
            [0, 2, 4, 6, 1, 3, 5, 7],
        ] {
            let triangles = order.map(|i| source[i]);
            let mut model = asset(&triangles);
            let mut mirrored = model.objects[0].clone();
            mirrored.id = "mirrored-instance".into();
            mirrored.transform[0][0] = -1.;
            mirrored.transform[1][3] = 5.;
            model.objects.push(mirrored);
            let mut mesh = model.meshes[0].clone();
            mesh.id = "second-mesh".into();
            model.meshes.push(mesh);
            let mut shifted = model.objects[0].clone();
            shifted.id = "shifted-second-mesh".into();
            shifted.mesh = 1;
            shifted.transform[0][3] = 2.;
            model.objects.push(shifted);
            for leaf_size in [1, 2, 8] {
                let limits = SpatialLimits {
                    leaf_size,
                    ..SpatialLimits::default()
                };
                let index = SpatialIndex::build(&model, &limits).unwrap();
                assert_eq!(index.triangles().len(), 24);
                assert_tree_ranges_and_bounds(&index);
                for (i, triangle) in index.triangles().iter().enumerate() {
                    let object = i / triangles.len();
                    let face = i % triangles.len();
                    let expected = match object {
                        0 => triangles[face],
                        1 => triangles[face].map(|[x, y, z]| [-x, y + 5., z]),
                        2 => triangles[face].map(|[x, y, z]| [x + 2., y, z]),
                        _ => unreachable!(),
                    };
                    assert_eq!(triangle.positions, expected);
                    assert_eq!(
                        triangle.face,
                        FaceRef {
                            object,
                            mesh: usize::from(object == 2),
                            face
                        }
                    );
                    assert!(std::ptr::eq(
                        index.triangle(triangle.face).unwrap(),
                        triangle
                    ));
                }
                for padding in [0, 1] {
                    let expected = integer_box_pairs(index.triangles(), padding);
                    assert!(!expected.is_empty());
                    assert!(expected.len() < 24 * 23 / 2);
                    let (actual, _, _) = collected_pairs(&index, padding as f64, &limits);
                    assert_eq!(
                        actual, expected,
                        "order={order:?}, leaf_size={leaf_size}, padding={padding}"
                    );
                }
            }
        }
    }
    #[test]
    fn long_disjoint_bands_split_by_center_spread_with_bounded_pair_work() {
        let triangles: Vec<_> = (0u32..1024)
            .map(|i| {
                let y = 3. * (i.reverse_bits() >> 22) as f64;
                [[-1e9, y, 0.], [1e9, y, 0.], [0., y + 1., 0.]]
            })
            .collect();
        let build_limits = SpatialLimits::default();
        let index = SpatialIndex::build(&asset(&triangles), &build_limits).unwrap();
        assert_tree_ranges_and_bounds(&index);
        for (i, t) in index.triangles().iter().enumerate() {
            assert_eq!(t.positions, triangles[i]);
            assert_eq!(
                t.face,
                FaceRef {
                    object: 0,
                    mesh: 0,
                    face: i
                }
            );
            assert!(std::ptr::eq(index.triangle(t.face).unwrap(), t));
        }
        let query_limits = SpatialLimits {
            max_candidate_tests: 8192,
            max_node_visits: 100_000,
            ..build_limits
        };
        let (pairs, candidates, nodes) = collected_pairs(&index, 0., &query_limits);
        assert!(pairs.is_empty()); // Exact y gaps of at least 2 mm separate every band.
        assert_eq!(candidates, 128 * (8 * 7 / 2));
        assert!(nodes < 100_000);
        // The longest full-box axis is x, but every x center is zero. Splitting on
        // that axis groups source IDs with widely separated y bands into leaves.
        // Center-spread splitting bounds this query without a tolerance change.
    }
    #[test]
    fn coincident_centers_keep_every_pair_and_charge_pruned_subtree_visits() {
        let limits = SpatialLimits {
            leaf_size: 2,
            ..SpatialLimits::default()
        };
        let index = SpatialIndex::build(&asset(&[triangle(0.); 64]), &limits).unwrap();
        assert_tree_ranges_and_bounds(&index);
        let limits = SpatialLimits {
            max_candidate_tests: 2016,
            max_node_visits: 3000,
            ..limits
        };
        let (pairs, candidates, nodes) = collected_pairs(&index, 0., &limits);
        assert_eq!(pairs, integer_box_pairs(index.triangles(), 0));
        assert_eq!(pairs.len(), 64 * 63 / 2);
        assert_eq!(candidates, 2016);
        assert!(nodes < 3000); // Visiting every node for every face needs 64 * 63.

        // The final outer face has no eligible successor, but its root prune must
        // still consume a node visit. One fewer visit cannot report completion.
        let limits = SpatialLimits {
            max_node_visits: nodes - 1,
            ..limits
        };
        let mut work = Work::new(&limits).unwrap();
        let mut callbacks = 0;
        let error = index
            .visit_pairs(0., &mut work, 0, |_, _| {
                callbacks += 1;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.code, "spatial_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_node_visits"));
        assert_eq!(callbacks, 2016);
        assert_eq!(work.nodes, nodes - 1);
    }
    #[test]
    fn pruned_pair_queries_retain_located_failure_and_explicit_budget_incompleteness() {
        use crate::modeller::intersection::{
            IntersectionOptions, IntersectionStatus, PairKind, check_intersections,
        };
        let limits = SpatialLimits {
            leaf_size: 2,
            ..SpatialLimits::default()
        };
        let model = asset(&[triangle(0.); 64]);
        let index = SpatialIndex::build(&model, &limits).unwrap();
        for field in ["max_candidate_tests", "max_node_visits"] {
            let mut query = limits.clone();
            match field {
                "max_candidate_tests" => query.max_candidate_tests = 1,
                _ => query.max_node_visits = index.max_depth as u64,
            }
            let report = check_intersections(
                &index,
                &IntersectionOptions {
                    limits: query,
                    contact_tolerance_mm: 0.,
                    ..IntersectionOptions::default()
                },
            )
            .unwrap();
            assert_eq!(report.status, IntersectionStatus::Failed);
            assert!(!report.coverage_complete);
            assert!(report.stop_reason.as_deref().unwrap().contains(field));
            assert_eq!(report.intersecting_pairs, 1);
            assert_eq!(report.unresolved_pairs, 0);
            assert_eq!(report.candidate_tests, 1);
            assert_eq!(report.examples.len(), 1);
            assert_eq!(report.examples[0].kind, PairKind::CoplanarOverlap);
            assert_eq!(
                report.examples[0].first,
                FaceRef {
                    object: 0,
                    mesh: 0,
                    face: 0
                }
            );
            assert_eq!(
                report.examples[0].second,
                FaceRef {
                    object: 0,
                    mesh: 0,
                    face: 1
                }
            );
        }
        for field in [
            "max_candidate_tests",
            "max_node_visits",
            "max_bytes",
            "max_elapsed_ms",
        ] {
            let mut query = limits.clone();
            match field {
                "max_candidate_tests" => query.max_candidate_tests = 0,
                "max_node_visits" => query.max_node_visits = 0,
                "max_bytes" => query.max_bytes = index.allocated_bytes,
                _ => query.max_elapsed_ms = 0,
            }
            let report = check_intersections(
                &index,
                &IntersectionOptions {
                    limits: query,
                    ..IntersectionOptions::default()
                },
            )
            .unwrap();
            assert_eq!(report.status, IntersectionStatus::Unchecked);
            assert!(!report.coverage_complete);
            assert_eq!(report.intersecting_pairs, 0);
            assert_eq!(report.unresolved_pairs, 0);
            assert!(report.examples.is_empty());
            assert!(report.stop_reason.as_deref().unwrap().contains(field));
        }
        // Node metadata is included in the same allocation preflight as geometry.
        let limited = SpatialLimits {
            max_bytes: index.allocated_bytes - 1,
            ..limits
        };
        let error = SpatialIndex::build(&model, &limited).unwrap_err();
        assert_eq!(error.code, "spatial_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_bytes"));
    }
    #[test]
    fn pair_traversal_cancellation_after_first_callback_cannot_return_success() {
        let build_limits = SpatialLimits {
            leaf_size: 2,
            ..SpatialLimits::default()
        };
        let index = SpatialIndex::build(&asset(&[triangle(0.); 64]), &build_limits).unwrap();
        let cancellation = Arc::new(AtomicBool::new(false));
        let limits = SpatialLimits {
            cancellation: Some(cancellation.clone()),
            ..build_limits
        };
        let mut work = Work::new(&limits).unwrap();
        let mut callbacks = 0;
        let error = index
            .visit_pairs(0., &mut work, 0, |_, _| {
                callbacks += 1;
                cancellation.store(true, Ordering::Relaxed);
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.code, "spatial_cancelled");
        assert_eq!(error.exit_code, 130);
        assert!(callbacks > 0 && callbacks < 2016);
        assert!(work.nodes <= 256 && work.candidates <= 256);
    }
    #[test]
    fn perspective_camera_depth_interval_converts_to_euclidean_ray_distance() {
        use crate::modeller::camera::{Camera, Projection};
        let camera = Camera {
            eye_mm: [0., 0., 10.],
            target_mm: [0.; 3],
            up: [0., 1., 0.],
            projection: Projection::Perspective {
                vertical_fov_degrees: 90.,
            },
            near_mm: 9.,
            far_mm: 11.,
            width: 100,
            height: 100,
            clip_planes: vec![],
        }
        .frame()
        .unwrap();
        let source = asset(&[[[-20., -20., 0.], [20., -20., 0.], [0., 20., 0.]]]);
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&source, &limits).unwrap();
        let (origin, direction) = camera.ray([75., 50.]).unwrap();
        let forward_rate = dot(direction, camera.forward);
        let hits = index
            .ray_hits(
                origin,
                direction,
                camera.near_mm / forward_rate,
                camera.far_mm / forward_rate,
                2,
                &limits,
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_close(hits[0].position_mm, [5., 0., 0.]);
        assert!((hits[0].distance_mm - 125.0_f64.sqrt()).abs() < 1e-12);
        assert!((camera.project(hits[0].position_mm).unwrap()[2] - 10.).abs() < 1e-12);
        assert!(camera.contains(hits[0].position_mm).unwrap());
        // Passing forward millimetres as ray bounds would hide this valid off-axis hit.
        assert!(
            index
                .ray_hits(origin, direction, 9., 11., 2, &limits)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn custom_camera_clipping_reveals_farther_hits_without_rewriting_face_ids() {
        use crate::modeller::camera::{Camera, Projection};
        let camera = Camera {
            eye_mm: [0., 0., 10.],
            target_mm: [0.; 3],
            up: [0., 1., 0.],
            projection: Projection::Orthographic { width_mm: 10. },
            near_mm: 1.,
            far_mm: 30.,
            width: 101,
            height: 101,
            clip_planes: vec![[0., 0., -1., 1.]],
        }
        .frame()
        .unwrap();
        let face = |z| [[-4., -4., z], [4., -4., z], [0., 4., z]];
        let source = asset(&[face(2.), face(0.)]);
        let retained = source.clone();
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&source, &limits).unwrap();
        let (origin, direction) = camera.ray([50.5, 50.5]).unwrap();
        let hits = index
            .ray_hits(origin, direction, 1., 30., 2, &limits)
            .unwrap();
        assert_eq!(
            hits.iter().map(|h| h.distance_mm).collect::<Vec<_>>(),
            vec![8., 10.]
        );
        let visible: Vec<_> = hits
            .iter()
            .filter(|h| camera.contains(h.position_mm).unwrap())
            .collect();
        assert_eq!(visible.len(), 1);
        assert_eq!(
            visible[0].face,
            FaceRef {
                object: 0,
                mesh: 0,
                face: 1
            }
        );
        assert_eq!(camera.project(visible[0].position_mm).unwrap()[2], 10.);
        assert_eq!(source, retained);
        // Keeping only the first raw hit cannot produce a false clipped-background success.
        assert_eq!(
            index
                .ray_hits(origin, direction, 1., 30., 1, &limits)
                .unwrap_err()
                .field
                .as_deref(),
            Some("max_hits")
        );
    }
}
