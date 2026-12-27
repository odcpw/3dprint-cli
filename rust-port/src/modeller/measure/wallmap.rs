//! Dense whole-model wall-thickness map: one bounded, shape-diameter style estimate per face.
//!
//! Method (FModeller-native; the shape-diameter idea is general literature, not donor code):
//! from each face centroid a small cone of rays is cast *into* the material, along the world
//! geometric normal reversed and on a ring at a declared half-angle around it, through the
//! shared BVH (`SpatialIndex::first_hit`). A ray is **valid** when its first hit leaves the
//! material through an opposite wall (the hit face's normal agrees with the ray and lies within
//! a declared angle of the inward direction; exits through a side face near a convex edge are
//! `oblique` and give no length) or when it meets nothing within the
//! declared probe length (a censored, "at least max_probe" length). A first hit that enters a
//! surface (overlapping or inverted shells), a grazing hit or a numerically ambiguous one is
//! **invalid** and never becomes a length. The face estimate is the median of valid lengths
//! (censored lengths count as max_probe). A face needs a declared fraction of valid rays;
//! otherwise it is `unresolved`. Confidence is valid fraction x the fraction of valid rays
//! that agree with the median within a declared relative tolerance.
//!
//! Faces not measured (outside the deterministic ray budget, unresolved, degenerate or cut off
//! by the elapsed limit) take the value of the nearest measured face by face-adjacency hops and
//! are flagged `interpolated` with zero confidence. The map is a screening estimate: a median
//! chord is not a certified minimum wall and does not establish printability.
use crate::modeller::mesh::{ModelAsset, ModelError, ModelResult};
use crate::modeller::spatial::{FaceRef, FirstHit, RayQueryStats, SpatialIndex};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn error(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "Correct the located option or supply an explicit sufficient budget; the thickness map was not produced.".into();
    e
}

/// Welded, world-space surface graph shared by the wall map and region analysis.
/// Faces are ordered object by object, face index ascending (the `FaceRef` order).
pub struct MeshGraph {
    pub faces: Vec<FaceRef>,
    pub object_offsets: Vec<usize>,
    pub face_vertices: Vec<[u32; 3]>,
    pub vertices: Vec<[f64; 3]>,
    /// Unit world geometric normal (outward for correctly wound shells); zero when degenerate.
    pub normals: Vec<[f64; 3]>,
    pub areas: Vec<f64>,
    pub centroids: Vec<[f64; 3]>,
    pub edges: Vec<[u32; 2]>,
    pub edge_lengths: Vec<f64>,
    edge_face_start: Vec<u32>,
    edge_faces: Vec<u32>,
    pub face_edges: Vec<[u32; 3]>,
    vertex_edge_start: Vec<u32>,
    vertex_edges: Vec<u32>,
    /// Edge-connected component of each face, numbered by lowest face.
    pub component_of: Vec<u32>,
    pub component_areas: Vec<f64>,
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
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
pub(crate) fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    norm(sub(a, b))
}

pub(crate) struct UnionFind {
    parent: Vec<u32>,
}
impl UnionFind {
    pub(crate) fn new(n: usize) -> Self {
        Self {
            parent: (0..n as u32).collect(),
        }
    }
    pub(crate) fn find(&mut self, mut x: u32) -> u32 {
        while self.parent[x as usize] != x {
            let p = self.parent[x as usize];
            self.parent[x as usize] = self.parent[p as usize];
            x = p;
        }
        x
    }
    pub(crate) fn union(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            // Lower root wins so labels are deterministic and ordered by lowest member.
            let (lo, hi) = if a < b { (a, b) } else { (b, a) };
            self.parent[hi as usize] = lo;
        }
    }
}

impl MeshGraph {
    /// Approximate bytes this graph holds per face, for admission before building it.
    pub const BYTES_PER_FACE: u64 = 360;

    pub fn build(asset: &ModelAsset, max_faces: usize) -> ModelResult<Self> {
        let mut object_offsets = Vec::with_capacity(asset.objects.len());
        let mut total = 0usize;
        for (oi, object) in asset.objects.iter().enumerate() {
            let mesh = asset.meshes.get(object.mesh).ok_or_else(|| {
                error("wallmap_invalid_input", &format!("objects[{oi}].mesh"), "Missing mesh", 2)
            })?;
            object_offsets.push(total);
            total = total.checked_add(mesh.triangles.len()).ok_or_else(|| {
                error("wallmap_budget_exceeded", "max_faces", "Face count overflow", 2)
            })?;
        }
        if total > max_faces || total >= u32::MAX as usize {
            return Err(error(
                "wallmap_budget_exceeded",
                "max_faces",
                format!("Model presents {total} faces; the declared limit is {max_faces}."),
                2,
            ));
        }
        let mut faces = Vec::with_capacity(total);
        let mut face_vertices = Vec::with_capacity(total);
        let mut vertices: Vec<[f64; 3]> = Vec::new();
        let mut normals = Vec::with_capacity(total);
        let mut areas = Vec::with_capacity(total);
        let mut centroids = Vec::with_capacity(total);
        for (oi, object) in asset.objects.iter().enumerate() {
            let mesh = &asset.meshes[object.mesh];
            let m = object.transform;
            if m.iter().flatten().any(|v| !v.is_finite()) {
                return Err(error(
                    "wallmap_invalid_input",
                    &format!("objects[{oi}].transform"),
                    "Non-finite object transform",
                    2,
                ));
            }
            let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
                - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
                + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
            let flip = if det < 0. { -1. } else { 1. };
            // Weld by exact mesh-local coordinates (signed zero normalized), within one object.
            let mut weld: HashMap<[u64; 3], u32> = HashMap::with_capacity(mesh.positions.len());
            let mut local = Vec::with_capacity(mesh.positions.len());
            for p in &mesh.positions {
                let key = [
                    (p[0] + 0.0).to_bits(),
                    (p[1] + 0.0).to_bits(),
                    (p[2] + 0.0).to_bits(),
                ];
                let id = *weld.entry(key).or_insert_with(|| {
                    let w: [f64; 3] = std::array::from_fn(|r| {
                        m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3]
                    });
                    vertices.push(w);
                    (vertices.len() - 1) as u32
                });
                local.push(id);
            }
            for (fi, t) in mesh.triangles.iter().enumerate() {
                let mut ids = [0u32; 3];
                for c in 0..3 {
                    ids[c] = *local.get(t[c] as usize).ok_or_else(|| {
                        error(
                            "wallmap_invalid_input",
                            &format!("meshes[{}].triangles[{fi}]", object.mesh),
                            "Triangle index out of range",
                            2,
                        )
                    })?;
                }
                let p = ids.map(|i| vertices[i as usize]);
                let c = cross(sub(p[1], p[0]), sub(p[2], p[0]));
                let len = norm(c);
                let area = 0.5 * len;
                let n = if len > 0. && len.is_finite() {
                    [flip * c[0] / len, flip * c[1] / len, flip * c[2] / len]
                } else {
                    [0.; 3]
                };
                faces.push(FaceRef {
                    object: oi,
                    mesh: object.mesh,
                    face: fi,
                });
                face_vertices.push(ids);
                normals.push(n);
                areas.push(area);
                centroids.push(std::array::from_fn(|k| (p[0][k] + p[1][k] + p[2][k]) / 3.));
            }
        }
        // Unique undirected edges, then edge -> faces and vertex -> edges in CSR form.
        let mut keyed: Vec<(u64, u32)> = Vec::with_capacity(total * 3);
        for (f, v) in face_vertices.iter().enumerate() {
            for s in 0..3 {
                let (a, b) = (v[s], v[(s + 1) % 3]);
                let (lo, hi) = if a < b { (a, b) } else { (b, a) };
                keyed.push(((u64::from(lo) << 32) | u64::from(hi), (f as u32) * 3 + s as u32));
            }
        }
        keyed.sort_unstable();
        let mut edges = Vec::new();
        let mut edge_face_start = vec![0u32];
        let mut edge_faces = Vec::with_capacity(keyed.len());
        let mut face_edges = vec![[u32::MAX; 3]; total];
        let mut i = 0;
        while i < keyed.len() {
            let key = keyed[i].0;
            let id = edges.len() as u32;
            edges.push([(key >> 32) as u32, key as u32]);
            while i < keyed.len() && keyed[i].0 == key {
                let (f, s) = (keyed[i].1 / 3, keyed[i].1 % 3);
                // A face listing one edge twice is degenerate; keep one incidence.
                let empty = edge_faces.len() as u32 == *edge_face_start.last().expect("start");
                if empty || edge_faces.last() != Some(&f) {
                    edge_faces.push(f);
                }
                face_edges[f as usize][s as usize] = id;
                i += 1;
            }
            edge_face_start.push(edge_faces.len() as u32);
        }
        drop(keyed);
        let edge_lengths: Vec<f64> = edges
            .iter()
            .map(|e| distance(vertices[e[0] as usize], vertices[e[1] as usize]))
            .collect();
        let mut vertex_edge_start = vec![0u32; vertices.len() + 1];
        for e in &edges {
            vertex_edge_start[e[0] as usize + 1] += 1;
            vertex_edge_start[e[1] as usize + 1] += 1;
        }
        for v in 0..vertices.len() {
            vertex_edge_start[v + 1] += vertex_edge_start[v];
        }
        let mut fill = vertex_edge_start.clone();
        let mut vertex_edges = vec![0u32; edges.len() * 2];
        for (id, e) in edges.iter().enumerate() {
            for &v in e {
                vertex_edges[fill[v as usize] as usize] = id as u32;
                fill[v as usize] += 1;
            }
        }
        let mut graph = Self {
            faces,
            object_offsets,
            face_vertices,
            vertices,
            normals,
            areas,
            centroids,
            edges,
            edge_lengths,
            edge_face_start,
            edge_faces,
            face_edges,
            vertex_edge_start,
            vertex_edges,
            component_of: Vec::new(),
            component_areas: Vec::new(),
        };
        let mut uf = UnionFind::new(total);
        for e in 0..graph.edges.len() {
            let fs = graph.edge_faces(e as u32);
            for w in fs.windows(2) {
                uf.union(w[0], w[1]);
            }
        }
        let mut label = vec![u32::MAX; total];
        let mut component_of = vec![0u32; total];
        let mut component_areas = Vec::new();
        for f in 0..total {
            let r = uf.find(f as u32) as usize;
            if label[r] == u32::MAX {
                label[r] = component_areas.len() as u32;
                component_areas.push(0.);
            }
            component_of[f] = label[r];
            component_areas[label[r] as usize] += graph.areas[f];
        }
        graph.component_of = component_of;
        graph.component_areas = component_areas;
        Ok(graph)
    }
    pub fn face_count(&self) -> usize {
        self.faces.len()
    }
    pub fn edge_faces(&self, edge: u32) -> &[u32] {
        let e = edge as usize;
        &self.edge_faces[self.edge_face_start[e] as usize..self.edge_face_start[e + 1] as usize]
    }
    pub fn vertex_edges(&self, vertex: u32) -> &[u32] {
        let v = vertex as usize;
        &self.vertex_edges
            [self.vertex_edge_start[v] as usize..self.vertex_edge_start[v + 1] as usize]
    }
    /// Faces sharing an edge with `face` (non-manifold edges contribute every other face).
    pub fn neighbours(&self, face: u32) -> impl Iterator<Item = u32> + '_ {
        self.face_edges[face as usize]
            .iter()
            .filter(|e| **e != u32::MAX)
            .flat_map(move |&e| self.edge_faces(e).iter().copied())
            .filter(move |&g| g != face)
    }
    pub fn global(&self, face: FaceRef) -> Option<u32> {
        let base = *self.object_offsets.get(face.object)?;
        let next = self
            .object_offsets
            .get(face.object + 1)
            .copied()
            .unwrap_or(self.faces.len());
        (base + face.face < next).then_some((base + face.face) as u32)
    }
    pub fn largest_component(&self) -> Option<u32> {
        (0..self.component_areas.len() as u32).max_by(|&a, &b| {
            self.component_areas[a as usize]
                .total_cmp(&self.component_areas[b as usize])
                .then(b.cmp(&a))
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WallOptions {
    /// Longest probe; longer walls are reported as "at least" this length.
    pub max_probe_mm: f64,
    pub cone_half_angle_deg: f64,
    /// Rays on the cone ring in addition to the central inward ray.
    pub ring_rays: usize,
    /// Fraction of the face's rays that must be valid for a measured value.
    pub min_valid_fraction: f64,
    /// A valid ray agrees with the median when |len - median| <= this x median.
    pub agreement_relative: f64,
    /// |cos| between ray and hit normal below which a hit is grazing (invalid).
    pub grazing_cos: f64,
    /// An exit counts as the opposite wall only when the exit surface normal lies within this
    /// angle of the inward direction. Exits through a side face near a convex edge or through a
    /// rim measure distance to an edge, not a wall, and are counted as oblique (not a length).
    pub max_exit_angle_deg: f64,
    /// Deterministic aggregate ray budget; faces beyond it are interpolated, never dropped.
    pub max_rays: u64,
    pub max_node_visits_per_ray: u64,
    pub max_elapsed_ms: u64,
    pub threads: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum FaceStatus {
    Measured = 0,
    /// Median ray met nothing within max_probe: thickness is at least max_probe.
    AtLeastProbe = 1,
    Unresolved = 2,
    Degenerate = 3,
    NotSampled = 4,
    TimedOut = 5,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RayCounts {
    pub cast: u64,
    pub exits: u64,
    pub censored: u64,
    pub entered: u64,
    pub oblique: u64,
    pub grazing: u64,
    pub unresolved: u64,
    pub node_visits: u64,
    pub candidate_tests: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct WallCoverage {
    pub faces: u64,
    pub sampled_faces: u64,
    pub measured_faces: u64,
    pub at_least_probe_faces: u64,
    pub unresolved_faces: u64,
    pub degenerate_faces: u64,
    pub not_sampled_faces: u64,
    pub timed_out_faces: u64,
    pub interpolated_faces: u64,
    pub no_value_faces: u64,
    pub measured_area_fraction: f64,
    pub rays: RayCounts,
    pub rays_per_face: usize,
    pub complete: bool,
    pub elapsed_ms: f64,
    pub threads: usize,
    pub sampling: &'static str,
}

pub struct WallMap {
    /// mm; +inf = at least max_probe; NaN = no value (no measured face reachable).
    pub thickness: Vec<f32>,
    /// 0..1; zero for interpolated faces.
    pub confidence: Vec<f32>,
    pub status: Vec<FaceStatus>,
    pub interpolated: Vec<bool>,
    pub coverage: WallCoverage,
}

pub const METHOD: &str = "Per-face cone of inward rays (central -n plus a ring at the declared half-angle) from the face centroid through the shared BVH; valid rays exit through an opposite wall (exit normal within max_exit_angle of the inward direction) or are censored at max_probe; oblique, entering, grazing and ambiguous hits give no length; each valid length is the distance to the exit plane along its normal (ray length x cos); median of valid lengths; confidence = valid fraction x agreement fraction; unmeasured faces take the nearest measured face value by adjacency hops (flagged interpolated). Screening estimate, not a certified minimum.";

impl WallOptions {
    pub fn validate(&self) -> ModelResult<()> {
        let bad = |field: &str, msg: &str| Err(error("wallmap_invalid_input", field, msg, 2));
        if !(self.max_probe_mm.is_finite() && self.max_probe_mm > 0.) {
            return bad("wall.max_probe_mm", "Must be finite and positive");
        }
        if !(self.cone_half_angle_deg.is_finite()
            && self.cone_half_angle_deg >= 0.
            && self.cone_half_angle_deg < 80.)
        {
            return bad("wall.cone_half_angle_deg", "Must lie in [0, 80)");
        }
        if self.ring_rays > 30 {
            return bad("wall.ring_rays", "At most 30 ring rays");
        }
        if !(self.min_valid_fraction > 0. && self.min_valid_fraction <= 1.) {
            return bad("wall.min_valid_fraction", "Must lie in (0, 1]");
        }
        if !(self.agreement_relative.is_finite() && self.agreement_relative > 0.) {
            return bad("wall.agreement_relative", "Must be finite and positive");
        }
        if !(self.max_exit_angle_deg > 0. && self.max_exit_angle_deg <= 90.) {
            return bad("wall.max_exit_angle_deg", "Must lie in (0, 90]");
        }
        if !(self.grazing_cos >= 0. && self.grazing_cos < 1.) {
            return bad("wall.grazing_cos", "Must lie in [0, 1)");
        }
        if self.max_rays == 0 || self.max_node_visits_per_ray == 0 || self.max_elapsed_ms == 0 {
            return bad("wall.max_rays", "Ray, per-ray visit and elapsed limits must be positive");
        }
        if self.threads == 0 || self.threads > 64 {
            return bad("wall.threads", "Threads must lie in 1..=64");
        }
        Ok(())
    }
    pub fn rays_per_face(&self) -> usize {
        1 + self.ring_rays
    }
}

#[derive(Default, Clone, Copy)]
struct FaceResult {
    thickness: f32,
    confidence: f32,
    status: u8,
    exits: u8,
    censored: u8,
    entered: u8,
    oblique: u8,
    grazing: u8,
    unresolved: u8,
    node_visits: u64,
    candidate_tests: u64,
}

fn tangent_frame(n: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let a = n.map(f64::abs);
    let axis = if a[0] <= a[1] && a[0] <= a[2] {
        [1., 0., 0.]
    } else if a[1] <= a[2] {
        [0., 1., 0.]
    } else {
        [0., 0., 1.]
    };
    let t = cross(n, axis);
    let l = norm(t);
    let t1 = [t[0] / l, t[1] / l, t[2] / l];
    (t1, cross(n, t1))
}

fn unit(v: [f64; 3]) -> [f64; 3] {
    let l = norm(v);
    [v[0] / l, v[1] / l, v[2] / l]
}

fn measure_face(
    graph: &MeshGraph,
    index: &SpatialIndex,
    options: &WallOptions,
    near: f64,
    face: usize,
    stack: &mut Vec<(usize, f64)>,
) -> FaceResult {
    let mut out = FaceResult {
        thickness: f32::NAN,
        ..FaceResult::default()
    };
    let n = graph.normals[face];
    if n == [0.; 3] {
        out.status = FaceStatus::Degenerate as u8;
        return out;
    }
    let inward = [-n[0], -n[1], -n[2]];
    let (t1, t2) = tangent_frame(inward);
    let (s, c) = options.cone_half_angle_deg.to_radians().sin_cos();
    let origin = graph.centroids[face];
    let exit_cos = options.max_exit_angle_deg.to_radians().cos();
    let k = options.rays_per_face();
    let mut lengths = [0f64; 32];
    let mut valid = 0usize;
    let mut stats = RayQueryStats::default();
    for r in 0..k {
        let dir = if r == 0 {
            inward
        } else {
            let phi = std::f64::consts::TAU * (r - 1) as f64 / options.ring_rays as f64;
            let (sp, cp) = phi.sin_cos();
            unit(std::array::from_fn(|j| {
                c * inward[j] + s * (cp * t1[j] + sp * t2[j])
            }))
        };
        match index.first_hit(
            origin,
            dir,
            near,
            options.max_probe_mm,
            options.max_node_visits_per_ray,
            stack,
            &mut stats,
        ) {
            FirstHit::Hit(hit) => {
                let hn = graph
                    .global(hit.face)
                    .map(|g| graph.normals[g as usize])
                    .unwrap_or([0.; 3]);
                let cosine = dot(dir, hn);
                if cosine > options.grazing_cos && dot(inward, hn) < exit_cos {
                    out.oblique += 1;
                } else if cosine > options.grazing_cos {
                    out.exits += 1;
                    // Distance to the exit plane along its normal: exact for a planar
                    // opposite wall at any ray tilt; the median bounds the round-section bias.
                    lengths[valid] = hit.distance_mm * cosine;
                    valid += 1;
                } else if cosine < -options.grazing_cos {
                    out.entered += 1;
                } else {
                    out.grazing += 1;
                }
            }
            FirstHit::Miss => {
                out.censored += 1;
                lengths[valid] = options.max_probe_mm;
                valid += 1;
            }
            FirstHit::Unresolved => out.unresolved += 1,
        }
    }
    out.node_visits = stats.node_visits;
    out.candidate_tests = stats.candidate_tests;
    let needed = ((options.min_valid_fraction * k as f64).ceil() as usize).max(1);
    if valid < needed {
        out.status = FaceStatus::Unresolved as u8;
        return out;
    }
    let values = &mut lengths[..valid];
    values.sort_unstable_by(f64::total_cmp);
    let median = if valid % 2 == 1 {
        values[valid / 2]
    } else {
        0.5 * (values[valid / 2 - 1] + values[valid / 2])
    };
    let valid_fraction = valid as f64 / k as f64;
    if median >= options.max_probe_mm {
        out.status = FaceStatus::AtLeastProbe as u8;
        out.thickness = f32::INFINITY;
        out.confidence = valid_fraction as f32;
        return out;
    }
    let agree = values
        .iter()
        .filter(|l| (**l - median).abs() <= options.agreement_relative * median)
        .count() as f64
        / valid as f64;
    out.status = FaceStatus::Measured as u8;
    out.thickness = median as f32;
    out.confidence = (valid_fraction * agree) as f32;
    out
}

/// Deterministic progressive order: bit-reversed face index, so any prefix spreads evenly.
fn progressive_order(n: usize) -> Vec<u32> {
    let mut order: Vec<u32> = (0..n as u32).collect();
    order.sort_unstable_by_key(|&i| (i.reverse_bits(), i));
    order
}

pub fn compute(
    graph: &MeshGraph,
    index: &SpatialIndex,
    options: &WallOptions,
    cancellation: Option<&Arc<AtomicBool>>,
) -> ModelResult<WallMap> {
    options.validate()?;
    let start = Instant::now();
    let deadline = Duration::from_millis(options.max_elapsed_ms);
    let n = graph.face_count();
    let k = options.rays_per_face() as u64;
    let sample_cap = usize::try_from(options.max_rays / k).unwrap_or(usize::MAX);
    let order = progressive_order(n);
    let sampled = n.min(sample_cap);
    // Offset for the ray start interval; well above coordinate rounding, far below any wall.
    let diag = index
        .bounds()
        .map(|[lo, hi]| distance(lo, hi))
        .unwrap_or(1.);
    let near = (diag * 1e-7).max(1e-7);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(options.threads)
        .build()
        .map_err(|e| error("wallmap_threads", "wall.threads", e.to_string(), 3))?;
    let mut thickness = vec![f32::NAN; n];
    let mut confidence = vec![0f32; n];
    let mut status = vec![FaceStatus::NotSampled; n];
    let mut rays = RayCounts::default();
    let mut timed_out = false;
    const BATCH: usize = 1 << 15;
    for batch in order[..sampled].chunks(BATCH) {
        if cancellation.is_some_and(|c| c.load(Ordering::Relaxed)) {
            let mut e = error("wallmap_cancelled", "cancellation", "Thickness map cancelled", 130);
            e.hint = "The run was interrupted; nothing was published.".into();
            return Err(e);
        }
        if start.elapsed() >= deadline {
            timed_out = true;
            for &f in batch {
                status[f as usize] = FaceStatus::TimedOut;
            }
            continue;
        }
        let results: Vec<FaceResult> = pool.install(|| {
            batch
                .par_iter()
                .map_init(Vec::new, |stack, &f| {
                    measure_face(graph, index, options, near, f as usize, stack)
                })
                .collect()
        });
        for (&f, r) in batch.iter().zip(results) {
            let f = f as usize;
            thickness[f] = r.thickness;
            confidence[f] = r.confidence;
            status[f] = match r.status {
                0 => FaceStatus::Measured,
                1 => FaceStatus::AtLeastProbe,
                2 => FaceStatus::Unresolved,
                _ => FaceStatus::Degenerate,
            };
            let cast = u64::from(r.exits)
                + u64::from(r.censored)
                + u64::from(r.entered)
                + u64::from(r.oblique)
                + u64::from(r.grazing)
                + u64::from(r.unresolved);
            rays.cast += cast;
            rays.exits += u64::from(r.exits);
            rays.censored += u64::from(r.censored);
            rays.entered += u64::from(r.entered);
            rays.oblique += u64::from(r.oblique);
            rays.grazing += u64::from(r.grazing);
            rays.unresolved += u64::from(r.unresolved);
            rays.node_visits += r.node_visits;
            rays.candidate_tests += r.candidate_tests;
        }
    }
    // Interpolate every face without a measured value from the nearest measured face (hops).
    let mut interpolated = vec![false; n];
    let mut queue = VecDeque::new();
    let mut has_value = vec![false; n];
    for f in 0..n {
        if matches!(status[f], FaceStatus::Measured | FaceStatus::AtLeastProbe) {
            has_value[f] = true;
            queue.push_back(f as u32);
        }
    }
    while let Some(f) = queue.pop_front() {
        let value = thickness[f as usize];
        for g in graph.neighbours(f) {
            if !has_value[g as usize] {
                has_value[g as usize] = true;
                thickness[g as usize] = value;
                interpolated[g as usize] = true;
                queue.push_back(g);
            }
        }
    }
    let count = |s: FaceStatus| status.iter().filter(|x| **x == s).count() as u64;
    let total_area: f64 = graph.areas.iter().sum();
    let measured_area: f64 = (0..n)
        .filter(|&f| matches!(status[f], FaceStatus::Measured | FaceStatus::AtLeastProbe))
        .map(|f| graph.areas[f])
        .sum();
    let coverage = WallCoverage {
        faces: n as u64,
        sampled_faces: sampled as u64,
        measured_faces: count(FaceStatus::Measured),
        at_least_probe_faces: count(FaceStatus::AtLeastProbe),
        unresolved_faces: count(FaceStatus::Unresolved),
        degenerate_faces: count(FaceStatus::Degenerate),
        not_sampled_faces: count(FaceStatus::NotSampled),
        timed_out_faces: count(FaceStatus::TimedOut),
        interpolated_faces: interpolated.iter().filter(|x| **x).count() as u64,
        no_value_faces: has_value.iter().filter(|x| !**x).count() as u64,
        measured_area_fraction: if total_area > 0. {
            measured_area / total_area
        } else {
            0.
        },
        rays,
        rays_per_face: options.rays_per_face(),
        complete: !timed_out && sampled == n,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.,
        threads: options.threads,
        sampling: "bit-reversed face order; the first floor(max_rays / rays_per_face) faces are probed, deterministic unless the elapsed limit stops a batch",
    };
    Ok(WallMap {
        thickness,
        confidence,
        status,
        interpolated,
        coverage,
    })
}

impl MeshGraph {
    /// `other` lies in `face`'s two-ring vertex neighbourhood: it shares a vertex with `face`
    /// or with a face sharing a vertex with it (equivalently, a vertex of `other` equals or is
    /// edge-adjacent to a vertex of `face`).
    pub fn in_two_ring(&self, face: u32, other: u32) -> bool {
        let theirs = self.face_vertices[other as usize];
        self.face_vertices[face as usize].iter().any(|&v| {
            theirs.contains(&v)
                || self.vertex_edges(v).iter().any(|&e| {
                    let [a, b] = self.edges[e as usize];
                    theirs.contains(&if a == v { b } else { a })
                })
        })
    }
}

/// Per-face artefact witness for a near-zero wall-map value (see `measure::artefact`).
#[derive(Clone, Copy, Debug)]
pub struct NearZero {
    pub face: u32,
    /// Valid exits shorter than the artefact floor, and how many of them carry a witness.
    pub short_exits: u8,
    pub witnessed: u8,
    pub witness: Option<super::artefact::Witness>,
}

/// Re-cast `face`'s cone exactly as `compute` does and classify its exits shorter than the
/// artefact floor. The face is an artefact when more than half of those exits carry a witness;
/// the face's witness is the most frequent one (ties: sheet, contact, fold).
pub fn near_zero_witness(
    graph: &MeshGraph,
    index: &SpatialIndex,
    options: &WallOptions,
    rule: &super::artefact::ArtefactRule,
    face: u32,
    stack: &mut Vec<(usize, f64)>,
) -> NearZero {
    use super::artefact::{Exit, Witness, classify};
    let mut out = NearZero { face, short_exits: 0, witnessed: 0, witness: None };
    let f = face as usize;
    let n = graph.normals[f];
    if n == [0.; 3] {
        return out;
    }
    let diag = index.bounds().map(|[lo, hi]| distance(lo, hi)).unwrap_or(1.);
    let near = (diag * 1e-7).max(1e-7);
    let inward = [-n[0], -n[1], -n[2]];
    let (t1, t2) = tangent_frame(inward);
    let (s, c) = options.cone_half_angle_deg.to_radians().sin_cos();
    let exit_cos = options.max_exit_angle_deg.to_radians().cos();
    let mut stats = RayQueryStats::default();
    let mut counts = [0u8; 3];
    for r in 0..options.rays_per_face() {
        let dir = if r == 0 {
            inward
        } else {
            let phi = std::f64::consts::TAU * (r - 1) as f64 / options.ring_rays as f64;
            let (sp, cp) = phi.sin_cos();
            unit(std::array::from_fn(|j| c * inward[j] + s * (cp * t1[j] + sp * t2[j])))
        };
        let FirstHit::Hit(hit) = index.first_hit(
            graph.centroids[f],
            dir,
            near,
            options.max_probe_mm,
            options.max_node_visits_per_ray,
            stack,
            &mut stats,
        ) else {
            continue;
        };
        let Some(g) = graph.global(hit.face) else { continue };
        let hn = graph.normals[g as usize];
        let cosine = dot(dir, hn);
        if !(cosine > options.grazing_cos && dot(inward, hn) >= exit_cos) {
            continue; // not a valid exit in the wall map's own terms
        }
        let length = hit.distance_mm * cosine;
        let exit = Exit {
            thickness_mm: length,
            opposing_cos: Some(dot(inward, hn)),
            other_shell: graph.component_of[f] != graph.component_of[g as usize],
            in_two_ring: graph.in_two_ring(face, g),
        };
        if !(length < rule.max_mm) {
            continue;
        }
        out.short_exits += 1;
        if let Some(w) = classify(&exit, rule) {
            out.witnessed += 1;
            counts[w as usize] += 1;
        }
    }
    if out.witnessed > 0 && 2 * out.witnessed > out.short_exits {
        let order = [Witness::CoincidentSheet, Witness::SelfContact, Witness::Fold];
        out.witness = order.into_iter().max_by_key(|w| (counts[*w as usize], std::cmp::Reverse(*w as u8)));
    }
    out
}

#[cfg(test)]
mod near_zero_tests {
    use super::*;
    use crate::modeller::measure::artefact::{ArtefactRule, Witness};
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
    use crate::modeller::spatial::SpatialLimits;

    /// XY outline (counter-clockwise, convex-decomposable by a fan from vertex 0 is NOT
    /// assumed): closed prism z 0..h with caps triangulated by ear clipping.
    fn prism(outline: &[[f64; 2]], h: f64) -> ModelAsset {
        let n = outline.len();
        let mut positions = Vec::new();
        for z in [0.0, h] {
            for p in outline {
                positions.push([p[0], p[1], z]);
            }
        }
        let mut triangles: Vec<[u32; 3]> = Vec::new();
        let orient = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        let mut idx: Vec<usize> = (0..n).collect();
        let mut caps = Vec::new();
        while idx.len() > 3 {
            let m = idx.len();
            let e = (0..m)
                .find(|&e| {
                    let (a, b, c) = (idx[(e + m - 1) % m], idx[e], idx[(e + 1) % m]);
                    orient(outline[a], outline[b], outline[c]) > 0.
                        && !idx.iter().filter(|&&j| j != a && j != b && j != c).any(|&j| {
                            orient(outline[a], outline[b], outline[j]) > 0.
                                && orient(outline[b], outline[c], outline[j]) > 0.
                                && orient(outline[c], outline[a], outline[j]) > 0.
                        })
                })
                .unwrap();
            caps.push([idx[(e + m - 1) % m], idx[e], idx[(e + 1) % m]]);
            idx.remove(e);
        }
        caps.push([idx[0], idx[1], idx[2]]);
        for [a, b, c] in caps {
            triangles.push([a as u32, c as u32, b as u32]); // bottom, facing -z
            triangles.push([(a + n) as u32, (b + n) as u32, (c + n) as u32]);
        }
        // Side quads split along the diagonal from the bottom of the lexicographically smaller
        // outline vertex: mirrored opposite faces then never put a centroid on a diagonal.
        for i in 0..n {
            let j = (i + 1) % n;
            let (a, b, c, d) = (i as u32, j as u32, (j + n) as u32, (i + n) as u32);
            if outline[i] < outline[j] {
                triangles.push([a, b, c]);
                triangles.push([a, c, d]);
            } else {
                triangles.push([a, b, d]);
                triangles.push([b, c, d]);
            }
        }
        let faces = triangles.len();
        ModelAsset {
            meshes: vec![Mesh { id: "m".into(), positions, triangles, corner_normals: None, corner_uv0: None, corner_colours: None, face_materials: vec![None; faces] }],
            objects: vec![ModelObject { id: "o".into(), name: "o".into(), mesh: 0, transform: IDENTITY }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    fn options() -> WallOptions {
        crate::modeller::measure::fragile::FragileProfile::default_profile().wall
    }

    /// Block 0..20 x 0..10 with a 2 um sheet spike (x 20..26, y 5..5.002), a 40-degree micro
    /// ridge on x = 0 (flank width 0.06 mm) and a 0.3 mm fin (x 12..12.3, y 10..16).
    fn planted() -> ModelAsset {
        let half = 20f64.to_radians();
        let r = 0.06 * half.cos();
        let h = 0.06 * half.sin();
        prism(
            &[
                [0., 0.], [20., 0.], [20., 5.], [26., 5.], [26., 5.002], [20., 5.002], [20., 10.],
                [12.3, 10.], [12.3, 16.], [12., 16.], [12., 10.], [0., 10.], [0., 5. + h], [-r, 5.], [0., 5. - h],
            ],
            8.,
        )
    }

    fn witness_of(asset: &ModelAsset, pick: impl Fn([f64; 3], [f64; 3]) -> bool) -> Vec<(f32, NearZero)> {
        let graph = MeshGraph::build(asset, 1000).unwrap();
        let index = SpatialIndex::build(asset, &SpatialLimits::default()).unwrap();
        let opts = WallOptions { threads: 1, ..options() };
        let map = compute(&graph, &index, &opts, None).unwrap();
        let rule = ArtefactRule { max_mm: 0.05, sheet_max_angle_deg: 15.0 };
        let mut stack = Vec::new();
        (0..graph.face_count() as u32)
            .filter(|&f| pick(graph.centroids[f as usize], graph.normals[f as usize]))
            .map(|f| (map.thickness[f as usize], near_zero_witness(&graph, &index, &opts, &rule, f, &mut stack)))
            .collect()
    }

    #[test]
    fn sheet_and_crease_faces_are_witnessed_and_the_fin_is_not() {
        let asset = planted();
        // The sheet's two big faces (y = 5 and y = 5.002, x > 20).
        let sheet = witness_of(&asset, |c, n| c[0] > 20.0 && n[1].abs() > 0.99);
        assert_eq!(sheet.len(), 4);
        for (t, nz) in &sheet {
            assert!((*t - 0.002).abs() < 1e-4, "{t}");
            assert_eq!(nz.witness, Some(Witness::CoincidentSheet), "{nz:?}");
        }
        // The ridge flanks (x < 0).
        let ridge = witness_of(&asset, |c, n| c[0] < 0.0 && n[2].abs() < 0.5);
        assert_eq!(ridge.len(), 4);
        for (t, nz) in &ridge {
            assert!(*t < 0.05, "{t}");
            assert_eq!(nz.witness, Some(Witness::Fold), "{nz:?}");
        }
        // The fin's sides (0.3 mm): no short exit at all, so never an artefact.
        let fin = witness_of(&asset, |c, n| c[1] > 10.5 && n[0].abs() > 0.99);
        assert_eq!(fin.len(), 4);
        for (t, nz) in &fin {
            assert!((*t - 0.3).abs() < 1e-3, "{t}");
            assert_eq!(nz.short_exits, 0);
            assert_eq!(nz.witness, None);
        }
    }

    #[test]
    fn two_ring_is_vertex_adjacency_twice() {
        let asset = planted();
        let graph = MeshGraph::build(&asset, 1000).unwrap();
        // Find two side quads of the block far apart: x = 0 face low part and x = 20 face.
        let a = (0..graph.face_count() as u32).find(|&f| graph.normals[f as usize][1] < -0.99).unwrap();
        assert!(graph.in_two_ring(a, a));
        let far = (0..graph.face_count() as u32)
            .find(|&f| graph.normals[f as usize][0] > 0.99 && graph.centroids[f as usize][0] > 25.0)
            .unwrap();
        assert!(!graph.in_two_ring(a, far));
    }
}
