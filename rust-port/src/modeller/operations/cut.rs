//! FM06 plane cut, explicit cap and restricted plinth over one mesh.
//!
//! Pure kernel: it borrows one mesh and its object transform and returns a new mesh with an
//! exact relation for every output face. The plane is in WORLD millimetres; positions stay
//! mesh-local (the transform is applied once, only to measure and to place generated
//! geometry). Faces wholly on the retained side keep their triangle row, material and corner
//! attributes bit-for-bit; parent positions are never moved or compacted. Crossing faces
//! are clipped at exact shared cut vertices (one per geometric edge, identified by exact
//! endpoint positions, so triangle-soup seams share them) with explicitly interpolated
//! corners. A cap or plinth is built only when requested and only over closed, simple,
//! non-nested section loops created by the cut; an existing opening is never filled.
use super::{Work, budget, edit_error, invalid};
use crate::modeller::mesh::{Matrix4, Mesh, ModelError, ModelResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::mem::size_of;

/// Estimated bytes per ordered-map entry (key, value, node and ordering overhead).
const MAP_ENTRY_BYTES: u64 = 128;

type Key = [u64; 3];

fn key(p: [f64; 3]) -> Key {
    p.map(|v| (v + 0.0).to_bits()) // -0.0 and +0.0 are one position
}
fn from_key(k: Key) -> [f64; 3] {
    k.map(f64::from_bits)
}

// ------------------------------------------------------------------ parameters

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CutPlane {
    /// A point on the plane, world mm.
    pub point_mm: [f64; 3],
    /// Plane normal, world; any finite nonzero length.
    pub normal: [f64; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepSide {
    /// Keep the side the normal points to.
    Positive,
    Negative,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Closure {
    /// Leave the section open (no generated faces).
    Open,
    /// Close each section loop with a planar cap.
    Cap,
    /// Extend the single section loop away from the kept part by `height_mm`, with the
    /// footprint offset in the plane by `footprint_offset_mm` (outward positive), walls
    /// stitched to the section and a flat bottom.
    Plinth {
        height_mm: f64,
        footprint_offset_mm: f64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeneratedStyle {
    pub material: Option<u32>,
    /// Required for generated corners when the mesh carries corner colours.
    pub colour: Option<[f64; 4]>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CutParams {
    pub plane: CutPlane,
    pub keep: KeepSide,
    /// Vertices within this world distance of the plane are ON it (not moved).
    pub snap_tolerance_mm: f64,
    pub closure: Closure,
    pub style: GeneratedStyle,
    /// Total section-loop vertices admitted to loop checks and triangulation.
    pub max_loop_vertices: usize,
    /// Plinth footprint miter length bound, as a multiple of |offset|.
    pub max_miter_ratio: f64,
}

// ------------------------------------------------------------------ result

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneratedRole {
    Cap,
    Wall,
    Bottom,
    /// Returned by the declared Blender adapter (changed or new); never produced by a native kernel.
    Adapter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "relation", rename_all = "snake_case")]
pub enum FaceOrigin {
    /// Parent triangle row, material and corner attributes are bit-equal.
    Unchanged { parent: u32 },
    /// A clipped piece of the parent face.
    Split { parent: u32 },
    Generated {
        role: GeneratedRole,
        loop_index: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LoopReport {
    pub vertices: u64,
    /// Area inside the loop in the plane, positive for the outward cap orientation.
    pub area_mm2: f64,
    pub perimeter_mm: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CutReport {
    pub frame: &'static str,
    pub plane_point_mm: [f64; 3],
    pub plane_unit_normal: [f64; 3],
    pub keep: KeepSide,
    /// Outward normal of generated cap/bottom faces (world).
    pub cap_normal: [f64; 3],
    /// The object transform mirrors (det < 0). The result keeps the source orientation:
    /// outward in the mesh-local frame, while its world corner order is inward (negative world
    /// signed volume), exactly as the kept rows were. Nothing is rewound.
    pub world_winding_reversed: bool,
    pub snap_tolerance_mm: f64,
    pub snapped_vertices: u64,
    pub max_snap_distance_mm: f64,
    pub faces_unchanged: u64,
    pub faces_split: u64,
    pub faces_removed: u64,
    pub split_output_faces: u64,
    pub new_cut_vertices: u64,
    pub interpolated_corners: u64,
    pub section_edges: u64,
    pub closure: &'static str,
    pub loops: Vec<LoopReport>,
    pub cap_faces: u64,
    pub wall_faces: u64,
    pub bottom_faces: u64,
    pub plinth_vertices: u64,
    pub split_corner_rule: &'static str,
    pub generated_corner_rule: &'static str,
    pub does_not_establish: &'static [&'static str],
}

/// Sparse corner provenance of one split output face (its parent is in `faces[face]`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplitCornerTrace {
    /// Output face index into `CutResult.faces` and the output triangles.
    pub face: u32,
    /// For each output corner, the weights of the parent face's corners 0..2 (sum 1):
    /// a copied parent corner is a unit vector; a cut corner has exactly two nonzero weights,
    /// (1 - t, t) on the parent edge's corners at the exact interpolation parameter.
    pub weights: [[f64; 3]; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct CutResult {
    pub mesh: Mesh,
    pub faces: Vec<FaceOrigin>,
    /// One entry per `FaceOrigin::Split` output face, in output order; none for unchanged
    /// or generated faces.
    pub split_corners: Vec<SplitCornerTrace>,
    pub report: CutReport,
}

const DOES_NOT_ESTABLISH: &[&str] = &[
    "absence of self-intersection or contact between the kept part and itself (rerun the FM04 check)",
    "general 3D boolean/CSG correctness",
    "semantic identity of any split or generated face",
];

fn refused(field: &str, message: impl Into<String>) -> ModelError {
    edit_error("edit_cut_refused", field, message, 2)
}

// ------------------------------------------------------------------ small math

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    a.map(|x| x * s)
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
fn finite<const N: usize>(a: &[f64; N]) -> bool {
    a.iter().all(|x| x.is_finite())
}
fn unit(a: [f64; 3]) -> Option<[f64; 3]> {
    let m = a.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
    if !(m.is_finite() && m > 0.0) {
        return None;
    }
    let s = a.map(|x| x / m);
    let n = dot(s, s).sqrt();
    Some(s.map(|x| x / n))
}
fn apply(m: &Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}
fn linear_t(m: &Matrix4, v: [f64; 3]) -> [f64; 3] {
    // Transpose of the linear part times v.
    std::array::from_fn(|c| m[0][c] * v[0] + m[1][c] * v[1] + m[2][c] * v[2])
}
fn lerp<const N: usize>(a: [f64; N], b: [f64; N], t: f64) -> [f64; N] {
    std::array::from_fn(|k| a[k] + t * (b[k] - a[k]))
}
fn cofactor(m: &Matrix4, r: usize, c: usize) -> f64 {
    let (r0, r1) = ((r + 1) % 3, (r + 2) % 3);
    let (c0, c1) = ((c + 1) % 3, (c + 2) % 3);
    m[r0][c0] * m[r1][c1] - m[r0][c1] * m[r1][c0]
}
/// Determinant of the linear part; negative for a mirrored placement.
fn linear_det(m: &Matrix4) -> f64 {
    m[0][0] * cofactor(m, 0, 0) + m[0][1] * cofactor(m, 0, 1) + m[0][2] * cofactor(m, 0, 2)
}
fn inverse_affine(m: &Matrix4) -> Option<Matrix4> {
    let cof = |r: usize, c: usize| cofactor(m, r, c);
    let det = linear_det(m);
    if !(det.is_finite() && det != 0.0) {
        return None;
    }
    let mut inv = [[0.0; 4]; 4];
    for r in 0..3 {
        for c in 0..3 {
            inv[r][c] = cof(c, r) / det;
        }
    }
    for r in 0..3 {
        inv[r][3] = -(inv[r][0] * m[0][3] + inv[r][1] * m[1][3] + inv[r][2] * m[2][3]);
    }
    inv[3][3] = 1.0;
    inv.iter().flatten().all(|x| x.is_finite()).then_some(inv)
}

// ------------------------------------------------------------------ 2D polygon helpers

fn orient(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}
/// Shoelace area anchored at the first vertex (large coordinates cannot cancel).
fn area(p: &[[f64; 2]]) -> f64 {
    let o = p[0];
    (1..p.len().saturating_sub(1))
        .map(|i| orient(o, p[i], p[i + 1]))
        .sum::<f64>()
        / 2.0
}
fn on_segment(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> bool {
    p[0] >= a[0].min(b[0])
        && p[0] <= a[0].max(b[0])
        && p[1] >= a[1].min(b[1])
        && p[1] <= a[1].max(b[1])
}
/// Closed-segment intersection, including touching and collinear overlap.
fn segments_meet(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let (o1, o2, o3, o4) = (
        orient(a, b, c),
        orient(a, b, d),
        orient(c, d, a),
        orient(c, d, b),
    );
    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
        && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
    {
        return true;
    }
    (o1 == 0.0 && on_segment(a, b, c))
        || (o2 == 0.0 && on_segment(a, b, d))
        || (o3 == 0.0 && on_segment(c, d, a))
        || (o4 == 0.0 && on_segment(c, d, b))
}
fn inside(poly: &[[f64; 2]], p: [f64; 2]) -> bool {
    let mut odd = false;
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + 1) % n]);
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
            if p[0] < x {
                odd = !odd;
            }
        }
    }
    odd
}

/// Every pair of non-adjacent edges (within and across loops) must not meet, no loop may
/// contain another, every loop must be counter-clockwise (positive) with distinct vertices.
pub(super) fn check_loops(loops: &[Vec<[f64; 2]>], work: &mut Work) -> ModelResult<()> {
    for (li, l) in loops.iter().enumerate() {
        if l.len() < 3 {
            return Err(refused(
                "section",
                format!("section loop {li} has fewer than 3 vertices"),
            ));
        }
        let a = area(l);
        if !(a.is_finite() && a > 0.0) {
            return Err(refused(
                "section",
                format!(
                    "section loop {li} is a hole or degenerate (area {a}); nested/annular sections are not supported"
                ),
            ));
        }
    }
    for li in 0..loops.len() {
        for lj in li..loops.len() {
            let (p, q) = (&loops[li], &loops[lj]);
            for i in 0..p.len() {
                let (a, b) = (p[i], p[(i + 1) % p.len()]);
                if a == b {
                    return Err(refused("section", "section loop has a zero-length edge"));
                }
                let start = if li == lj { i + 1 } else { 0 };
                for j in start..q.len() {
                    work.step(1)?;
                    if li == lj && (j == i + 1 || (i == 0 && j == q.len() - 1)) {
                        continue; // adjacent edges share a vertex
                    }
                    if segments_meet(a, b, q[j], q[(j + 1) % q.len()]) {
                        return Err(refused(
                            "section",
                            format!("section loops {li}/{lj} self-intersect or touch"),
                        ));
                    }
                }
            }
            if li != lj && (inside(q, p[0]) || inside(p, q[0])) {
                return Err(refused(
                    "section",
                    format!("section loop {li}/{lj} is nested inside another; not supported"),
                ));
            }
        }
    }
    Ok(())
}

/// A mitered footprint keeps each edge on its original supporting line, shifted
/// by the offset. Its corresponding edge must still point forward: if it has
/// zero or reversed length, the swept side wall collapsed before the final
/// outline was reached. A reversed square can be simple and positive-area
/// again, so checking only that final outline misses this failure.
fn check_footprint_edges(
    section: &[[f64; 2]],
    footprint: &[[f64; 2]],
    work: &mut Work,
) -> ModelResult<()> {
    for i in 0..section.len() {
        work.step(1)?;
        let j = (i + 1) % section.len();
        let edge = [section[j][0] - section[i][0], section[j][1] - section[i][1]];
        let shifted = [
            footprint[j][0] - footprint[i][0],
            footprint[j][1] - footprint[i][1],
        ];
        let edge_scale = edge[0].abs().max(edge[1].abs());
        let shifted_scale = shifted[0].abs().max(shifted[1].abs());
        if !(edge_scale.is_finite()
            && edge_scale > 0.0
            && shifted_scale.is_finite()
            && shifted_scale > 0.0)
        {
            return Err(refused(
                "closure.footprint_offset_mm",
                format!("footprint edge {i} collapses or is not finite"),
            ));
        }
        // Scale each vector separately so an otherwise valid large edge cannot
        // overflow its dot product. Positive projection means the linear sweep
        // from section edge to footprint edge never reverses that edge.
        let forward = (edge[0] / edge_scale) * (shifted[0] / shifted_scale)
            + (edge[1] / edge_scale) * (shifted[1] / shifted_scale);
        if !(forward.is_finite() && forward > 0.0) {
            return Err(refused(
                "closure.footprint_offset_mm",
                format!("footprint edge {i} reverses after an offset collapse"),
            ));
        }
    }
    Ok(())
}

/// In-plane orthonormal section frame (u, v), with (u, v, handed * cap_normal) right-handed.
/// Kept rows are never rewound. A mirrored placement reverses their world corner order, so
/// the loop frame takes the placement's handedness: an outer loop is then positive either
/// way, and generated faces keep the kept rows' combinatorial orientation.
fn plane_frame(cap_normal: [f64; 3], handed: f64) -> ([f64; 3], [f64; 3]) {
    let u = unit(cross(
        cap_normal,
        if cap_normal[0].abs() <= cap_normal[1].abs() && cap_normal[0].abs() <= cap_normal[2].abs()
        {
            [1.0, 0.0, 0.0]
        } else if cap_normal[1].abs() <= cap_normal[2].abs() {
            [0.0, 1.0, 0.0]
        } else {
            [0.0, 0.0, 1.0]
        },
    ))
    .expect("an axis least aligned with a unit normal");
    let u = cross(u, cap_normal); // in-plane, orthonormal
    let v = scale(cross(cap_normal, u), handed);
    (u, v)
}

/// Shape quality of a counter-clockwise triangle: 4·sqrt(3)·area / (sum of squared edge
/// lengths). It is 1 for an equilateral triangle and tends to 0 for a sliver, which is
/// exactly the case whose orientation a float32 export can reverse.
fn ear_shape(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    let doubled = orient(a, b, c);
    let edges = [(a, b), (b, c), (c, a)]
        .iter()
        .map(|(p, q)| (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2))
        .sum::<f64>();
    2.0 * 3.0_f64.sqrt() * doubled / edges
}

/// Quality-ordered ear clipping of a simple counter-clockwise polygon (checked by
/// `check_loops`).
///
/// **Invariants:** every loop vertex stays a vertex (nothing is merged or dropped),
/// collinear vertices included, and exactly n - 2 triangles are emitted over the loop's own
/// vertices. A stuck or degenerate result is refused.
///
/// **Choice of ear:** among the ears cached as valid, the best-shaped one (`ear_shape`) is
/// clipped; ties go to the lowest loop index, so the result is deterministic. This is a
/// quality heuristic, not a global optimum:
/// - an ear cached as blocked may have been unblocked by an earlier clip and be better, but
///   it is not considered until it is recomputed;
/// - nothing guarantees a lower bound on shape; float32 export stability is verified by the
///   checked export and by the regression on the actual loop below, not implied here.
/// The previous first-valid order could produce a sliver whose float32 export reversed.
/// A synthetic regression checks that failure; the original captured case remains private.
///
/// **Ear validity:** an ear (a, b, c) is valid when it is strictly convex and no other
/// remaining vertex lies in the closed triangle. It is cached per vertex, and clipping b only
/// recomputes a and c. Removing a vertex cannot make a valid ear invalid; it can only unblock
/// one, so a stale blocked status is pessimistic, never wrong. If no cached ear is valid, every
/// remaining ear is recomputed before refusing, and a second empty result refuses.
///
/// **Cost:** the normal path is O(n^2) steps (initial ears, two recomputations per clip,
/// one selection scan per clip). Each full refresh costs O(m^2) more. A refresh can recur
/// after later clips, so the worst case is O(n^3) steps. Every containment test and scan
/// step is billed to `work`, whose step and deadline limits bound the total.
pub(super) fn triangulate(
    p: &[[f64; 2]],
    work: &mut Work,
    charged: &mut u64,
) -> ModelResult<Vec<[usize; 3]>> {
    let n = p.len();
    if n < 3 {
        return Err(refused("section", "section loop has fewer than 3 vertices"));
    }
    let mut prev = work.vec::<usize>(n)?;
    let mut next = work.vec::<usize>(n)?;
    let mut shape = work.vec::<f64>(n)?; // valid ear quality, or -1 when not a valid ear
    *charged += (n * (2 * size_of::<usize>() + size_of::<f64>())) as u64;
    prev.extend((0..n).map(|i| (i + n - 1) % n));
    next.extend((0..n).map(|i| (i + 1) % n));
    let mut out = work.vec::<[usize; 3]>(n - 2)?;
    *charged += ((n - 2) * size_of::<[usize; 3]>()) as u64;

    let ear = |b: usize, prev: &[usize], next: &[usize], work: &mut Work| -> ModelResult<f64> {
        let (a, c) = (prev[b], next[b]);
        work.step(1)?;
        if orient(p[a], p[b], p[c]) <= 0.0 {
            return Ok(-1.0);
        }
        let mut j = next[c];
        while j != a {
            work.step(1)?;
            let q = p[j];
            if orient(p[a], p[b], q) >= 0.0
                && orient(p[b], p[c], q) >= 0.0
                && orient(p[c], p[a], q) >= 0.0
            {
                return Ok(-1.0);
            }
            j = next[j];
        }
        let quality = ear_shape(p[a], p[b], p[c]);
        Ok(if quality.is_finite() && quality > 0.0 {
            quality
        } else {
            -1.0
        })
    };

    for b in 0..n {
        let quality = ear(b, &prev, &next, work)?;
        shape.push(quality);
    }
    let mut start = 0; // any remaining vertex
    let mut remaining = n;
    let mut refreshed = false;
    while remaining > 3 {
        let mut best: Option<(f64, usize)> = None;
        let mut i = start;
        for _ in 0..remaining {
            work.step(1)?;
            let quality = shape[i];
            if quality > 0.0 && best.is_none_or(|(q, k)| quality > q || (quality == q && i < k)) {
                best = Some((quality, i));
            }
            i = next[i];
        }
        let Some((_, b)) = best else {
            if refreshed {
                return Err(refused("section", "section loop could not be triangulated"));
            }
            let mut i = start;
            for _ in 0..remaining {
                shape[i] = ear(i, &prev, &next, work)?;
                i = next[i];
            }
            refreshed = true;
            continue;
        };
        let (a, c) = (prev[b], next[b]);
        out.push([a, b, c]);
        next[a] = c;
        prev[c] = a;
        shape[b] = -1.0;
        remaining -= 1;
        start = a;
        shape[a] = ear(a, &prev, &next, work)?;
        shape[c] = ear(c, &prev, &next, work)?;
        refreshed = false;
    }
    let b = start;
    let (a, c) = (prev[b], next[b]);
    if orient(p[a], p[b], p[c]) <= 0.0 {
        return Err(refused("section", "section triangulation ends degenerate"));
    }
    out.push([a, b, c]);
    Ok(out)
}

// ------------------------------------------------------------------ charged growth

fn push<T>(work: &mut Work, v: &mut Vec<T>, item: T, charged: &mut u64) -> ModelResult<()> {
    if v.len() == v.capacity() {
        let grow = v.capacity().max(4);
        work.admit((grow * size_of::<T>()) as u64)?;
        *charged += (grow * size_of::<T>()) as u64;
        v.try_reserve_exact(grow)
            .map_err(|_| budget("allocation"))?;
    }
    v.push(item);
    Ok(())
}

// ------------------------------------------------------------------ clipping

#[derive(Clone, Copy, Debug)]
enum PVert {
    /// Parent corner k of the face.
    Corner(usize),
    /// Cut vertex on the edge from corner `a` to corner `b`, at parameter `t` from `a`.
    Cut {
        a: usize,
        b: usize,
        vertex: u32,
        t: f64,
    },
}

struct LoopEdge {
    from: Key,
    to: Key,
    from_vertex: u32,
    to_vertex: u32,
}

struct Clip {
    poly: [PVert; 4],
    len: usize,
}

struct Frame<'a> {
    mesh: &'a Mesh,
    transform: &'a Matrix4,
    side: Vec<i8>,
    dist: Vec<f64>,
    /// Exact shared cut vertices: canonical (low, high) endpoint positions -> (index, t low->high).
    cuts: BTreeMap<(Key, Key), (u32, f64)>,
    cut_positions: Vec<[f64; 3]>,
    base: u32,
}

impl Frame<'_> {
    fn corners(&self, face: usize) -> [u32; 3] {
        self.mesh.triangles[face]
    }
    /// The shared cut vertex of edge (i, j); created on first use.
    fn cut(
        &mut self,
        i: u32,
        j: u32,
        work: &mut Work,
        charged: &mut u64,
    ) -> ModelResult<(u32, f64)> {
        let (pi, pj) = (
            self.mesh.positions[i as usize],
            self.mesh.positions[j as usize],
        );
        let (ki, kj) = (key(pi), key(pj));
        let (lo, hi, lo_i, hi_i) = if ki <= kj {
            (ki, kj, i, j)
        } else {
            (kj, ki, j, i)
        };
        let t_lo = if let Some(&(vertex, t)) = self.cuts.get(&(lo, hi)) {
            (vertex, t)
        } else {
            let (dl, dh) = (self.dist[lo_i as usize], self.dist[hi_i as usize]);
            let t = dl / (dl - dh);
            let p = lerp(from_key(lo), from_key(hi), t);
            if !(t > 0.0 && t < 1.0 && finite(&p)) {
                return Err(refused(
                    "plane",
                    "cut parameter is not strictly inside an edge",
                ));
            }
            let vertex = self
                .base
                .checked_add(self.cut_positions.len() as u32)
                .ok_or_else(|| budget("max_vertices"))?;
            work.admit(MAP_ENTRY_BYTES)?;
            *charged += MAP_ENTRY_BYTES;
            self.cuts.insert((lo, hi), (vertex, t));
            push(work, &mut self.cut_positions, p, charged)?;
            (vertex, t)
        };
        // Parameter measured from i.
        Ok(if ki <= kj {
            t_lo
        } else {
            (t_lo.0, 1.0 - t_lo.1)
        })
    }
    /// Sutherland-Hodgman clip of one crossing face against the kept half-space.
    fn clip(&mut self, face: usize, work: &mut Work, charged: &mut u64) -> ModelResult<Clip> {
        let v = self.corners(face);
        let s = v.map(|i| self.side[i as usize]);
        let mut poly = [PVert::Corner(0); 4];
        let mut len = 0;
        for a in 0..3 {
            let b = (a + 1) % 3;
            if s[a] >= 0 {
                poly[len] = PVert::Corner(a);
                len += 1;
            }
            if s[a] * s[b] < 0 {
                let (vertex, t) = self.cut(v[a], v[b], work, charged)?;
                poly[len] = PVert::Cut { a, b, vertex, t };
                len += 1;
            }
        }
        Ok(Clip { poly, len })
    }
    fn vertex_of(&self, face: usize, p: PVert) -> u32 {
        match p {
            PVert::Corner(k) => self.corners(face)[k],
            PVert::Cut { vertex, .. } => vertex,
        }
    }
    fn on_plane(&self, face: usize, p: PVert) -> bool {
        match p {
            PVert::Corner(k) => self.side[self.corners(face)[k] as usize] == 0,
            PVert::Cut { .. } => true,
        }
    }
    fn local(&self, vertex: u32) -> [f64; 3] {
        let v = vertex as usize;
        if v < self.mesh.positions.len() {
            self.mesh.positions[v]
        } else {
            self.cut_positions[v - self.mesh.positions.len()]
        }
    }
    fn world(&self, vertex: u32) -> [f64; 3] {
        apply(self.transform, self.local(vertex))
    }
}

/// Kept pieces of a clipped polygon, as output triangles (polygon-vertex indices).
fn pieces(clip: &Clip, frame: &Frame, face: usize) -> ModelResult<([[usize; 3]; 2], usize)> {
    let world = |k: usize| frame.world(frame.vertex_of(face, clip.poly[k]));
    let doubled = |t: [usize; 3]| {
        let n = cross(sub(world(t[1]), world(t[0])), sub(world(t[2]), world(t[0])));
        dot(n, n).sqrt()
    };
    let (tris, count) = if clip.len == 3 {
        ([[0, 1, 2], [0, 0, 0]], 1)
    } else {
        // Of the two diagonals, keep the one whose smaller triangle is larger.
        let first = [[0, 1, 2], [0, 2, 3]];
        let second = [[1, 2, 3], [1, 3, 0]];
        let score = |t: &[[usize; 3]; 2]| doubled(t[0]).min(doubled(t[1]));
        (
            if score(&first) >= score(&second) {
                first
            } else {
                second
            },
            2,
        )
    };
    for t in &tris[..count] {
        let d = doubled(*t);
        if !(d.is_finite() && d > 0.0) {
            return Err(refused(
                "snap_tolerance_mm",
                format!("face {face} splits into a degenerate triangle; raise the snap tolerance"),
            ));
        }
    }
    Ok((tris, count))
}

// ------------------------------------------------------------------ kernel

fn validate(
    mesh: &Mesh,
    transform: &Matrix4,
    material_count: usize,
    params: &CutParams,
) -> ModelResult<([f64; 3], Matrix4)> {
    if !finite(&params.plane.point_mm) {
        return Err(invalid("plane.point_mm", "Cut plane point must be finite"));
    }
    let n = unit(params.plane.normal).ok_or_else(|| {
        invalid(
            "plane.normal",
            "Cut plane normal must be finite and nonzero",
        )
    })?;
    if !(params.snap_tolerance_mm.is_finite() && params.snap_tolerance_mm >= 0.0) {
        return Err(invalid(
            "snap_tolerance_mm",
            "Snap tolerance must be finite and >= 0",
        ));
    }
    if params.max_loop_vertices < 3 {
        return Err(invalid("max_loop_vertices", "At least 3 loop vertices"));
    }
    if !(params.max_miter_ratio.is_finite() && params.max_miter_ratio >= 1.0) {
        return Err(invalid(
            "max_miter_ratio",
            "Miter ratio must be finite and >= 1",
        ));
    }
    if let Closure::Plinth {
        height_mm,
        footprint_offset_mm,
    } = params.closure
    {
        if !(height_mm.is_finite() && height_mm > 0.0) || !footprint_offset_mm.is_finite() {
            return Err(invalid(
                "closure",
                "Plinth height must be finite and positive, footprint offset finite",
            ));
        }
    }
    if params
        .style
        .material
        .is_some_and(|m| m as usize >= material_count)
    {
        return Err(invalid(
            "style.material",
            "Generated material does not exist",
        ));
    }
    if params.style.colour.is_some_and(|c| !finite(&c)) {
        return Err(invalid("style.colour", "Generated colour must be finite"));
    }
    if params.closure != Closure::Open
        && mesh.corner_colours.is_some()
        && params.style.colour.is_none()
    {
        return Err(invalid(
            "style.colour",
            "The mesh carries corner colours; generated faces need an explicit colour",
        ));
    }
    if transform[3] != [0.0, 0.0, 0.0, 1.0] || !transform.iter().flatten().all(|x| x.is_finite()) {
        return Err(invalid(
            "transform",
            "Expected a finite affine object transform",
        ));
    }
    let inverse = inverse_affine(transform)
        .ok_or_else(|| invalid("transform", "Object transform is singular"))?;
    let faces = mesh.triangles.len();
    let corners = faces
        .checked_mul(3)
        .ok_or_else(|| budget("max_triangles"))?;
    if mesh.face_materials.len() != faces
        || mesh
            .corner_normals
            .as_ref()
            .is_some_and(|v| v.len() != corners)
        || mesh.corner_uv0.as_ref().is_some_and(|v| v.len() != corners)
        || mesh
            .corner_colours
            .as_ref()
            .is_some_and(|v| v.len() != corners)
    {
        return Err(invalid(
            "mesh",
            "Face/corner attribute tables disagree with faces",
        ));
    }
    if mesh.positions.len() > u32::MAX as usize / 2 {
        return Err(budget("max_vertices"));
    }
    Ok((n, inverse))
}

/// Cut `mesh` (placed by `transform`) by a world plane; see the module documentation.
pub fn cut_mesh(
    mesh: &Mesh,
    transform: &Matrix4,
    material_count: usize,
    params: &CutParams,
    work: &mut Work,
) -> ModelResult<CutResult> {
    work.check()?;
    let (n, inverse) = validate(mesh, transform, material_count, params)?;
    let sign = match params.keep {
        KeepSide::Positive => 1.0,
        KeepSide::Negative => -1.0,
    };
    let cap_normal = scale(n, -sign);
    // `validate` refused a singular transform, so the sign is defined.
    let handed = if linear_det(transform) < 0.0 {
        -1.0
    } else {
        1.0
    };
    let tol = params.snap_tolerance_mm;
    let point = params.plane.point_mm;
    let mut charged = 0_u64; // transient admissions released at the end

    // Pass A: signed world distance and side of every position.
    let count = mesh.positions.len();
    let mut dist = work.vec::<f64>(count)?;
    let mut side = work.vec::<i8>(count)?;
    charged += (count * (size_of::<f64>() + size_of::<i8>())) as u64;
    let (mut snapped, mut max_snap) = (0_u64, 0.0_f64);
    for p in &mesh.positions {
        work.step(1)?;
        if !finite(p) {
            return Err(invalid("mesh.positions", "Nonfinite position"));
        }
        let d = dot(sub(apply(transform, *p), point), n);
        if !d.is_finite() {
            return Err(invalid("mesh.positions", "Nonfinite world distance"));
        }
        let s = if d.abs() <= tol {
            snapped += 1;
            max_snap = max_snap.max(d.abs());
            0
        } else if sign * d > 0.0 {
            1
        } else {
            -1
        };
        dist.push(d);
        side.push(s);
    }
    let mut frame = Frame {
        mesh,
        transform,
        side,
        dist,
        cuts: BTreeMap::new(),
        cut_positions: Vec::new(),
        base: count as u32,
    };

    // Pass B: classify faces, create exact shared cut vertices, collect section edges.
    let (mut unchanged, mut split, mut removed, mut split_out) = (0_u64, 0_u64, 0_u64, 0_u64);
    let mut edges: Vec<LoopEdge> = Vec::new();
    // On-plane edges of whole faces: undirected key -> (kept uses, removed uses, kept edge).
    let mut on_edges: BTreeMap<(Key, Key), (u32, u32, Option<LoopEdge>)> = BTreeMap::new();
    for (face, tri) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        if tri.iter().any(|&v| v as usize >= count) {
            return Err(invalid("mesh.triangles", "Vertex index out of range"));
        }
        let s = tri.map(|v| frame.side[v as usize]);
        let (keep, gone) = (
            s.iter().filter(|&&x| x > 0).count(),
            s.iter().filter(|&&x| x < 0).count(),
        );
        if keep == 0 && gone == 0 {
            return Err(refused(
                "plane",
                format!(
                    "face {face} lies in the cut plane; move the plane or change the tolerance"
                ),
            ));
        }
        if keep == 0 || gone == 0 {
            if gone == 0 {
                unchanged += 1;
            } else {
                removed += 1;
            }
            for a in 0..3 {
                let b = (a + 1) % 3;
                if s[a] == 0 && s[b] == 0 {
                    let (ka, kb) = (
                        key(mesh.positions[tri[a] as usize]),
                        key(mesh.positions[tri[b] as usize]),
                    );
                    let undirected = if ka <= kb { (ka, kb) } else { (kb, ka) };
                    if !on_edges.contains_key(&undirected) {
                        work.admit(MAP_ENTRY_BYTES)?;
                        charged += MAP_ENTRY_BYTES;
                    }
                    let entry = on_edges.entry(undirected).or_insert((0, 0, None));
                    if gone == 0 {
                        entry.0 += 1;
                        entry.2 = Some(LoopEdge {
                            from: ka,
                            to: kb,
                            from_vertex: tri[a],
                            to_vertex: tri[b],
                        });
                    } else {
                        entry.1 += 1;
                    }
                }
            }
            continue;
        }
        split += 1;
        let clip = frame.clip(face, work, &mut charged)?;
        let (_, pieces_count) = pieces(&clip, &frame, face)?;
        split_out += pieces_count as u64;
        let mut section = 0;
        for i in 0..clip.len {
            let (p, q) = (clip.poly[i], clip.poly[(i + 1) % clip.len]);
            if frame.on_plane(face, p) && frame.on_plane(face, q) {
                section += 1;
                let (vp, vq) = (frame.vertex_of(face, p), frame.vertex_of(face, q));
                let edge = LoopEdge {
                    from: key(frame.local(vp)),
                    to: key(frame.local(vq)),
                    from_vertex: vp,
                    to_vertex: vq,
                };
                push(work, &mut edges, edge, &mut charged)?;
            }
        }
        if section != 1 {
            return Err(refused(
                "plane",
                format!("face {face} has an ambiguous section"),
            ));
        }
    }
    if split == 0 && removed == 0 {
        return Err(edit_error(
            "edit_no_change",
            "plane",
            "The plane removes no face of this mesh",
            1,
        ));
    }
    if unchanged == 0 && split == 0 {
        return Err(refused("plane", "The cut would remove the entire mesh"));
    }
    for (undirected, (kept_uses, removed_uses, kept_edge)) in std::mem::take(&mut on_edges) {
        work.step(1)?;
        if kept_uses + removed_uses > 2 {
            return Err(refused(
                "section",
                format!(
                    "non-manifold edge in the cut plane ({:?})",
                    from_key(undirected.0)
                ),
            ));
        }
        // A section edge only where the cut removed the other face; an edge that was
        // already open (an existing opening) is never treated as part of the section.
        if kept_uses == 1 && removed_uses == 1 {
            push(
                work,
                &mut edges,
                kept_edge.expect("kept use recorded"),
                &mut charged,
            )?;
        }
    }

    // Section loops (cap direction reverses the kept faces' boundary direction).
    let closure_name = match params.closure {
        Closure::Open => "open",
        Closure::Cap => "cap",
        Closure::Plinth { .. } => "plinth",
    };
    let mut loops_nodes: Vec<Vec<(Key, u32)>> = Vec::new();
    let mut loops_2d: Vec<Vec<[f64; 2]>> = Vec::new();
    let (u, v) = plane_frame(cap_normal, handed);
    let to2 = |w: [f64; 3]| {
        let r = sub(w, point);
        [dot(r, u), dot(r, v)]
    };
    if params.closure != Closure::Open {
        let mut next: BTreeMap<Key, (Key, u32)> = BTreeMap::new();
        let mut prev: BTreeMap<Key, Key> = BTreeMap::new();
        let mut vertex_of: BTreeMap<Key, u32> = BTreeMap::new();
        for e in &edges {
            work.step(1)?;
            work.admit(3 * MAP_ENTRY_BYTES)?;
            charged += 3 * MAP_ENTRY_BYTES;
            if next.insert(e.to, (e.from, e.from_vertex)).is_some()
                || prev.insert(e.from, e.to).is_some()
            {
                return Err(refused(
                    "section",
                    "the section branches or touches itself at a vertex (non-manifold loop)",
                ));
            }
            for (k, vx) in [(e.from, e.from_vertex), (e.to, e.to_vertex)] {
                let slot = vertex_of.entry(k).or_insert(vx);
                *slot = (*slot).min(vx);
            }
        }
        let total = next.len();
        if total > params.max_loop_vertices {
            return Err(budget("max_loop_vertices"));
        }
        let mut visited = work.vec::<Key>(total)?;
        let mut starts = work.vec::<Key>(total)?;
        charged += (2 * total * size_of::<Key>()) as u64;
        starts.extend(next.keys().copied());
        for start in starts {
            if visited.binary_search(&start).is_ok() {
                continue;
            }
            let mut nodes = Vec::new();
            let mut at = start;
            loop {
                work.step(1)?;
                push(work, &mut nodes, (at, vertex_of[&at]), &mut charged)?;
                let pos = visited.binary_search(&at).unwrap_err();
                visited.insert(pos, at);
                let Some(&(to, _)) = next.get(&at) else {
                    return Err(refused(
                        "section",
                        "the section is open: it meets an existing opening, which is never filled",
                    ));
                };
                if to == start {
                    break;
                }
                if visited.binary_search(&to).is_ok() {
                    return Err(refused("section", "section loops share a vertex"));
                }
                at = to;
            }
            let mut pts = work.vec::<[f64; 2]>(nodes.len())?;
            charged += (nodes.len() * size_of::<[f64; 2]>()) as u64;
            pts.extend(
                nodes
                    .iter()
                    .map(|&(k, _)| to2(apply(transform, from_key(k)))),
            );
            push(work, &mut loops_nodes, nodes, &mut charged)?;
            push(work, &mut loops_2d, pts, &mut charged)?;
        }
        if loops_nodes.is_empty() && matches!(params.closure, Closure::Plinth { .. }) {
            return Err(refused(
                "closure",
                "a plinth needs exactly one section loop; the cut crosses no face",
            ));
        }
        // Every node needs an outgoing edge too (closed): a node reached only as a target.
        if prev.keys().any(|k| !next.contains_key(k)) {
            return Err(refused(
                "section",
                "the section is open: it meets an existing opening, which is never filled",
            ));
        }
        check_loops(&loops_2d, work)?;
    }

    // Generated faces.
    let mut generated: Vec<([u32; 3], GeneratedRole, u32)> = Vec::new();
    let mut bottom_local: Vec<[f64; 3]> = Vec::new();
    let bottom_base = count as u32 + frame.cut_positions.len() as u32;
    let mut report_loops = work.vec::<LoopReport>(loops_nodes.len())?; // retained in the result
    for (li, (nodes, pts)) in loops_nodes.iter().zip(&loops_2d).enumerate() {
        let perimeter: f64 = (0..pts.len())
            .map(|i| {
                let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
            })
            .sum();
        report_loops.push(LoopReport {
            vertices: nodes.len() as u64,
            area_mm2: area(pts),
            perimeter_mm: perimeter,
        });
        match params.closure {
            Closure::Open => {}
            Closure::Cap => {
                for [a, b, c] in triangulate(pts, work, &mut charged)? {
                    push(
                        work,
                        &mut generated,
                        (
                            [nodes[a].1, nodes[b].1, nodes[c].1],
                            GeneratedRole::Cap,
                            li as u32,
                        ),
                        &mut charged,
                    )?;
                }
            }
            Closure::Plinth {
                height_mm,
                footprint_offset_mm,
            } => {
                if loops_nodes.len() != 1 {
                    return Err(refused(
                        "closure",
                        format!(
                            "a plinth needs exactly one section loop; found {}",
                            loops_nodes.len()
                        ),
                    ));
                }
                let m = pts.len();
                let mut footprint = work.vec::<[f64; 2]>(m)?;
                charged += (m * size_of::<[f64; 2]>()) as u64;
                for i in 0..m {
                    work.step(1)?;
                    let normal = |a: [f64; 2], b: [f64; 2]| {
                        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                        let len = (dx * dx + dy * dy).sqrt();
                        [dy / len, -dx / len]
                    };
                    let n1 = normal(pts[(i + m - 1) % m], pts[i]);
                    let n2 = normal(pts[i], pts[(i + 1) % m]);
                    let denom = 1.0 + n1[0] * n2[0] + n1[1] * n2[1];
                    let miter = [(n1[0] + n2[0]) / denom, (n1[1] + n2[1]) / denom];
                    let ratio = (miter[0] * miter[0] + miter[1] * miter[1]).sqrt();
                    if footprint_offset_mm != 0.0
                        && !(denom > 0.0 && ratio.is_finite() && ratio <= params.max_miter_ratio)
                    {
                        return Err(refused(
                            "closure.footprint_offset_mm",
                            format!("footprint corner {i} miter exceeds max_miter_ratio"),
                        ));
                    }
                    let d = if footprint_offset_mm == 0.0 {
                        [0.0, 0.0]
                    } else {
                        [
                            miter[0] * footprint_offset_mm,
                            miter[1] * footprint_offset_mm,
                        ]
                    };
                    footprint.push([pts[i][0] + d[0], pts[i][1] + d[1]]);
                    let top = apply(transform, from_key(nodes[i].0));
                    let world = add(
                        add(top, add(scale(u, d[0]), scale(v, d[1]))),
                        scale(cap_normal, height_mm),
                    );
                    let local = apply(&inverse, world);
                    if !finite(&local) {
                        return Err(refused("closure", "plinth vertex is not representable"));
                    }
                    push(work, &mut bottom_local, local, &mut charged)?;
                }
                check_footprint_edges(pts, &footprint, work)?;
                check_loops(std::slice::from_ref(&footprint), work).map_err(|_| {
                    refused(
                        "closure.footprint_offset_mm",
                        "the offset footprint collapses or self-intersects",
                    )
                })?;
                for i in 0..m {
                    let j = (i + 1) % m;
                    let (a, b) = (nodes[i].1, nodes[j].1);
                    let (a2, b2) = (bottom_base + i as u32, bottom_base + j as u32);
                    for tri in [[a, b, b2], [a, b2, a2]] {
                        push(
                            work,
                            &mut generated,
                            (tri, GeneratedRole::Wall, 0),
                            &mut charged,
                        )?;
                    }
                }
                for [a, b, c] in triangulate(&footprint, work, &mut charged)? {
                    let tri = [a, b, c].map(|k| bottom_base + k as u32);
                    push(
                        work,
                        &mut generated,
                        (tri, GeneratedRole::Bottom, 0),
                        &mut charged,
                    )?;
                }
            }
        }
    }

    // Pass C: build the output mesh exactly.
    let out_faces = (unchanged + split_out) as usize + generated.len();
    let out_positions = count + frame.cut_positions.len() + bottom_local.len();
    let mut positions = work.vec::<[f64; 3]>(out_positions)?;
    positions.extend_from_slice(&mesh.positions);
    positions.extend_from_slice(&frame.cut_positions);
    positions.extend_from_slice(&bottom_local);
    let local_of = |i: u32| positions[i as usize];
    let world_of = |i: u32| apply(transform, local_of(i));
    let mut triangles = work.vec::<[u32; 3]>(out_faces)?;
    let mut materials = work.vec::<Option<u32>>(out_faces)?;
    let mut origins = work.vec::<FaceOrigin>(out_faces)?;
    let mut normals = match mesh.corner_normals {
        Some(_) => Some(work.vec::<[f64; 3]>(out_faces * 3)?),
        None => None,
    };
    let mut uvs = match mesh.corner_uv0 {
        Some(_) => Some(work.vec::<[f64; 2]>(out_faces * 3)?),
        None => None,
    };
    let mut colours = match mesh.corner_colours {
        Some(_) => Some(work.vec::<[f64; 4]>(out_faces * 3)?),
        None => None,
    };
    let mut split_corners = work.vec::<SplitCornerTrace>(split_out as usize)?;
    let mut interpolated = 0_u64;
    for (face, tri) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        let s = tri.map(|v| frame.side[v as usize]);
        let gone = s.iter().any(|&x| x < 0);
        let keep = s.iter().any(|&x| x > 0);
        if !gone {
            triangles.push(*tri);
            materials.push(mesh.face_materials[face]);
            origins.push(FaceOrigin::Unchanged {
                parent: face as u32,
            });
            let rows = face * 3..face * 3 + 3;
            if let (Some(out), Some(src)) = (normals.as_mut(), &mesh.corner_normals) {
                out.extend_from_slice(&src[rows.clone()]);
            }
            if let (Some(out), Some(src)) = (uvs.as_mut(), &mesh.corner_uv0) {
                out.extend_from_slice(&src[rows.clone()]);
            }
            if let (Some(out), Some(src)) = (colours.as_mut(), &mesh.corner_colours) {
                out.extend_from_slice(&src[rows]);
            }
            continue;
        }
        if !keep {
            continue;
        }
        let clip = frame.clip(face, work, &mut charged)?;
        let (tris, n_tris) = pieces(&clip, &frame, face)?;
        for t in &tris[..n_tris] {
            let weights = t.map(|k| {
                let mut w = [0.0; 3];
                match clip.poly[k] {
                    PVert::Corner(c) => w[c] = 1.0,
                    PVert::Cut { a, b, t, .. } => {
                        w[a] = 1.0 - t;
                        w[b] = t;
                    }
                }
                w
            });
            split_corners.push(SplitCornerTrace {
                face: triangles.len() as u32,
                weights,
            });
            triangles.push(t.map(|k| frame.vertex_of(face, clip.poly[k])));
            materials.push(mesh.face_materials[face]);
            origins.push(FaceOrigin::Split {
                parent: face as u32,
            });
            for &k in t {
                let row = |c: usize| face * 3 + c;
                match clip.poly[k] {
                    PVert::Corner(c) => {
                        if let (Some(out), Some(src)) = (normals.as_mut(), &mesh.corner_normals) {
                            out.push(src[row(c)]);
                        }
                        if let (Some(out), Some(src)) = (uvs.as_mut(), &mesh.corner_uv0) {
                            out.push(src[row(c)]);
                        }
                        if let (Some(out), Some(src)) = (colours.as_mut(), &mesh.corner_colours) {
                            out.push(src[row(c)]);
                        }
                    }
                    PVert::Cut { a, b, t, .. } => {
                        interpolated += 1;
                        if let (Some(out), Some(src)) = (normals.as_mut(), &mesh.corner_normals) {
                            let raw = lerp(src[row(a)], src[row(b)], t);
                            out.push(unit(raw).unwrap_or(raw));
                        }
                        if let (Some(out), Some(src)) = (uvs.as_mut(), &mesh.corner_uv0) {
                            out.push(lerp(src[row(a)], src[row(b)], t));
                        }
                        if let (Some(out), Some(src)) = (colours.as_mut(), &mesh.corner_colours) {
                            out.push(lerp(src[row(a)], src[row(b)], t));
                        }
                    }
                }
            }
        }
    }
    let (mut caps, mut walls, mut bottoms) = (0_u64, 0_u64, 0_u64);
    for &(tri, role, loop_index) in &generated {
        work.step(1)?;
        let w = tri.map(world_of);
        let face_normal = unit(cross(sub(w[1], w[0]), sub(w[2], w[0])))
            .ok_or_else(|| refused("closure", "a generated face is degenerate"))?;
        match role {
            GeneratedRole::Cap => caps += 1,
            GeneratedRole::Wall => walls += 1,
            GeneratedRole::Bottom => bottoms += 1,
            GeneratedRole::Adapter => unreachable!("native kernels never emit adapter faces"),
        }
        triangles.push(tri);
        materials.push(params.style.material);
        origins.push(FaceOrigin::Generated { role, loop_index });
        // Flat normal in the mesh-local normal frame: transpose(L) * world normal. Under a
        // mirrored placement the world corner order is inward, so the outward normal is
        // its negation (the local corner order stays outward, as for the kept rows).
        let local_normal = unit(linear_t(transform, scale(face_normal, handed)))
            .ok_or_else(|| refused("closure", "generated normal is not representable"))?;
        for _ in 0..3 {
            if let Some(out) = normals.as_mut() {
                out.push(local_normal);
            }
            if let Some(out) = uvs.as_mut() {
                out.push([0.0, 0.0]);
            }
            if let (Some(out), Some(colour)) = (colours.as_mut(), params.style.colour) {
                out.push(colour);
            }
        }
    }
    let new_cut_vertices = frame.cut_positions.len() as u64;
    drop(frame);
    work.release(charged);
    work.check()?;
    Ok(CutResult {
        mesh: Mesh {
            id: mesh.id.clone(),
            positions,
            triangles,
            corner_normals: normals,
            corner_uv0: uvs,
            corner_colours: colours,
            face_materials: materials,
        },
        faces: origins,
        split_corners,
        report: CutReport {
            frame: "world_mm",
            plane_point_mm: point,
            plane_unit_normal: n,
            keep: params.keep,
            cap_normal,
            world_winding_reversed: handed < 0.0,
            snap_tolerance_mm: tol,
            snapped_vertices: snapped,
            max_snap_distance_mm: max_snap,
            faces_unchanged: unchanged,
            faces_split: split,
            faces_removed: removed,
            split_output_faces: split_out,
            new_cut_vertices,
            interpolated_corners: interpolated,
            section_edges: edges.len() as u64,
            closure: closure_name,
            loops: report_loops,
            cap_faces: caps,
            wall_faces: walls,
            bottom_faces: bottoms,
            plinth_vertices: bottom_local.len() as u64,
            split_corner_rule: "split corners: position, uv0 and colour linearly interpolated at the exact edge parameter; normals interpolated then renormalized; kept corners copied",
            generated_corner_rule: "generated corners: flat face normal in the mesh-local normal frame, uv0 [0,0], colour = style.colour; material = style.material",
            does_not_establish: DOES_NOT_ESTABLISH,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::super::EditLimits;
    use super::*;
    use crate::modeller::mesh::IDENTITY;
    use std::collections::BTreeMap as Map;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    /// Outward (counter-clockwise from outside) box faces over corner i = (x bit0, y bit1,
    /// z bit2); normals derived by hand from corner cross products.
    const BOX: [[u32; 3]; 12] = [
        [0, 2, 1],
        [1, 2, 3],
        [4, 5, 6],
        [5, 7, 6],
        [0, 1, 4],
        [1, 5, 4],
        [2, 6, 3],
        [3, 6, 7],
        [0, 4, 2],
        [2, 4, 6],
        [1, 3, 5],
        [3, 7, 5],
    ];

    fn mesh(positions: Vec<[f64; 3]>, triangles: Vec<[u32; 3]>) -> Mesh {
        let n = triangles.len();
        Mesh {
            id: "m".into(),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; n],
        }
    }
    fn add_box(p: &mut Vec<[f64; 3]>, t: &mut Vec<[u32; 3]>, lo: [f64; 3], hi: [f64; 3]) {
        let base = p.len() as u32;
        p.extend((0..8).map(|i| {
            [
                if i & 1 == 0 { lo[0] } else { hi[0] },
                if i & 2 == 0 { lo[1] } else { hi[1] },
                if i & 4 == 0 { lo[2] } else { hi[2] },
            ]
        }));
        t.extend(BOX.iter().map(|f| f.map(|v| v + base)));
    }
    fn cube() -> Mesh {
        let (mut p, mut t) = (Vec::new(), Vec::new());
        add_box(&mut p, &mut t, [0.0; 3], [1.0; 3]);
        mesh(p, t)
    }
    /// Same faces with independent corners: coincident positions, no shared indices.
    fn soup(m: &Mesh) -> Mesh {
        let positions = m
            .triangles
            .iter()
            .flatten()
            .map(|&v| m.positions[v as usize])
            .collect();
        let triangles = (0..m.triangles.len() as u32)
            .map(|f| [3 * f, 3 * f + 1, 3 * f + 2])
            .collect();
        mesh(positions, triangles)
    }
    fn params(z: f64, keep: KeepSide, closure: Closure) -> CutParams {
        CutParams {
            plane: CutPlane {
                point_mm: [0.0, 0.0, z],
                normal: [0.0, 0.0, 1.0],
            },
            keep,
            snap_tolerance_mm: 1e-9,
            closure,
            style: GeneratedStyle {
                material: Some(0),
                colour: None,
            },
            max_loop_vertices: 4096,
            max_miter_ratio: 4.0,
        }
    }
    fn run(m: &Mesh, t: &Matrix4, p: &CutParams) -> ModelResult<CutResult> {
        let limits = EditLimits::default();
        let mut work = Work::new(&limits).unwrap();
        cut_mesh(m, t, 1, p, &mut work)
    }

    // ------------------------------------------------ independent oracles
    fn world(m: &Mesh, t: &Matrix4, f: usize) -> [[f64; 3]; 3] {
        m.triangles[f].map(|v| {
            let p = m.positions[v as usize];
            std::array::from_fn(|r| t[r][0] * p[0] + t[r][1] * p[1] + t[r][2] * p[2] + t[r][3])
        })
    }
    fn volume(m: &Mesh, t: &Matrix4) -> f64 {
        (0..m.triangles.len())
            .map(|f| {
                let [a, b, c] = world(m, t, f);
                (a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
                    + a[2] * (b[0] * c[1] - b[1] * c[0]))
                    / 6.0
            })
            .sum()
    }
    /// Closed and consistently oriented by exact position: each undirected edge is used
    /// exactly once in each direction.
    fn closed_oriented(m: &Mesh) -> bool {
        let bits = |v: u32| m.positions[v as usize].map(|x| (x + 0.0).to_bits());
        let mut uses: Map<([u64; 3], [u64; 3]), (u32, u32)> = Map::new();
        for tri in &m.triangles {
            for k in 0..3 {
                let (a, b) = (bits(tri[k]), bits(tri[(k + 1) % 3]));
                let e = uses.entry(if a < b { (a, b) } else { (b, a) }).or_default();
                if a < b { e.0 += 1 } else { e.1 += 1 }
            }
        }
        uses.values().all(|&(f, r)| f == 1 && r == 1)
    }
    fn face_normal(w: [[f64; 3]; 3]) -> [f64; 3] {
        unit(cross(sub(w[1], w[0]), sub(w[2], w[0]))).unwrap()
    }
    fn count(r: &CutResult, want: fn(&FaceOrigin) -> bool) -> usize {
        r.faces.iter().filter(|f| want(f)).count()
    }

    #[test]
    fn cube_cut_and_capped_is_a_closed_half_box_with_exact_relations() {
        let m = cube();
        assert!(closed_oriented(&m));
        let r = run(
            &m,
            &IDENTITY,
            &params(0.5, KeepSide::Negative, Closure::Cap),
        )
        .unwrap();
        let out = &r.mesh;
        assert!((volume(out, &IDENTITY) - 0.5).abs() < 1e-12);
        assert!(closed_oriented(out));
        let rep = &r.report;
        assert_eq!(
            (
                rep.faces_unchanged,
                rep.faces_split,
                rep.faces_removed,
                rep.split_output_faces
            ),
            (2, 8, 2, 12)
        );
        // 4 vertical edges + 4 side diagonals cross the plane: one shared vertex each.
        assert_eq!(rep.new_cut_vertices, 8);
        assert_eq!(rep.loops.len(), 1);
        assert_eq!(rep.loops[0].vertices, 8);
        assert!((rep.loops[0].area_mm2 - 1.0).abs() < 1e-12);
        assert_eq!(rep.cap_faces, 6);
        assert_eq!(out.triangles.len(), 2 + 12 + 6);
        assert_eq!(count(&r, |f| matches!(f, FaceOrigin::Unchanged { .. })), 2);
        assert_eq!(count(&r, |f| matches!(f, FaceOrigin::Split { .. })), 12);
        // Cap faces lie in the plane and face the removed side (+z).
        for (i, origin) in r.faces.iter().enumerate() {
            let w = world(out, &IDENTITY, i);
            match origin {
                FaceOrigin::Unchanged { parent } => {
                    assert_eq!(out.triangles[i], m.triangles[*parent as usize]);
                }
                FaceOrigin::Generated { role, .. } => {
                    assert_eq!(*role, GeneratedRole::Cap);
                    assert!(w.iter().all(|p| p[2] == 0.5));
                    assert!((face_normal(w)[2] - 1.0).abs() < 1e-12);
                    assert_eq!(out.face_materials[i], Some(0));
                }
                FaceOrigin::Split { .. } => assert!(w.iter().all(|p| p[2] <= 0.5)),
            }
        }
        // Parent positions are untouched and uncompacted.
        assert_eq!(&out.positions[..8], &m.positions[..]);
        assert_eq!(r.split_corners.len(), 12);
        for trace in &r.split_corners {
            assert!(matches!(
                r.faces[trace.face as usize],
                FaceOrigin::Split { .. }
            ));
            for w in trace.weights {
                assert!(w.iter().all(|&x| (0.0..=1.0).contains(&x)));
                assert!((w.iter().sum::<f64>() - 1.0).abs() < 1e-15);
            }
        }
    }

    #[test]
    fn split_corners_are_interpolated_and_distant_attributes_are_bit_equal() {
        let mut m = cube();
        let corners = m.triangles.len() * 3;
        m.corner_uv0 = Some((0..corners).map(|i| [i as f64, 0.5 * i as f64]).collect());
        m.corner_colours = Some(
            (0..corners)
                .map(|i| [i as f64 / 40.0, 0.0, 1.0, 1.0])
                .collect(),
        );
        m.corner_normals = Some(
            (0..corners)
                .map(|i| unit([1.0, i as f64, 2.0]).unwrap())
                .collect(),
        );
        m.face_materials = (0..m.triangles.len()).map(|f| Some(f as u32 % 2)).collect();
        let mut p = params(0.25, KeepSide::Negative, Closure::Cap);
        p.style.colour = Some([0.2, 0.3, 0.4, 1.0]);
        let limits = EditLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let r = cut_mesh(&m, &IDENTITY, 2, &p, &mut work).unwrap();
        let out = &r.mesh;
        let (uv, col, nor) = (
            out.corner_uv0.as_ref().unwrap(),
            out.corner_colours.as_ref().unwrap(),
            out.corner_normals.as_ref().unwrap(),
        );
        let (puv, pcol) = (
            m.corner_uv0.as_ref().unwrap(),
            m.corner_colours.as_ref().unwrap(),
        );
        for (i, origin) in r.faces.iter().enumerate() {
            match origin {
                FaceOrigin::Unchanged { parent } => {
                    let (o, s) = (3 * i, 3 * *parent as usize);
                    assert_eq!(&uv[o..o + 3], &puv[s..s + 3]);
                    assert_eq!(&col[o..o + 3], &pcol[s..s + 3]);
                    assert_eq!(
                        &nor[o..o + 3],
                        &m.corner_normals.as_ref().unwrap()[s..s + 3]
                    );
                    assert_eq!(out.face_materials[i], m.face_materials[*parent as usize]);
                }
                FaceOrigin::Generated { .. } => {
                    assert_eq!(&col[3 * i..3 * i + 3], &[[0.2, 0.3, 0.4, 1.0]; 3]);
                    assert_eq!(&uv[3 * i..3 * i + 3], &[[0.0, 0.0]; 3]);
                }
                FaceOrigin::Split { .. } => {}
            }
        }
        for trace in &r.split_corners {
            let face = trace.face as usize;
            let FaceOrigin::Split { parent } = r.faces[face] else {
                panic!()
            };
            let s = 3 * parent as usize;
            for (k, w) in trace.weights.iter().enumerate() {
                let expect: [f64; 2] =
                    std::array::from_fn(|c| (0..3).map(|j| w[j] * puv[s + j][c]).sum());
                let got = uv[3 * face + k];
                assert!((got[0] - expect[0]).abs() < 1e-12 && (got[1] - expect[1]).abs() < 1e-12);
                let n = nor[3 * face + k];
                assert!((dot(n, n) - 1.0).abs() < 1e-12);
            }
        }
        assert!(r.report.interpolated_corners > 0);
        assert!(out.positions[8..].iter().all(|p| p[2] == 0.25));
    }

    #[test]
    fn soup_seams_share_exact_cut_vertices_and_close() {
        let m = soup(&cube());
        let r = run(
            &m,
            &IDENTITY,
            &params(0.5, KeepSide::Negative, Closure::Cap),
        )
        .unwrap();
        assert_eq!(r.report.new_cut_vertices, 8); // not 16: seams share by exact position
        assert!(closed_oriented(&r.mesh));
        assert!((volume(&r.mesh, &IDENTITY) - 0.5).abs() < 1e-12);
    }

    #[test]
    fn world_plane_applies_to_the_placed_instance_once() {
        let mut t = IDENTITY;
        for k in 0..3 {
            t[k][k] = 2.0;
        }
        t[0][3] = 10.0;
        t[1][3] = 20.0;
        t[2][3] = 30.0;
        let r = run(&cube(), &t, &params(31.0, KeepSide::Negative, Closure::Cap)).unwrap();
        assert!((volume(&r.mesh, &t) - 4.0).abs() < 1e-9);
        assert!(closed_oriented(&r.mesh));
        // Cut vertices are mesh-local: the world plane z = 31 is local z = 0.5.
        assert!(r.mesh.positions[8..].iter().all(|p| p[2] == 0.5));
    }

    #[test]
    fn plinth_extends_the_section_with_an_offset_footprint() {
        let closure = Closure::Plinth {
            height_mm: 0.3,
            footprint_offset_mm: 0.1,
        };
        let r = run(
            &cube(),
            &IDENTITY,
            &params(0.5, KeepSide::Positive, closure),
        )
        .unwrap();
        let out = &r.mesh;
        // Kept upper half (0.5) + frustum from 1x1 at z=0.5 to 1.2x1.2 at z=0.2:
        // h/3 (A1 + A2 + sqrt(A1 A2)) = 0.1 (1 + 1.44 + 1.2) = 0.364.
        assert!((volume(out, &IDENTITY) - 0.864).abs() < 1e-9);
        assert!(closed_oriented(out));
        let rep = &r.report;
        assert_eq!(
            (rep.wall_faces, rep.bottom_faces, rep.plinth_vertices),
            (16, 6, 8)
        );
        let mut bottom_area = 0.0;
        for (i, origin) in r.faces.iter().enumerate() {
            let w = world(out, &IDENTITY, i);
            if let FaceOrigin::Generated {
                role: GeneratedRole::Bottom,
                ..
            } = origin
            {
                assert!(w.iter().all(|p| (p[2] - 0.2).abs() < 1e-12));
                assert!((face_normal(w)[2] + 1.0).abs() < 1e-12);
                let c = cross(sub(w[1], w[0]), sub(w[2], w[0]));
                bottom_area += dot(c, c).sqrt() / 2.0;
            }
        }
        assert!((bottom_area - 1.44).abs() < 1e-9);
        let lo = out.positions.iter().fold(f64::INFINITY, |m, p| m.min(p[0]));
        assert!((lo + 0.1).abs() < 1e-12);
    }

    /// Mirror x about x = 0.5: the placed cube fills the same world box, but every world
    /// corner order is reversed (world signed volume -1, local +1).
    fn mirror_x() -> Matrix4 {
        let mut t = IDENTITY;
        t[0][0] = -1.0;
        t[0][3] = 1.0;
        t
    }
    /// Unit normal of face `f` from its mesh-local corner order.
    fn local_order_normal(m: &Mesh, f: usize) -> [f64; 3] {
        face_normal(world(m, &IDENTITY, f))
    }

    #[test]
    fn mirrored_placement_caps_and_keeps_the_source_orientation() {
        let t = mirror_x();
        let mut m = cube();
        let normals: Vec<[f64; 3]> = (0..m.triangles.len())
            .flat_map(|f| [local_order_normal(&m, f); 3])
            .collect();
        m.corner_normals = Some(normals);
        assert!((volume(&m, &t) + 1.0).abs() < 1e-12);
        assert!((volume(&m, &IDENTITY) - 1.0).abs() < 1e-12);
        let r = run(&m, &t, &params(0.5, KeepSide::Negative, Closure::Cap)).unwrap();
        let out = &r.mesh;
        assert!(r.report.world_winding_reversed);
        assert!(closed_oriented(out));
        // The source's signed orientation, halved: never rewound to look outward in world.
        assert!((volume(out, &t) + 0.5).abs() < 1e-12);
        assert!((volume(out, &IDENTITY) - 0.5).abs() < 1e-12);
        assert_eq!(r.report.cap_faces, 6);
        assert!((r.report.loops[0].area_mm2 - 1.0).abs() < 1e-12);
        let nor = out.corner_normals.as_ref().unwrap();
        for (i, origin) in r.faces.iter().enumerate() {
            match origin {
                FaceOrigin::Unchanged { parent } => {
                    assert_eq!(out.triangles[i], m.triangles[*parent as usize]);
                }
                FaceOrigin::Generated { role, .. } => {
                    assert_eq!(*role, GeneratedRole::Cap);
                    let w = world(out, &t, i);
                    assert!(w.iter().all(|p| p[2] == 0.5));
                    // World corner order faces inward (-z), like every kept row ...
                    assert!((face_normal(w)[2] + 1.0).abs() < 1e-12);
                    // ... and the local attribute is the local outward normal (+z).
                    for k in 0..3 {
                        let n = nor[3 * i + k];
                        assert!(n[0].abs() < 1e-12 && n[1].abs() < 1e-12);
                        assert!((n[2] - 1.0).abs() < 1e-12);
                    }
                }
                FaceOrigin::Split { .. } => {}
            }
            // Every output normal attribute agrees with its face's local corner order.
            let order = local_order_normal(out, i);
            assert!((0..3).all(|k| dot(nor[3 * i + k], order) > 0.0));
        }
    }

    #[test]
    fn mirrored_placement_plinth_offsets_outward_and_keeps_the_source_orientation() {
        let t = mirror_x();
        let closure = Closure::Plinth {
            height_mm: 0.3,
            footprint_offset_mm: 0.1,
        };
        let r = run(&cube(), &t, &params(0.5, KeepSide::Positive, closure)).unwrap();
        let out = &r.mesh;
        assert!(r.report.world_winding_reversed);
        assert!(closed_oriented(out));
        // The same literal solid as the unmirrored plinth (0.5 + 0.364), in the source's sign.
        assert!((volume(out, &t) + 0.864).abs() < 1e-9);
        assert!((volume(out, &IDENTITY) - 0.864).abs() < 1e-9);
        assert_eq!((r.report.wall_faces, r.report.bottom_faces), (16, 6));
        let mut bottom_area = 0.0;
        for (i, origin) in r.faces.iter().enumerate() {
            if let FaceOrigin::Generated {
                role: GeneratedRole::Bottom,
                ..
            } = origin
            {
                let w = world(out, &t, i);
                assert!(w.iter().all(|p| (p[2] - 0.2).abs() < 1e-12));
                // Inward world corner order (+z at the bottom), like the kept rows.
                assert!((face_normal(w)[2] - 1.0).abs() < 1e-12);
                let c = cross(sub(w[1], w[0]), sub(w[2], w[0]));
                bottom_area += dot(c, c).sqrt() / 2.0;
            }
        }
        // Offset outward (1.2 x 1.2), not inward (0.8 x 0.8), in world.
        assert!((bottom_area - 1.44).abs() < 1e-9);
        let (lo, hi) = out
            .positions
            .iter()
            .map(|p| t[0][0] * p[0] + t[0][3])
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| {
                (a.min(x), b.max(x))
            });
        assert!((lo + 0.1).abs() < 1e-12 && (hi - 1.1).abs() < 1e-12);
    }

    #[test]
    fn existing_opening_is_never_filled() {
        let mut m = cube();
        m.triangles.retain(|t| *t != [1, 3, 5] && *t != [3, 7, 5]); // open +x side
        m.face_materials.truncate(10);
        let e = run(
            &m,
            &IDENTITY,
            &params(0.5, KeepSide::Negative, Closure::Cap),
        )
        .unwrap_err();
        assert_eq!(e.code, "edit_cut_refused");
        let open = run(
            &m,
            &IDENTITY,
            &params(0.5, KeepSide::Negative, Closure::Open),
        )
        .unwrap();
        assert_eq!(
            count(&open, |f| matches!(f, FaceOrigin::Generated { .. })),
            0
        );
    }

    /// Square tube: outer [0,3]^2, hole [1,2]^2, z in [0,1]; closed and outward.
    fn tube() -> Mesh {
        let outer = [[0.0, 0.0], [3.0, 0.0], [3.0, 3.0], [0.0, 3.0]];
        let inner = [[1.0, 1.0], [2.0, 1.0], [2.0, 2.0], [1.0, 2.0]];
        let mut p = Vec::new();
        for z in [0.0, 1.0] {
            for q in outer.iter().chain(&inner) {
                p.push([q[0], q[1], z]);
            }
        }
        let (o, i) = (
            |k: usize, z: usize| (z * 8 + k % 4) as u32,
            |k: usize, z: usize| (z * 8 + 4 + k % 4) as u32,
        );
        let mut t = Vec::new();
        for k in 0..4 {
            t.push([o(k, 1), o(k + 1, 1), i(k + 1, 1)]);
            t.push([o(k, 1), i(k + 1, 1), i(k, 1)]);
            t.push([o(k, 0), i(k + 1, 0), o(k + 1, 0)]);
            t.push([o(k, 0), i(k, 0), i(k + 1, 0)]);
            t.push([o(k, 0), o(k + 1, 0), o(k + 1, 1)]);
            t.push([o(k, 0), o(k + 1, 1), o(k, 1)]);
            t.push([i(k + 1, 0), i(k, 0), i(k, 1)]);
            t.push([i(k + 1, 0), i(k, 1), i(k + 1, 1)]);
        }
        mesh(p, t)
    }

    #[test]
    fn annular_section_is_refused_as_nested() {
        let m = tube();
        assert!(closed_oriented(&m));
        assert!((volume(&m, &IDENTITY) - 8.0).abs() < 1e-12);
        let e = run(
            &m,
            &IDENTITY,
            &params(0.5, KeepSide::Negative, Closure::Cap),
        )
        .unwrap_err();
        assert_eq!(e.code, "edit_cut_refused");
    }

    #[test]
    fn two_islands_cap_but_a_plinth_needs_one_loop() {
        let (mut p, mut t) = (Vec::new(), Vec::new());
        add_box(&mut p, &mut t, [0.0; 3], [1.0; 3]);
        add_box(&mut p, &mut t, [3.0, 0.0, 0.0], [4.0, 1.0, 1.0]);
        let m = mesh(p, t);
        let r = run(
            &m,
            &IDENTITY,
            &params(0.5, KeepSide::Negative, Closure::Cap),
        )
        .unwrap();
        assert_eq!(r.report.loops.len(), 2);
        assert!((volume(&r.mesh, &IDENTITY) - 1.0).abs() < 1e-12);
        assert!(closed_oriented(&r.mesh));
        let closure = Closure::Plinth {
            height_mm: 0.2,
            footprint_offset_mm: 0.0,
        };
        assert_eq!(
            run(&m, &IDENTITY, &params(0.5, KeepSide::Negative, closure))
                .unwrap_err()
                .code,
            "edit_cut_refused"
        );
    }

    #[test]
    fn sections_touching_at_a_vertex_are_refused() {
        // Two cubes sharing only the vertical edge x = y = 1 (distinct vertex indices).
        let (mut p, mut t) = (Vec::new(), Vec::new());
        add_box(&mut p, &mut t, [0.0; 3], [1.0; 3]);
        add_box(&mut p, &mut t, [1.0, 1.0, 0.0], [2.0, 2.0, 1.0]);
        let e = run(
            &mesh(p, t),
            &IDENTITY,
            &params(0.5, KeepSide::Negative, Closure::Cap),
        )
        .unwrap_err();
        assert_eq!(e.code, "edit_cut_refused");
    }

    #[test]
    fn coplanar_empty_and_total_cuts_are_refused() {
        let m = cube();
        let coplanar = run(
            &m,
            &IDENTITY,
            &params(0.0, KeepSide::Positive, Closure::Cap),
        );
        assert_eq!(coplanar.unwrap_err().code, "edit_cut_refused");
        let nothing = run(
            &m,
            &IDENTITY,
            &params(2.0, KeepSide::Negative, Closure::Cap),
        );
        assert_eq!(nothing.unwrap_err().code, "edit_no_change");
        let everything = run(
            &m,
            &IDENTITY,
            &params(-1.0, KeepSide::Negative, Closure::Cap),
        );
        assert_eq!(everything.unwrap_err().code, "edit_cut_refused");
    }

    #[test]
    fn collapsing_or_unbounded_footprints_are_refused() {
        let inward = Closure::Plinth {
            height_mm: 0.3,
            footprint_offset_mm: -0.6,
        };
        let e = run(&cube(), &IDENTITY, &params(0.5, KeepSide::Positive, inward)).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("closure.footprint_offset_mm"));
        let mut tight = params(
            0.5,
            KeepSide::Positive,
            Closure::Plinth {
                height_mm: 0.3,
                footprint_offset_mm: 0.1,
            },
        );
        tight.max_miter_ratio = 1.0; // square corners need sqrt(2)
        let e = run(&cube(), &IDENTITY, &tight).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("closure.footprint_offset_mm"));
    }

    #[test]
    fn inward_square_offset_refuses_the_reemerged_loop_and_keeps_a_valid_shrink() {
        let closure = |offset| Closure::Plinth {
            height_mm: 0.3,
            footprint_offset_mm: offset,
        };
        // A unit square collapses at -0.5 mm. Beyond it, the corner miters
        // form another positive-area square, but every corresponding edge has
        // crossed through zero length and the side walls fold through the part.
        for offset in [-0.5, -0.6] {
            let error = run(
                &cube(),
                &IDENTITY,
                &params(0.5, KeepSide::Positive, closure(offset)),
            )
            .unwrap_err();
            assert_eq!(error.field.as_deref(), Some("closure.footprint_offset_mm"));
        }

        // At -0.4 mm the bottom is the original [0,1]^2 square shrunk to
        // [0.4,0.6]^2. Its 0.04 mm² bottom and 0.3 mm high frustum add
        // 0.3/3 * (1 + 0.04 + sqrt(0.04)) = 0.124 mm³ to the retained half-cube.
        let result = run(
            &cube(),
            &IDENTITY,
            &params(0.5, KeepSide::Positive, closure(-0.4)),
        )
        .unwrap();
        assert!(closed_oriented(&result.mesh));
        assert!((volume(&result.mesh, &IDENTITY) - 0.624).abs() < 1e-9);
        let bottom_area = result
            .faces
            .iter()
            .enumerate()
            .filter(|(_, origin)| {
                matches!(
                    origin,
                    FaceOrigin::Generated {
                        role: GeneratedRole::Bottom,
                        ..
                    }
                )
            })
            .map(|(i, _)| {
                let [a, b, c] = world(&result.mesh, &IDENTITY, i);
                dot(cross(sub(b, a), sub(c, a)), [0.0, 0.0, -1.0]) / 2.0
            })
            .sum::<f64>();
        assert!((bottom_area - 0.04).abs() < 1e-9);
    }

    #[test]
    fn footprint_edge_check_preserves_valid_concave_offsets() {
        // An L with one reentrant corner. Both analytically offset outlines
        // keep every source edge forward and remain simple CCW polygons.
        let section = [
            [0.0, 0.0],
            [3.0, 0.0],
            [3.0, 1.0],
            [1.0, 1.0],
            [1.0, 3.0],
            [0.0, 3.0],
        ];
        let inset = [
            [0.1, 0.1],
            [2.9, 0.1],
            [2.9, 0.9],
            [0.9, 0.9],
            [0.9, 2.9],
            [0.1, 2.9],
        ];
        let outset = [
            [-0.1, -0.1],
            [3.1, -0.1],
            [3.1, 1.1],
            [1.1, 1.1],
            [1.1, 3.1],
            [-0.1, 3.1],
        ];
        let limits = EditLimits::default();
        let mut work = Work::new(&limits).unwrap();
        for footprint in [&inset[..], &outset[..]] {
            check_footprint_edges(&section, footprint, &mut work).unwrap();
            check_loops(&[footprint.to_vec()], &mut work).unwrap();
        }
    }

    #[test]
    fn invalid_inputs_budgets_and_cancellation_refuse() {
        let m = cube();
        let mut p = params(0.5, KeepSide::Negative, Closure::Cap);
        p.plane.normal = [0.0; 3];
        assert_eq!(run(&m, &IDENTITY, &p).unwrap_err().code, "edit_invalid");
        let mut p = params(0.5, KeepSide::Negative, Closure::Cap);
        p.style.material = Some(1); // only one material exists
        assert_eq!(
            run(&m, &IDENTITY, &p).unwrap_err().field.as_deref(),
            Some("style.material")
        );
        let mut coloured = m.clone();
        coloured.corner_colours = Some(vec![[1.0; 4]; 36]);
        let p = params(0.5, KeepSide::Negative, Closure::Cap);
        assert_eq!(
            run(&coloured, &IDENTITY, &p).unwrap_err().field.as_deref(),
            Some("style.colour")
        );
        let mut singular = IDENTITY;
        singular[2][2] = 0.0;
        assert_eq!(
            run(&m, &singular, &p).unwrap_err().field.as_deref(),
            Some("transform")
        );
        let mut few = params(0.5, KeepSide::Negative, Closure::Cap);
        few.max_loop_vertices = 4; // the section has 8
        assert_eq!(
            run(&m, &IDENTITY, &few).unwrap_err().field.as_deref(),
            Some("max_loop_vertices")
        );

        let small = EditLimits {
            max_bytes: 256,
            ..EditLimits::default()
        };
        let mut work = Work::new(&small).unwrap();
        assert_eq!(
            cut_mesh(&m, &IDENTITY, 1, &p, &mut work).unwrap_err().code,
            "edit_budget_exceeded"
        );
        let flag = Arc::new(AtomicBool::new(false));
        let cancel = EditLimits {
            cancellation: Some(flag.clone()),
            ..EditLimits::default()
        };
        let mut work = Work::new(&cancel).unwrap();
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            cut_mesh(&m, &IDENTITY, 1, &p, &mut work)
                .unwrap_err()
                .exit_code,
            130
        );
    }

    #[test]
    fn transient_work_is_released_and_only_the_result_stays_charged() {
        let limits = EditLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let r = cut_mesh(
            &cube(),
            &IDENTITY,
            1,
            &params(0.5, KeepSide::Negative, Closure::Cap),
            &mut work,
        )
        .unwrap();
        let out = &r.mesh;
        let retained = (out.positions.capacity() * size_of::<[f64; 3]>()
            + out.triangles.capacity() * size_of::<[u32; 3]>()
            + out.face_materials.capacity() * size_of::<Option<u32>>()
            + r.faces.capacity() * size_of::<FaceOrigin>()
            + r.split_corners.capacity() * size_of::<SplitCornerTrace>()
            + r.report.loops.capacity() * size_of::<LoopReport>()) as u64;
        assert_eq!(r.report.loops.len(), 1);
        assert_eq!(work.resident_bytes(), retained);
        assert!(work.peak_bytes() > retained);
    }

    // ------------------------------------------------ cap triangulation quality (FM06 r103)

    /// The replaced first-valid ear order, kept verbatim only as the regression baseline.
    fn first_valid_ears(p: &[[f64; 2]]) -> Vec<[usize; 3]> {
        let mut left: Vec<usize> = (0..p.len()).collect();
        let mut out = Vec::new();
        let mut at = 0;
        while left.len() > 3 {
            let m = left.len();
            let mut clipped = false;
            for s in 0..m {
                let k = (at + s) % m;
                let (a, b, c) = (left[(k + m - 1) % m], left[k], left[(k + 1) % m]);
                if orient(p[a], p[b], p[c]) <= 0.0 {
                    continue;
                }
                let blocked = left.iter().any(|&j| {
                    j != a
                        && j != b
                        && j != c
                        && orient(p[a], p[b], p[j]) >= 0.0
                        && orient(p[b], p[c], p[j]) >= 0.0
                        && orient(p[c], p[a], p[j]) >= 0.0
                });
                if blocked {
                    continue;
                }
                out.push([a, b, c]);
                left.remove(k);
                at = k % left.len();
                clipped = true;
                break;
            }
            assert!(clipped, "baseline ear clipping stuck");
        }
        out.push([left[0], left[1], left[2]]);
        out
    }

    fn quality_ears(p: &[[f64; 2]]) -> Vec<[usize; 3]> {
        let mut work = Work::new(&EditLimits::default()).unwrap();
        let mut charged = 0;
        let out = triangulate(p, &mut work, &mut charged).unwrap();
        assert_eq!(work.resident_bytes(), charged); // every transient admitted and counted
        out
    }

    /// Triangulation invariants: n - 2 positive triangles over the loop's own vertices,
    /// every vertex used, and total area equal to the loop's.
    fn assert_tiles(p: &[[f64; 2]], tris: &[[usize; 3]]) {
        assert_eq!(tris.len(), p.len() - 2);
        let mut used = vec![false; p.len()];
        let mut total = 0.0;
        for t in tris {
            assert!(orient(p[t[0]], p[t[1]], p[t[2]]) > 0.0, "{t:?}");
            t.iter().for_each(|&i| used[i] = true);
            total += orient(p[t[0]], p[t[1]], p[t[2]]) / 2.0;
        }
        assert!(used.iter().all(|&u| u));
        assert!(
            (total - area(p)).abs() <= 1e-9 * area(p).abs().max(1.0),
            "{total} vs {}",
            area(p)
        );
    }

    /// The checked STL export's gate (adapters/export/codec.rs): the float32-encoded
    /// triangle must keep a nonzero normal pointing the same way as the native one.
    fn export_reverses(t: [[f64; 3]; 3]) -> bool {
        let normal = |t: [[f64; 3]; 3]| cross(sub(t[1], t[0]), sub(t[2], t[0]));
        let encoded = t.map(|p| p.map(|v| v as f32 as f64));
        let (a, b) = (normal(t), normal(encoded));
        let (la, lb) = (dot(a, a).sqrt(), dot(b, b).sqrt());
        !(la > 0.0 && lb > 0.0 && dot(a, b) / (la * lb) > 0.0)
    }

    #[test]
    fn quality_order_avoids_a_nearly_collinear_sliver() {
        // Square-ish pentagon whose top vertex lies 1e-7 mm above the chord of its
        // neighbours. First-valid clipping leaves that chord's sliver as the last ear.
        let p = [
            [0.0, 0.0],
            [2.0, 0.0],
            [2.0, 1.0],
            [1.0, 1.0 + 1e-7],
            [0.0, 1.0],
        ];
        let shape = |p: &[[f64; 2]], t: &[usize; 3]| ear_shape(p[t[0]], p[t[1]], p[t[2]]);
        let old = first_valid_ears(&p);
        assert_tiles(&p, &old);
        assert!(old.iter().any(|t| shape(&p, t) < 1e-6), "{old:?}");
        let new = quality_ears(&p);
        assert_tiles(&p, &new);
        assert!(new.iter().all(|t| shape(&p, t) > 0.1), "{new:?}");
        assert_eq!(new, quality_ears(&p)); // deterministic
    }

    #[test]
    fn quality_order_keeps_collinear_vertices_in_a_concave_comb() {
        // Exactly collinear boundary vertices stay vertices; the reflex teeth still tile.
        let p = [
            [0.0, 0.0],
            [1.0, 0.0],
            [2.0, 0.0],
            [3.0, 0.0],
            [3.0, 3.0],
            [2.5, 1.0],
            [2.0, 3.0],
            [1.5, 1.0],
            [1.0, 3.0],
            [0.5, 1.0],
            [0.0, 3.0],
        ];
        assert_tiles(&p, &quality_ears(&p));
    }

    // Independently generated near-collinear triangle: f64 orientation reverses after f32 rounding.
    #[test]
    fn synthetic_cap_sliver_reverses_under_float32_export() {
        let triangle = [
            [6.672932450297271, 25.231902498789076, 3.0],
            [5.079846716191222, 25.13646025022336, 3.0],
            [4.7674228955801885, 25.117741780525865, 3.0],
        ];
        assert!(export_reverses(triangle));
    }

    #[cfg(threedp_private_regressions)]
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/src/modeller/operations/cap-regressions.rs"));

}
