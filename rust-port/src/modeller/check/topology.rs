//! Exact query topology over triangle soups.
//!
//! Positions that are exactly equal (with -0.0 == +0.0) share one query identity.
//! No tolerance weld is applied and stored mesh data is never modified. Faces whose
//! corners share an identity are reported and excluded from edge and shell topology.
use super::{Budget, Section, Stop, apply, finding};
use crate::modeller::mesh::{IDENTITY, Matrix4, ModelAsset};
use crate::modeller::spatial::FaceRef;
use robust::{Coord, orient2d};
use std::collections::HashMap;

pub(super) const NONE: u32 = u32::MAX;

/// One analysis unit: a single object in mesh-local coordinates, or all objects in
/// world coordinates.
pub(super) struct Unit {
    pub object: Option<usize>,
    pub to_world: Matrix4,
    /// Raw determinant of the unit's linear map, for volume magnitude only; it may
    /// underflow or overflow. Orientation uses `det_sign`.
    pub det: f64,
    /// +1 / -1, or 0 when the transform is singular or its sign is unresolved.
    pub det_sign: f64,
    pub faces: Vec<FaceRef>,
    pub corners: Vec<[u32; 3]>,
    /// One position per exact identity, in unit coordinates.
    pub points: Vec<[f64; 3]>,
}

impl Unit {
    pub(super) fn world(&self, p: [f64; 3]) -> [f64; 3] {
        apply(&self.to_world, p)
    }

    pub(super) fn corner_points(&self, face: usize) -> [[f64; 3]; 3] {
        self.corners[face].map(|v| self.points[v as usize])
    }

    pub(super) fn centroid_mm(&self, face: usize) -> [f64; 3] {
        let [a, b, c] = self.corner_points(face);
        self.world(std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0))
    }

    pub(super) fn midpoint_mm(&self, u: u32, v: u32) -> [f64; 3] {
        let (a, b) = (self.points[u as usize], self.points[v as usize]);
        self.world(std::array::from_fn(|k| 0.5 * (a[k] + b[k])))
    }
}

fn identity_key(p: [f64; 3]) -> [u64; 3] {
    // Adding +0.0 maps -0.0 to +0.0, so signed zero cannot invent a crack.
    p.map(|v| (v + 0.0).to_bits())
}

pub(super) fn linear_det(m: &Matrix4) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

/// Smallest nonzero coordinate exponent, after exact rescaling so the largest lies in
/// [1, 2), for which the robust predicates stay exact. Nonzero coordinates at or above
/// 2^-400 keep coordinate differences and their error tails at or above 2^-452, so
/// orient2d's degree-2 products and tails stay above 2^-1022. orient3d's degree-3
/// terms need 2^-250 (differences at or above 2^-302, products above 2^-960).
pub(super) const ORIENT2D_MIN_EXPONENT: i32 = -400;
pub(super) const ORIENT3D_MIN_EXPONENT: i32 = -250;

fn pow2(k: i32) -> f64 {
    debug_assert!((-1022..=1023).contains(&k));
    f64::from_bits(((k + 1023) as u64) << 52)
}

/// Multiply by 2^k in normal-range steps. Exact whenever the result is representable
/// without underflow or overflow; intermediate values move monotonically to the result.
pub(super) fn mul_pow2(mut x: f64, mut k: i32) -> f64 {
    while k > 1000 {
        x *= pow2(1000);
        k -= 1000;
    }
    while k < -1000 {
        x *= pow2(-1000);
        k += 1000;
    }
    x * pow2(k)
}

/// The exponent e with 2^e <= |m| < 2^(e+1), for finite nonzero m (subnormals included).
pub(super) fn exponent(m: f64) -> i32 {
    let bits = m.abs().to_bits();
    let raw = ((bits >> 52) & 0x7ff) as i32;
    if raw == 0 {
        let mantissa = bits & ((1_u64 << 52) - 1);
        -1074 + (63 - mantissa.leading_zeros() as i32)
    } else {
        raw - 1023
    }
}

/// Rescale points by one exact power of two so the largest coordinate lies in [1, 2),
/// provided no coordinate loses bits and every nonzero coordinate stays at or above
/// 2^min_exponent. `None` means the predicate domain cannot be guaranteed: callers must
/// report the case as unresolved, never as a geometric verdict.
pub(super) fn scaled_exact<const N: usize>(
    points: [[f64; 3]; N],
    min_exponent: i32,
) -> Option<[[f64; 3]; N]> {
    let mut max = 0.0_f64;
    for p in &points {
        for &v in p {
            if !v.is_finite() {
                return None;
            }
            max = max.max(v.abs());
        }
    }
    if max == 0.0 {
        return Some(points);
    }
    let k = -exponent(max);
    let floor = pow2(min_exponent);
    let mut out = points;
    for p in out.iter_mut() {
        for v in p.iter_mut() {
            let scaled = mul_pow2(*v, k);
            if mul_pow2(scaled, -k) != *v || (scaled != 0.0 && scaled.abs() < floor) {
                return None;
            }
            *v = scaled;
        }
    }
    Some(out)
}

/// Sign (+1, -1) of the linear part's determinant, or 0 when it is singular or cannot
/// be resolved. The matrix is rescaled first, so a tiny or huge but well-conditioned
/// transform keeps its sign even when the raw determinant underflows or overflows.
pub(super) fn det_sign(m: &Matrix4) -> f64 {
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
    let k = -exponent(max);
    let a: [[f64; 3]; 3] = std::array::from_fn(|r| std::array::from_fn(|c| mul_pow2(m[r][c], k)));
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
    if !det.is_finite() || det.abs() <= 8.0 * f64::EPSILON * bound + 64.0 * f64::MIN_POSITIVE {
        0.0
    } else {
        det.signum()
    }
}

pub(super) fn build_unit(
    asset: &ModelAsset,
    objects: &[usize],
    world: bool,
    budget: &mut Budget,
) -> Result<Unit, Stop> {
    let total: usize = objects
        .iter()
        .map(|&o| asset.meshes[asset.objects[o].mesh].triangles.len())
        .sum();
    let mut faces = Vec::with_capacity(total);
    let mut corners = Vec::with_capacity(total);
    let mut points: Vec<[f64; 3]> = Vec::new();
    let mut ids: HashMap<[u64; 3], u32> = HashMap::with_capacity(total);
    for &oi in objects {
        let object = &asset.objects[oi];
        let mesh = &asset.meshes[object.mesh];
        for (fi, triangle) in mesh.triangles.iter().enumerate() {
            budget.poll()?;
            budget.topology(1)?;
            let mut corner = [0_u32; 3];
            for (slot, &index) in triangle.iter().enumerate() {
                let local = mesh.positions[index as usize];
                let p = if world {
                    apply(&object.transform, local)
                } else {
                    local
                };
                let next = points.len() as u32;
                let id = *ids.entry(identity_key(p)).or_insert(next);
                if id == next {
                    points.push(p);
                }
                corner[slot] = id;
            }
            faces.push(FaceRef {
                object: oi,
                mesh: object.mesh,
                face: fi,
            });
            corners.push(corner);
        }
    }
    let (object, to_world, det, sign) = if world {
        (None, IDENTITY, 1.0, 1.0)
    } else {
        let transform = asset.objects[objects[0]].transform;
        (
            Some(objects[0]),
            transform,
            linear_det(&transform),
            det_sign(&transform),
        )
    };
    Ok(Unit {
        object,
        to_world,
        det,
        det_sign: sign,
        faces,
        corners,
        points,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FaceClass {
    Proper,
    /// Three distinct but exactly collinear positions.
    ZeroArea,
    /// Two corners share an exact position identity.
    RepeatedVertex,
    /// Coordinates outside the exact predicate domain (see `scaled_exact`); the face
    /// keeps its edge topology but its area is not decided.
    Unresolved,
}

fn classify(unit: &Unit, face: usize) -> FaceClass {
    let [i, j, k] = unit.corners[face];
    if i == j || j == k || i == k {
        return FaceClass::RepeatedVertex;
    }
    let Some([a, b, c]) = scaled_exact(unit.corner_points(face), ORIENT2D_MIN_EXPONENT) else {
        return FaceClass::Unresolved;
    };
    // Exactly collinear in 3D iff every axis-plane projection has zero orientation.
    let flat = |x: usize, y: usize| {
        orient2d(
            Coord { x: a[x], y: a[y] },
            Coord { x: b[x], y: b[y] },
            Coord { x: c[x], y: c[y] },
        ) == 0.0
    };
    if flat(0, 1) && flat(1, 2) && flat(2, 0) {
        FaceClass::ZeroArea
    } else {
        FaceClass::Proper
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ComponentFlags {
    pub boundary: bool,
    pub nonmanifold_edge: bool,
    pub incoherent: bool,
    pub nonmanifold_vertex: bool,
}

impl ComponentFlags {
    /// Closed, edge- and vertex-manifold and coherently wound.
    pub(super) fn closed_manifold(&self) -> bool {
        !(self.boundary || self.nonmanifold_edge || self.incoherent || self.nonmanifold_vertex)
    }
}

pub(super) struct Topology {
    component_offsets: Vec<usize>,
    component_faces: Vec<u32>,
    pub flags: Vec<ComponentFlags>,
    pub edges: u64,
    pub excluded: u64,
}

impl Topology {
    pub(super) fn components(&self) -> usize {
        self.flags.len()
    }

    /// Faces of one edge-connected component, in ascending face order.
    pub(super) fn component(&self, c: usize) -> &[u32] {
        &self.component_faces[self.component_offsets[c]..self.component_offsets[c + 1]]
    }
}

/// The six topology sections filled by `analyse`, all measured in faces.
pub(super) struct Sections {
    pub degenerate: Section,
    pub duplicate: Section,
    pub boundary: Section,
    pub edges: Section,
    pub vertices: Section,
    pub winding: Section,
}

#[derive(Clone, Copy)]
struct EdgeUse {
    a: u32,
    b: u32,
    face: u32,
    slot: u8,
    forward: bool,
}

#[derive(Clone, Copy)]
enum Flag {
    Boundary,
    NonmanifoldEdge,
    Incoherent,
}

fn uf_find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let up = parent[parent[x as usize] as usize];
        parent[x as usize] = up;
        x = up;
    }
    x
}

fn uf_union(parent: &mut [u32], a: u32, b: u32) {
    let (ra, rb) = (uf_find(parent, a), uf_find(parent, b));
    if ra != rb {
        parent[ra.max(rb) as usize] = ra.min(rb);
    }
}

/// Rotate a face so its smallest identity is first, preserving cyclic orientation.
fn cyclic(c: [u32; 3]) -> [u32; 3] {
    let m = (0..3).min_by_key(|&k| c[k]).unwrap_or(0);
    [c[m], c[(m + 1) % 3], c[(m + 2) % 3]]
}

pub(super) fn analyse(
    unit: &Unit,
    budget: &mut Budget,
    s: &mut Sections,
) -> Result<Topology, Stop> {
    let n = unit.faces.len();
    let faces = &unit.faces;

    let mut class = Vec::with_capacity(n);
    for face in 0..n {
        budget.poll()?;
        budget.topology(1)?;
        let kind = classify(unit, face);
        match kind {
            FaceClass::Proper => {}
            FaceClass::Unresolved => s.degenerate.inconclusive(|| {
                finding(
                    "unresolved_face_area",
                    vec![faces[face]],
                    Some(unit.centroid_mm(face)),
                    Some("coordinate exponents exceed the exact predicate domain".into()),
                )
            }),
            FaceClass::ZeroArea => s.degenerate.find(|| {
                finding(
                    "zero_area_face",
                    vec![faces[face]],
                    Some(unit.centroid_mm(face)),
                    Some("three distinct, exactly collinear positions".into()),
                )
            }),
            FaceClass::RepeatedVertex => s.degenerate.find(|| {
                finding(
                    "repeated_vertex_face",
                    vec![faces[face]],
                    Some(unit.centroid_mm(face)),
                    Some(
                        "corners share an exact position; excluded from edge and shell topology"
                            .into(),
                    ),
                )
            }),
        }
        class.push(kind);
    }
    let excluded = class
        .iter()
        .filter(|&&c| c == FaceClass::RepeatedVertex)
        .count() as u64;

    let mut uses = Vec::with_capacity(3 * n);
    for face in 0..n {
        budget.topology(1)?;
        if class[face] == FaceClass::RepeatedVertex {
            continue;
        }
        let c = unit.corners[face];
        for slot in 0..3 {
            let (u, v) = (c[slot], c[(slot + 1) % 3]);
            uses.push(EdgeUse {
                a: u.min(v),
                b: u.max(v),
                face: face as u32,
                slot: slot as u8,
                forward: u < v,
            });
        }
    }
    budget.check()?;
    uses.sort_unstable_by_key(|e| (e.a, e.b, e.face, e.slot));
    budget.check()?;

    let mut parent: Vec<u32> = (0..n as u32).collect();
    let mut neighbours = vec![[NONE; 3]; n];
    let mut events: Vec<(u32, Flag)> = Vec::new();
    let mut edges = 0_u64;
    let mut start = 0;
    while start < uses.len() {
        budget.poll()?;
        budget.topology(1)?;
        let mut end = start + 1;
        while end < uses.len() && (uses[end].a, uses[end].b) == (uses[start].a, uses[start].b) {
            budget.topology(1)?;
            end += 1;
        }
        let run = &uses[start..end];
        let (a, b) = (run[0].a, run[0].b);
        edges += 1;
        match run.len() {
            1 => {
                let e = run[0];
                events.push((e.face, Flag::Boundary));
                s.boundary.find(|| {
                    finding(
                        "boundary_edge",
                        vec![faces[e.face as usize]],
                        Some(unit.midpoint_mm(a, b)),
                        None,
                    )
                });
            }
            2 => {
                let (e, f) = (run[0], run[1]);
                uf_union(&mut parent, e.face, f.face);
                neighbours[e.face as usize][e.slot as usize] = f.face;
                neighbours[f.face as usize][f.slot as usize] = e.face;
                if e.forward == f.forward {
                    events.push((e.face, Flag::Incoherent));
                    events.push((f.face, Flag::Incoherent));
                    s.winding.find(|| {
                        finding(
                            "inconsistent_edge_winding",
                            vec![faces[e.face as usize], faces[f.face as usize]],
                            Some(unit.midpoint_mm(a, b)),
                            Some(
                                "both faces traverse this shared edge in the same direction".into(),
                            ),
                        )
                    });
                }
            }
            count => {
                for e in run {
                    uf_union(&mut parent, run[0].face, e.face);
                    events.push((e.face, Flag::NonmanifoldEdge));
                }
                s.edges.find(|| {
                    finding(
                        "nonmanifold_edge",
                        run.iter().take(8).map(|e| faces[e.face as usize]).collect(),
                        Some(unit.midpoint_mm(a, b)),
                        Some(format!("{count} face uses of one edge")),
                    )
                });
            }
        }
        start = end;
    }
    drop(uses);

    let mut keyed: Vec<([u32; 3], u32)> = (0..n)
        .filter(|&f| class[f] != FaceClass::RepeatedVertex)
        .map(|f| {
            let mut key = unit.corners[f];
            key.sort_unstable();
            (key, f as u32)
        })
        .collect();
    keyed.sort_unstable();
    let mut i = 0;
    while i < keyed.len() {
        budget.poll()?;
        budget.topology(1)?;
        let mut j = i + 1;
        while j < keyed.len() && keyed[j].0 == keyed[i].0 {
            budget.topology(1)?;
            j += 1;
        }
        let first = keyed[i].1 as usize;
        for &(_, other) in &keyed[i + 1..j] {
            budget.topology(1)?;
            let other = other as usize;
            let same = cyclic(unit.corners[first]) == cyclic(unit.corners[other]);
            let kind = if same {
                "duplicate_face"
            } else {
                "opposed_duplicate_face"
            };
            s.duplicate.find(|| {
                finding(
                    kind,
                    vec![faces[first], faces[other]],
                    Some(unit.centroid_mm(other)),
                    None,
                )
            });
        }
        i = j;
    }
    drop(keyed);

    let mut component_of = vec![NONE; n];
    let mut root_index = vec![NONE; n];
    let mut count = 0_u32;
    for f in 0..n {
        budget.topology(1)?;
        if class[f] == FaceClass::RepeatedVertex {
            continue;
        }
        let root = uf_find(&mut parent, f as u32) as usize;
        if root_index[root] == NONE {
            root_index[root] = count;
            count += 1;
        }
        component_of[f] = root_index[root];
    }
    drop(root_index);
    drop(parent);
    let mut component_offsets = vec![0_usize; count as usize + 1];
    for &c in &component_of {
        budget.topology(1)?;
        if c != NONE {
            component_offsets[c as usize + 1] += 1;
        }
    }
    for c in 0..count as usize {
        budget.topology(1)?;
        component_offsets[c + 1] += component_offsets[c];
    }
    let mut component_faces = vec![0_u32; component_offsets[count as usize]];
    let mut cursor = component_offsets.clone();
    for (f, &c) in component_of.iter().enumerate() {
        budget.topology(1)?;
        if c != NONE {
            component_faces[cursor[c as usize]] = f as u32;
            cursor[c as usize] += 1;
        }
    }
    drop(cursor);
    let mut flags = vec![ComponentFlags::default(); count as usize];
    for (face, flag) in events {
        budget.topology(1)?;
        let entry = &mut flags[component_of[face as usize] as usize];
        match flag {
            Flag::Boundary => entry.boundary = true,
            Flag::NonmanifoldEdge => entry.nonmanifold_edge = true,
            Flag::Incoherent => entry.incoherent = true,
        }
    }

    // Vertex manifoldness: the faces around a vertex must form one fan connected
    // through edges that have exactly two uses. Two fans meeting at a point (a bow-tie)
    // are non-manifold even when every edge is manifold.
    let vertex_count = unit.points.len();
    let mut offsets = vec![0_usize; vertex_count + 1];
    for f in 0..n {
        budget.topology(1)?;
        if class[f] != FaceClass::RepeatedVertex {
            for &v in &unit.corners[f] {
                offsets[v as usize + 1] += 1;
            }
        }
    }
    for v in 0..vertex_count {
        budget.topology(1)?;
        offsets[v + 1] += offsets[v];
    }
    let mut incident = vec![0_u32; offsets[vertex_count]];
    let mut cursor = offsets.clone();
    for f in 0..n {
        budget.topology(1)?;
        if class[f] != FaceClass::RepeatedVertex {
            for &v in &unit.corners[f] {
                incident[cursor[v as usize]] = f as u32;
                cursor[v as usize] += 1;
            }
        }
    }
    drop(cursor);
    let mut local: Vec<u32> = Vec::new();
    for v in 0..vertex_count {
        budget.poll()?;
        budget.topology(1)?;
        let list = &incident[offsets[v]..offsets[v + 1]];
        if list.len() < 2 {
            continue;
        }
        local.clear();
        local.extend(0..list.len() as u32);
        for (pos, &f) in list.iter().enumerate() {
            budget.topology(1)?;
            let c = unit.corners[f as usize];
            for slot in 0..3 {
                if c[slot] != v as u32 && c[(slot + 1) % 3] != v as u32 {
                    continue;
                }
                let g = neighbours[f as usize][slot];
                if g == NONE {
                    continue;
                }
                if let Ok(q) = list.binary_search(&g) {
                    uf_union(&mut local, pos as u32, q as u32);
                }
            }
        }
        let root = uf_find(&mut local, 0);
        let split = (1..list.len() as u32).find(|&p| uf_find(&mut local, p) != root);
        if let Some(split) = split {
            let (f0, f1) = (list[0] as usize, list[split as usize] as usize);
            for &f in list {
                flags[component_of[f as usize] as usize].nonmanifold_vertex = true;
            }
            s.vertices.find(|| {
                finding(
                    "nonmanifold_vertex",
                    vec![faces[f0], faces[f1]],
                    Some(unit.world(unit.points[v])),
                    Some(format!(
                        "{} incident faces form more than one edge-connected fan",
                        list.len()
                    )),
                )
            });
        }
    }

    Ok(Topology {
        component_offsets,
        component_faces,
        flags,
        edges,
        excluded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(x: f64, y: f64, z: f64) -> Matrix4 {
        [
            [x, 0.0, 0.0, 0.0],
            [0.0, y, 0.0, 0.0],
            [0.0, 0.0, z, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]
    }

    #[test]
    fn exponents_and_power_of_two_scaling_are_exact() {
        let smallest = f64::from_bits(1);
        assert_eq!(
            [exponent(1.0), exponent(3.0), exponent(0.75), exponent(-8.0)],
            [0, 1, -1, 3]
        );
        assert_eq!(
            [
                exponent(f64::MIN_POSITIVE),
                exponent(smallest),
                exponent(f64::MAX)
            ],
            [-1022, -1074, 1023]
        );
        assert_eq!(mul_pow2(smallest, 1074), 1.0);
        assert_eq!(mul_pow2(1.0, -1074), smallest);
        assert_eq!(mul_pow2(3.0, 1500), f64::INFINITY);
    }

    #[test]
    fn scaled_exact_rescales_or_refuses_the_predicate_domain() {
        let s = 2.0_f64.powi(-600);
        assert_eq!(
            scaled_exact(
                [[0.0; 3], [s, 0.0, 0.0], [0.0, s, 0.0]],
                ORIENT2D_MIN_EXPONENT
            ),
            Some([[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]])
        );
        let big = 2.0_f64.powi(600);
        assert_eq!(
            scaled_exact(
                [[0.0; 3], [big, big, 0.0], [2.0 * big, 2.0 * big, 0.0]],
                ORIENT2D_MIN_EXPONENT
            ),
            Some([[0.0; 3], [0.5, 0.5, 0.0], [1.0, 1.0, 0.0]])
        );
        let tiny = 2.0_f64.powi(-500);
        assert_eq!(
            scaled_exact([[1.0, 0.0, 0.0], [tiny, 0.0, 0.0]], ORIENT2D_MIN_EXPONENT),
            None
        );
        assert_eq!(
            scaled_exact([[1.0, f64::NAN, 0.0]], ORIENT2D_MIN_EXPONENT),
            None
        );
        // Scaling a subnormal-and-huge mix would lose the subnormal's bits.
        assert_eq!(
            scaled_exact([[f64::MAX, f64::from_bits(3), 0.0]], -1000),
            None
        );
    }

    #[test]
    fn determinant_sign_survives_raw_underflow_and_overflow() {
        let tiny = 2.0_f64.powi(-400);
        assert_eq!(
            linear_det(&diag(tiny, tiny, tiny)),
            0.0,
            "raw determinant underflows"
        );
        assert_eq!(det_sign(&diag(tiny, tiny, tiny)), 1.0);
        let huge = 2.0_f64.powi(400);
        assert!(
            linear_det(&diag(-huge, huge, huge)).is_infinite(),
            "raw determinant overflows"
        );
        assert_eq!(det_sign(&diag(-huge, huge, huge)), -1.0);
        assert_eq!(det_sign(&diag(1.0, 0.0, 1.0)), 0.0);
        let rank_two = [
            [1.0, 1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        assert_eq!(det_sign(&rank_two), 0.0);
    }
}
