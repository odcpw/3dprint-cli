//! Exact-coordinate, one-site repair of a collinear zero-area seam face.
//! This is a topology edit, not a deletion-only cleanup or a proof of whole-asset closure.
use super::repair_flap::{ExactEdge, validate_surplus_flap};
use super::{FaceOrigin, SplitCornerTrace, Work, edit_error};
use crate::modeller::mesh::{Mesh, ModelError, ModelResult};
use crate::modeller::select::FaceSet;
use crate::modeller::spatial::FaceRef;
use robust::{Coord, orient2d};
use serde::{Deserialize, Serialize};

type Point = [f64; 3];
type Key = [u64; 3];
type Edge = [Key; 2];
const MAX_LOCAL_FAN: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StitchRequest {
    pub degenerate: FaceRef,
    pub host: FaceRef,
    /// The unique proper mates of A-B and B-C, in that order. A-C follows the
    /// degenerate triangle's directed long edge; B is its opposite corner.
    pub short_neighbors: [FaceRef; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtectedEdge {
    pub face: FaceRef,
    pub edge: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StitchReport {
    pub removed_parent: u32,
    pub split_parent: u32,
    pub split_output_faces: [u32; 2],
    pub unchanged_faces: u64,
    pub moved_vertices: u64,
    pub created_vertices: u64,
    pub checked_source_edge_uses: u64,
    pub corner_rule: &'static str,
    pub does_not_establish: &'static [&'static str],
}

#[derive(Clone, Debug, PartialEq)]
pub struct StitchResult {
    pub mesh: Mesh,
    pub faces: Vec<FaceOrigin>,
    pub split_corners: Vec<SplitCornerTrace>,
    pub report: StitchReport,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StitchBatchReport {
    pub removed_collinear_parent_faces: Vec<u32>,
    /// Exact parent IDs approved by the independent flap validator; this
    /// kernel does not certify their eligibility.
    pub removed_approved_parent_faces: Vec<u32>,
    pub split_parent_faces: Vec<u32>,
    pub split_output_faces: Vec<[u32; 2]>,
    pub moved_vertices: u64,
    pub created_vertices: u64,
    pub does_not_establish: &'static [&'static str],
}

#[derive(Clone, Debug, PartialEq)]
pub struct StitchBatchResult {
    pub mesh: Mesh,
    /// Every row refers directly to the ORIGINAL input mesh, even after all
    /// three stitches and the independently approved flap removal.
    pub faces: Vec<FaceOrigin>,
    pub split_corners: Vec<SplitCornerTrace>,
    pub report: StitchBatchReport,
}

fn refuse(field: &str, why: impl Into<String>) -> ModelError {
    edit_error("edit_stitch_refused", field, why, 2)
}

fn key(p: Point) -> Key {
    p.map(|x| (x + 0.0).to_bits())
}

fn edge(a: Point, b: Point) -> Edge {
    let (a, b) = (key(a), key(b));
    if a < b { [a, b] } else { [b, a] }
}

fn dir(a: Point, b: Point) -> i8 {
    if key(a) < key(b) { 1 } else { -1 }
}

fn point(mesh: &Mesh, index: u32) -> ModelResult<Point> {
    mesh.positions
        .get(index as usize)
        .copied()
        .ok_or_else(|| refuse("mesh.triangles", "a triangle index is outside positions"))
}

fn triangle(mesh: &Mesh, face: usize) -> ModelResult<([u32; 3], [Point; 3])> {
    let row = *mesh
        .triangles
        .get(face)
        .ok_or_else(|| refuse("faces", "a named face is outside the mesh"))?;
    Ok((
        row,
        [
            point(mesh, row[0])?,
            point(mesh, row[1])?,
            point(mesh, row[2])?,
        ],
    ))
}

/// Keep the robust predicate's inputs in a conservative normal-range domain.
/// The three projections decide true 3D collinearity, including tiny f32 STL seams.
fn exact_area_zero(points: [Point; 3]) -> ModelResult<bool> {
    let mut maximum = 0.0_f64;
    let mut minimum = f64::INFINITY;
    for p in points {
        for x in p {
            if !x.is_finite() {
                return Err(refuse(
                    "mesh.positions",
                    "a touched coordinate is not finite",
                ));
            }
            maximum = maximum.max(x.abs());
            if x != 0.0 {
                minimum = minimum.min(x.abs());
            }
        }
    }
    // This admits the retained mm assets by a wide margin, and refuses extreme
    // exponents rather than letting an exact-predicate intermediate under/overflow.
    if maximum > 2.0_f64.powi(100) || minimum < 2.0_f64.powi(-100) {
        return Err(refuse(
            "mesh.positions",
            "coordinates exceed the exact predicate domain",
        ));
    }
    let flat = |i: usize, j: usize| {
        orient2d(
            Coord {
                x: points[0][i],
                y: points[0][j],
            },
            Coord {
                x: points[1][i],
                y: points[1][j],
            },
            Coord {
                x: points[2][i],
                y: points[2][j],
            },
        ) == 0.0
    };
    Ok(flat(0, 1) && flat(1, 2) && flat(2, 0))
}

fn strictly_between(b: Point, a: Point, c: Point) -> bool {
    let mut strict = false;
    for k in 0..3 {
        if b[k] < a[k].min(c[k]) || b[k] > a[k].max(c[k]) {
            return false;
        }
        strict |= b[k] > a[k].min(c[k]) && b[k] < a[k].max(c[k]);
    }
    strict
}

fn unit(mut v: [f64; 3]) -> ModelResult<[f64; 3]> {
    if !v.iter().all(|x| x.is_finite()) {
        return Err(refuse(
            "mesh.corner_normals",
            "interpolated host normal is invalid",
        ));
    }
    let max = v.iter().fold(0.0_f64, |a, x| a.max(x.abs()));
    if max == 0.0 {
        return Ok([0.0; 3]);
    } // STL advisory zero is retained, not fabricated.
    for x in &mut v {
        *x /= max;
    }
    let n = v.iter().map(|x| x * x).sum::<f64>().sqrt();
    if !n.is_finite() || n == 0.0 {
        return Err(refuse(
            "mesh.corner_normals",
            "interpolated host normal is invalid",
        ));
    }
    for x in &mut v {
        *x /= n;
    }
    Ok(v)
}

fn lerp<const N: usize>(a: [f64; N], b: [f64; N], t: f64) -> ModelResult<[f64; N]> {
    let v = std::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * t);
    if !v.iter().all(|x| x.is_finite()) {
        return Err(refuse(
            "mesh.corner_attributes",
            "interpolated host attribute is invalid",
        ));
    }
    Ok(v)
}

/// The repaired B fan must be exactly one closed cycle. Edge incidence alone
/// would miss two otherwise individually manifold fans touching only at B.
fn check_b_fan(links: &[(Key, Key)], work: &mut Work) -> ModelResult<()> {
    if links.len() < 3 || links.len() > MAX_LOCAL_FAN {
        return Err(refuse(
            "fan",
            "repaired middle vertex has an unsupported fan size",
        ));
    }
    for &(a, b) in links {
        work.step(1)?;
        if a == b {
            return Err(refuse("fan", "a middle-vertex link edge collapses"));
        }
        for v in [a, b] {
            let mut degree = 0;
            for &(x, y) in links {
                work.step(1)?;
                degree += usize::from(x == v) + usize::from(y == v);
            }
            if degree != 2 {
                return Err(refuse("fan", "middle-vertex link is open or branched"));
            }
        }
    }
    let mut seen = [false; MAX_LOCAL_FAN];
    let start = links[0].0;
    let mut vertex = start;
    for visited in 0..links.len() {
        let mut next = None;
        for (i, &(x, y)) in links.iter().enumerate() {
            work.step(1)?;
            if !seen[i] && (x == vertex || y == vertex) {
                if next.is_some() && visited != 0 {
                    return Err(refuse("fan", "middle-vertex link branches"));
                }
                next = Some((i, if x == vertex { y } else { x }));
            }
        }
        let (i, v) = next.ok_or_else(|| refuse("fan", "middle-vertex link is disconnected"))?;
        seen[i] = true;
        vertex = v;
    }
    if vertex != start || seen[..links.len()].iter().any(|&s| !s) {
        return Err(refuse("fan", "middle-vertex link has disconnected cycles"));
    }
    Ok(())
}

/// A directed use of one inspected source edge. There can be exactly two.
#[derive(Clone, Copy, Debug)]
struct Use {
    face: usize,
    direction: i8,
}

/// The caller supplies revision-bound exact selections/protection and must realize a
/// shared mesh before publishing this result for one object instance.
pub fn stitch_collinear(
    mesh: &Mesh,
    request: &StitchRequest,
    selected: &FaceSet,
    protected: &FaceSet,
    protected_edges: &[ProtectedEdge],
    work: &mut Work,
) -> ModelResult<StitchResult> {
    let before = work.resident_bytes();
    let result = stitch_collinear_inner(mesh, request, selected, protected, protected_edges, work);
    if result.is_err() {
        work.release(work.resident_bytes().saturating_sub(before));
    }
    result
}

fn stitch_collinear_inner(
    mesh: &Mesh,
    request: &StitchRequest,
    selected: &FaceSet,
    protected: &FaceSet,
    protected_edges: &[ProtectedEdge],
    work: &mut Work,
) -> ModelResult<StitchResult> {
    work.check()?;
    let refs = [
        request.degenerate,
        request.host,
        request.short_neighbors[0],
        request.short_neighbors[1],
    ];
    if refs
        .iter()
        .any(|r| r.object != refs[0].object || r.mesh != refs[0].mesh)
        || refs.iter().enumerate().any(|(i, r)| refs[..i].contains(r))
    {
        return Err(refuse(
            "faces",
            "four distinct faces of one realized object/mesh are required",
        ));
    }
    if mesh.triangles.len() > u32::MAX as usize - 1 || mesh.positions.len() > u32::MAX as usize {
        return Err(refuse(
            "mesh",
            "face or position count cannot be represented by lineage",
        ));
    }
    for &r in &refs {
        triangle(mesh, r.face)?;
    }
    if selected.faces().binary_search(&request.degenerate).is_err()
        || selected.faces().binary_search(&request.host).is_err()
    {
        return Err(refuse(
            "selected",
            "degenerate and host must both be explicitly selected",
        ));
    }
    if refs
        .iter()
        .any(|r| protected.faces().binary_search(r).is_ok())
    {
        return Err(refuse("protected", "a touched face is protected"));
    }
    let (deg_row, deg) = triangle(mesh, request.degenerate.face)?;
    if !exact_area_zero(deg)?
        || deg
            .iter()
            .enumerate()
            .any(|(i, p)| deg[..i].iter().any(|q| key(*p) == key(*q)))
    {
        return Err(refuse(
            "degenerate",
            "face must have three distinct, exactly collinear positions",
        ));
    }
    let mut middle = None;
    for m in 0..3 {
        if strictly_between(deg[m], deg[(m + 1) % 3], deg[(m + 2) % 3]) {
            if middle.replace(m).is_some() {
                return Err(refuse(
                    "degenerate",
                    "there is more than one interior point",
                ));
            }
        }
    }
    let m = middle.ok_or_else(|| refuse("degenerate", "there is no strict interior point"))?;
    let a = deg[(m + 1) % 3];
    let c = deg[(m + 2) % 3];
    let b = deg[m];
    let source_edges = [edge(a, c), edge(a, b), edge(b, c)];
    let source_faces = [
        request.host.face,
        request.short_neighbors[0].face,
        request.short_neighbors[1].face,
    ];
    for neighbor in &request.short_neighbors {
        if exact_area_zero(triangle(mesh, neighbor.face)?.1)? {
            return Err(refuse(
                "short_neighbors",
                "each short-edge mate must have positive area",
            ));
        }
    }
    let (host_row, host_points) = triangle(mesh, request.host.face)?;
    if exact_area_zero(host_points)? {
        return Err(refuse("host", "the host must have positive area"));
    }
    let host_edge = (0..3)
        .find(|&e| {
            edge(host_points[e], host_points[(e + 1) % 3]) == source_edges[0]
                && key(host_points[e]) == key(c)
                && key(host_points[(e + 1) % 3]) == key(a)
        })
        .ok_or_else(|| {
            refuse(
                "host",
                "host must use the long edge opposite to the removed face",
            )
        })?;
    let hc = host_edge;
    let ha = (host_edge + 1) % 3;
    let hd = (host_edge + 2) % 3;
    let axis = (0..3)
        .max_by(|&i, &j| (a[i] - c[i]).abs().total_cmp(&(a[j] - c[j]).abs()))
        .unwrap();
    let t = (b[axis] - c[axis]) / (a[axis] - c[axis]);
    if !t.is_finite() || !(0.0..1.0).contains(&t) || t == 0.0 {
        return Err(refuse(
            "degenerate",
            "interior barycentric parameter is invalid",
        ));
    }
    let mut uses = [[None::<Use>; 2]; 3];
    let mut counts = [0_usize; 3];
    let host_other = [
        edge(host_points[ha], host_points[hd]),
        edge(host_points[hd], host_points[hc]),
    ];
    let mut other_uses = [[None::<Use>; 2]; 2];
    let mut other_counts = [0_usize; 2];
    let mut fan = work.vec::<(Key, Key)>(MAX_LOCAL_FAN)?;
    for (fi, tri) in mesh.triangles.iter().enumerate() {
        work.step(16)?;
        if fi & 4095 == 0 {
            work.check()?;
        }
        let p = [
            point(mesh, tri[0])?,
            point(mesh, tri[1])?,
            point(mesh, tri[2])?,
        ];
        if fi != request.degenerate.face {
            let at_b = [
                key(p[0]) == key(b),
                key(p[1]) == key(b),
                key(p[2]) == key(b),
            ];
            if at_b.iter().filter(|&&yes| yes).count() > 1 {
                return Err(refuse("fan", "a face repeats the middle position"));
            }
            if let Some(i) = at_b.iter().position(|&yes| yes) {
                if fan.len() >= MAX_LOCAL_FAN - 2 {
                    return Err(refuse("fan", "middle-vertex fan exceeds local bound"));
                }
                fan.push((key(p[(i + 1) % 3]), key(p[(i + 2) % 3])));
            }
        }
        for e in 0..3 {
            let (u, v) = (p[e], p[(e + 1) % 3]);
            if !u.iter().chain(v.iter()).all(|x| x.is_finite()) {
                return Err(refuse(
                    "mesh.positions",
                    "nonfinite coordinate in scanned mesh",
                ));
            }
            let k = edge(u, v);
            for j in 0..3 {
                if k == source_edges[j] {
                    if counts[j] == 2 {
                        return Err(refuse(
                            "edges",
                            "nonmanifold source edge has more than two uses",
                        ));
                    }
                    uses[j][counts[j]] = Some(Use {
                        face: fi,
                        direction: dir(u, v),
                    });
                    counts[j] += 1;
                }
            }
            for j in 0..2 {
                if k == host_other[j] {
                    if other_counts[j] == 2 {
                        return Err(refuse(
                            "host",
                            "nonmanifold host edge has more than two uses",
                        ));
                    }
                    other_uses[j][other_counts[j]] = Some(Use {
                        face: fi,
                        direction: dir(u, v),
                    });
                    other_counts[j] += 1;
                }
            }
        }
    }
    for j in 0..3 {
        if counts[j] != 2 {
            return Err(refuse(
                "edges",
                "source seam edge must have exactly two uses",
            ));
        }
        let pair = [uses[j][0].unwrap(), uses[j][1].unwrap()];
        if !pair.iter().any(|u| u.face == request.degenerate.face)
            || !pair.iter().any(|u| u.face == source_faces[j])
            || pair[0].direction == pair[1].direction
        {
            return Err(refuse("edges", "source seam has a wrong mate or winding"));
        }
    }
    for j in 0..2 {
        if other_counts[j] != 2
            || other_uses[j][0].unwrap().direction == other_uses[j][1].unwrap().direction
        {
            return Err(refuse(
                "host",
                "host's outside edge is open or ambiguously branched",
            ));
        }
    }
    fan.push((key(c), key(host_points[hd])));
    fan.push((key(a), key(host_points[hd])));
    check_b_fan(&fan, work)?;
    work.release((MAX_LOCAL_FAN as u64) * (std::mem::size_of::<(Key, Key)>() as u64));
    drop(fan);
    for p in protected_edges {
        work.step(1)?;
        if p.edge > 2 {
            return Err(refuse("protected_edges", "edge index must be 0..2"));
        }
        if p.face.object != refs[0].object || p.face.mesh != refs[0].mesh {
            continue;
        }
        let (_, row) = triangle(mesh, p.face.face)?;
        if refs.contains(&p.face)
            || source_edges.contains(&edge(row[p.edge as usize], row[(p.edge as usize + 1) % 3]))
        {
            return Err(refuse(
                "protected_edges",
                "stitch would touch a protected opening or seam",
            ));
        }
    }
    if mesh.face_materials.len() != mesh.triangles.len() {
        return Err(refuse(
            "mesh.face_materials",
            "material count does not match faces",
        ));
    }
    let corners = mesh
        .triangles
        .len()
        .checked_mul(3)
        .ok_or_else(|| refuse("mesh", "corner count overflow"))?;
    for (name, len) in [
        ("normals", mesh.corner_normals.as_ref().map(Vec::len)),
        ("uv0", mesh.corner_uv0.as_ref().map(Vec::len)),
        ("colours", mesh.corner_colours.as_ref().map(Vec::len)),
    ] {
        if len.is_some_and(|n| n != corners) {
            return Err(refuse(name, "corner attribute count does not match faces"));
        }
    }
    // Derive all new values before allocating output. The original B coordinate is
    // copied by index; only its host-side authored corner attributes are interpolated.
    let row = |corner: usize| request.host.face * 3 + corner;
    let new_normal = mesh
        .corner_normals
        .as_ref()
        .map(|v| lerp(v[row(hc)], v[row(ha)], t).and_then(unit))
        .transpose()?;
    let new_uv = mesh
        .corner_uv0
        .as_ref()
        .map(|v| lerp(v[row(hc)], v[row(ha)], t))
        .transpose()?;
    let new_colour = mesh
        .corner_colours
        .as_ref()
        .map(|v| lerp(v[row(hc)], v[row(ha)], t))
        .transpose()?;
    // One removed wedge and one host replaced by two rows: net face count zero.
    let out_count = mesh.triangles.len();
    let out_corners = out_count
        .checked_mul(3)
        .ok_or_else(|| refuse("mesh", "output corner overflow"))?;
    let mut positions = work.vec::<Point>(mesh.positions.len())?;
    positions.extend_from_slice(&mesh.positions);
    let mut triangles = work.vec::<[u32; 3]>(out_count)?;
    let mut materials = work.vec::<Option<u32>>(out_count)?;
    let mut faces = work.vec::<FaceOrigin>(out_count)?;
    let mut split_corners = work.vec::<SplitCornerTrace>(2)?;
    let mut normals = mesh
        .corner_normals
        .as_ref()
        .map(|_| work.vec::<[f64; 3]>(out_corners))
        .transpose()?;
    let mut uv0 = mesh
        .corner_uv0
        .as_ref()
        .map(|_| work.vec::<[f64; 2]>(out_corners))
        .transpose()?;
    let mut colours = mesh
        .corner_colours
        .as_ref()
        .map(|_| work.vec::<[f64; 4]>(out_corners))
        .transpose()?;
    work.admit(mesh.id.len() as u64)?;
    let mut id = String::new();
    id.try_reserve_exact(mesh.id.len())
        .map_err(|_| refuse("allocation", "mesh ID allocation failed"))?;
    id.push_str(&mesh.id);
    let mut outputs = [0_u32; 2];
    for (fi, tri) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        if fi & 4095 == 0 {
            work.check()?;
        }
        if fi == request.degenerate.face {
            continue;
        }
        let pieces = if fi == request.host.face { 2 } else { 1 };
        for piece in 0..pieces {
            let indices = if pieces == 1 {
                *tri
            } else if piece == 0 {
                [host_row[hc], deg_row[m], host_row[hd]]
            } else {
                [deg_row[m], host_row[ha], host_row[hd]]
            };
            let new_face = u32::try_from(triangles.len())
                .map_err(|_| refuse("mesh", "output face index overflow"))?;
            triangles.push(indices);
            materials.push(mesh.face_materials[fi]);
            if pieces == 1 {
                faces.push(FaceOrigin::Unchanged { parent: fi as u32 });
            } else {
                faces.push(FaceOrigin::Split { parent: fi as u32 });
                outputs[piece] = new_face;
                let basis = |k: usize| {
                    let mut w = [0.0; 3];
                    w[k] = 1.0;
                    w
                };
                let mut bw = [0.0; 3];
                bw[hc] = 1.0 - t;
                bw[ha] = t;
                let weights = if piece == 0 {
                    [basis(hc), bw, basis(hd)]
                } else {
                    [bw, basis(ha), basis(hd)]
                };
                split_corners.push(SplitCornerTrace {
                    face: new_face,
                    weights,
                });
            }
            let source = if pieces == 1 {
                [0, 1, 2]
            } else if piece == 0 {
                [hc, usize::MAX, hd]
            } else {
                [usize::MAX, ha, hd]
            };
            for corner in source {
                if let (Some(dst), Some(src)) = (&mut normals, &mesh.corner_normals) {
                    dst.push(if corner == usize::MAX {
                        new_normal.unwrap()
                    } else {
                        src[fi * 3 + corner]
                    });
                }
                if let (Some(dst), Some(src)) = (&mut uv0, &mesh.corner_uv0) {
                    dst.push(if corner == usize::MAX {
                        new_uv.unwrap()
                    } else {
                        src[fi * 3 + corner]
                    });
                }
                if let (Some(dst), Some(src)) = (&mut colours, &mesh.corner_colours) {
                    dst.push(if corner == usize::MAX {
                        new_colour.unwrap()
                    } else {
                        src[fi * 3 + corner]
                    });
                }
            }
        }
    }
    work.check()?;
    Ok(StitchResult {
        mesh: Mesh {
            id,
            positions,
            triangles,
            corner_normals: normals,
            corner_uv0: uv0,
            corner_colours: colours,
            face_materials: materials,
        },
        faces,
        split_corners,
        report: StitchReport {
            removed_parent: request.degenerate.face as u32,
            split_parent: request.host.face as u32,
            split_output_faces: outputs,
            unchanged_faces: (mesh.triangles.len() - 2) as u64,
            moved_vertices: 0,
            created_vertices: 0,
            checked_source_edge_uses: 6,
            corner_rule: "host endpoints copied; B is the existing coordinate, with host UV/colour linearly interpolated and normal interpolated then normalized",
            does_not_establish: &[
                "whole-asset watertightness",
                "survival of unlisted protected openings",
                "absence of intersections",
                "printability",
            ],
        },
    })
}

const MAX_STITCH_SITES: usize = 16;

#[derive(Clone, Copy)]
struct SiteRows {
    degenerate: u32,
    host: u32,
    triangles: [[u32; 3]; 2],
    material: Option<u32>,
    normals: Option<[[f64; 3]; 6]>,
    uv0: Option<[[f64; 2]; 6]>,
    colours: Option<[[f64; 4]; 6]>,
    weights: [[[f64; 3]; 3]; 2],
}

fn release_site_result(result: &StitchResult, work: &mut Work) {
    let m = &result.mesh;
    let mut bytes = m.id.len() as u64;
    // Work::vec charges the REQUESTED capacity, not an allocator's possibly
    // larger actual capacity. Successful output fills every requested slot.
    bytes = bytes.saturating_add((m.positions.len() * std::mem::size_of::<Point>()) as u64);
    bytes = bytes.saturating_add((m.triangles.len() * std::mem::size_of::<[u32; 3]>()) as u64);
    bytes =
        bytes.saturating_add((m.face_materials.len() * std::mem::size_of::<Option<u32>>()) as u64);
    bytes = bytes.saturating_add((result.faces.len() * std::mem::size_of::<FaceOrigin>()) as u64);
    bytes = bytes.saturating_add(
        (result.split_corners.len() * std::mem::size_of::<SplitCornerTrace>()) as u64,
    );
    if let Some(v) = &m.corner_normals {
        bytes = bytes.saturating_add((v.len() * std::mem::size_of::<[f64; 3]>()) as u64);
    }
    if let Some(v) = &m.corner_uv0 {
        bytes = bytes.saturating_add((v.len() * std::mem::size_of::<[f64; 2]>()) as u64);
    }
    if let Some(v) = &m.corner_colours {
        bytes = bytes.saturating_add((v.len() * std::mem::size_of::<[f64; 4]>()) as u64);
    }
    work.release(bytes);
}

/// Compose disjoint ORIGINAL-parent seam sites and explicitly requested flaps
/// in one returned candidate. Each flap is qualified here by Sol1's exact
/// validator before any output is built. No intermediate output escapes.
pub fn stitch_mesh(
    mesh: &Mesh,
    requests: &[StitchRequest],
    requested_flaps: &[FaceRef],
    selected: &FaceSet,
    protected: &FaceSet,
    protected_edges: &[ProtectedEdge],
    protected_exact_edges: &[ExactEdge],
    work: &mut Work,
) -> ModelResult<StitchBatchResult> {
    let before = work.resident_bytes();
    let result = stitch_mesh_inner(
        mesh,
        requests,
        requested_flaps,
        selected,
        protected,
        protected_edges,
        protected_exact_edges,
        work,
    );
    if result.is_err() {
        work.release(work.resident_bytes().saturating_sub(before));
    }
    result
}

fn stitch_mesh_inner(
    mesh: &Mesh,
    requests: &[StitchRequest],
    requested_flaps: &[FaceRef],
    selected: &FaceSet,
    protected: &FaceSet,
    protected_edges: &[ProtectedEdge],
    protected_exact_edges: &[ExactEdge],
    work: &mut Work,
) -> ModelResult<StitchBatchResult> {
    work.check()?;
    if requests.is_empty() || requests.len() > MAX_STITCH_SITES {
        return Err(refuse(
            "requests",
            "one to sixteen explicit seam sites are required",
        ));
    }
    // Independent approvals of multiple flaps would not prove their combined
    // edge incidence. The retained repair needs exactly one or none.
    if requested_flaps.len() > 1 {
        return Err(refuse(
            "requested_flaps",
            "at most one explicit flap is admitted by this local kernel",
        ));
    }
    let mut approved = [0_u32; MAX_STITCH_SITES];
    for (i, &flap) in requested_flaps.iter().enumerate() {
        work.step(1)?;
        if i > 0 && requested_flaps[i - 1] >= flap {
            return Err(refuse(
                "requested_flaps",
                "flap references must be sorted and unique",
            ));
        }
        if requests
            .first()
            .is_some_and(|s| flap.object != s.degenerate.object || flap.mesh != s.degenerate.mesh)
        {
            return Err(refuse(
                "requested_flaps",
                "flap must address the same realized object/mesh",
            ));
        }
        let approval =
            validate_surplus_flap(mesh, flap, selected, protected, protected_exact_edges, work)?;
        if approval.remove_parent != flap {
            return Err(refuse(
                "requested_flaps",
                "flap validator returned a different face",
            ));
        }
        let flap_points = triangle(mesh, flap.face)?.1;
        for site in requests {
            for r in [
                site.degenerate,
                site.host,
                site.short_neighbors[0],
                site.short_neighbors[1],
            ] {
                work.step(1)?;
                let local = triangle(mesh, r.face)?.1;
                if flap_points
                    .iter()
                    .any(|p| local.iter().any(|q| key(*p) == key(*q)))
                {
                    return Err(refuse(
                        "requested_flaps",
                        "flap and stitch patches share a geometric vertex",
                    ));
                }
            }
        }
        approved[i] = u32::try_from(flap.face)
            .map_err(|_| refuse("requested_flaps", "flap index overflow"))?;
    }
    stitch_mesh_validated(
        mesh,
        requests,
        &approved[..requested_flaps.len()],
        selected,
        protected,
        protected_edges,
        protected_exact_edges,
        work,
    )
}

fn stitch_mesh_validated(
    mesh: &Mesh,
    requests: &[StitchRequest],
    approved_removed: &[u32],
    selected: &FaceSet,
    protected: &FaceSet,
    protected_edges: &[ProtectedEdge],
    protected_exact_edges: &[ExactEdge],
    work: &mut Work,
) -> ModelResult<StitchBatchResult> {
    if requests.is_empty() || requests.len() > MAX_STITCH_SITES {
        return Err(refuse(
            "requests",
            "one to sixteen explicit seam sites are required",
        ));
    }
    if approved_removed.windows(2).any(|w| w[0] >= w[1]) {
        return Err(refuse(
            "approved_removed",
            "approved removal IDs must be sorted and unique",
        ));
    }
    for (i, site) in requests.iter().enumerate() {
        work.step(1)?;
        let local = [
            site.degenerate.face,
            site.host.face,
            site.short_neighbors[0].face,
            site.short_neighbors[1].face,
        ];
        for other in &requests[..i] {
            let prior = [
                other.degenerate.face,
                other.host.face,
                other.short_neighbors[0].face,
                other.short_neighbors[1].face,
            ];
            if site.degenerate.object == other.degenerate.object
                && site.degenerate.mesh == other.degenerate.mesh
                && local.iter().any(|f| prior.contains(f))
            {
                return Err(refuse(
                    "requests",
                    "stitch sites touch the same parent face",
                ));
            }
            for &face in &local {
                let p = triangle(mesh, face)?.1;
                for &other_face in &prior {
                    work.step(9)?;
                    let q = triangle(mesh, other_face)?.1;
                    if p.iter().any(|a| q.iter().any(|b| key(*a) == key(*b))) {
                        return Err(refuse(
                            "requests",
                            "stitch patches share a geometric vertex",
                        ));
                    }
                }
            }
        }
        if approved_removed
            .iter()
            .any(|r| local.contains(&(*r as usize)))
        {
            return Err(refuse(
                "approved_removed",
                "a flap removal touches a seam site",
            ));
        }
    }
    let object = requests[0].degenerate.object;
    let mesh_id = requests[0].degenerate.mesh;
    if requests
        .iter()
        .any(|s| s.degenerate.object != object || s.degenerate.mesh != mesh_id)
    {
        return Err(refuse(
            "requests",
            "all batch sites must address one realized mesh instance",
        ));
    }
    for &removed in approved_removed {
        work.step(1)?;
        let r = FaceRef {
            object,
            mesh: mesh_id,
            face: removed as usize,
        };
        triangle(mesh, r.face)?;
        let mut protected_indexed = false;
        for e in protected_edges {
            work.step(1)?;
            protected_indexed |= e.face == r;
        }
        if selected.faces().binary_search(&r).is_err()
            || protected.faces().binary_search(&r).is_ok()
            || protected_indexed
        {
            return Err(refuse(
                "approved_removed",
                "approved flap must be selected and unprotected",
            ));
        }
    }
    for p in protected_exact_edges {
        work.step(1)?;
        if !p.a.iter().chain(p.b.iter()).all(|x| x.is_finite()) || key(p.a) == key(p.b) {
            return Err(refuse(
                "protected_exact_edges",
                "protected edge must have finite, distinct endpoints",
            ));
        }
    }
    let mut sites = work.vec::<SiteRows>(requests.len())?;
    // Validate every seam against the SAME immutable input. Each temporary
    // single-site output is dropped after retaining its two small host rows.
    for request in requests {
        work.check()?;
        let deg = triangle(mesh, request.degenerate.face)?.1;
        for source_edge in [(deg[0], deg[1]), (deg[1], deg[2]), (deg[2], deg[0])] {
            for p in protected_exact_edges {
                work.step(1)?;
                if edge(p.a, p.b) == edge(source_edge.0, source_edge.1) {
                    return Err(refuse(
                        "protected_exact_edges",
                        "stitch touches an exact protected edge",
                    ));
                }
            }
        }
        let out = stitch_collinear(mesh, request, selected, protected, protected_edges, work)?;
        let [x, y] = out.report.split_output_faces.map(|v| v as usize);
        let corners =
            |a: usize, b: usize| [a * 3, a * 3 + 1, a * 3 + 2, b * 3, b * 3 + 1, b * 3 + 2];
        let ix = corners(x, y);
        let normals = out.mesh.corner_normals.as_ref().map(|v| ix.map(|i| v[i]));
        let uv0 = out.mesh.corner_uv0.as_ref().map(|v| ix.map(|i| v[i]));
        let colours = out.mesh.corner_colours.as_ref().map(|v| ix.map(|i| v[i]));
        sites.push(SiteRows {
            degenerate: out.report.removed_parent,
            host: out.report.split_parent,
            triangles: [out.mesh.triangles[x], out.mesh.triangles[y]],
            material: out.mesh.face_materials[x],
            normals,
            uv0,
            colours,
            weights: [out.split_corners[0].weights, out.split_corners[1].weights],
        });
        release_site_result(&out, work);
    }
    let out_count = mesh
        .triangles
        .len()
        .checked_sub(approved_removed.len())
        .ok_or_else(|| refuse("mesh", "output face count overflow"))?;
    if out_count > u32::MAX as usize {
        return Err(refuse("mesh", "output face count cannot be represented"));
    }
    let out_corners = out_count
        .checked_mul(3)
        .ok_or_else(|| refuse("mesh", "output corner count overflow"))?;
    let mut positions = work.vec::<Point>(mesh.positions.len())?;
    positions.extend_from_slice(&mesh.positions);
    let mut triangles = work.vec::<[u32; 3]>(out_count)?;
    let mut materials = work.vec::<Option<u32>>(out_count)?;
    let mut faces = work.vec::<FaceOrigin>(out_count)?;
    let mut split_corners = work.vec::<SplitCornerTrace>(2 * requests.len())?;
    let mut normals = mesh
        .corner_normals
        .as_ref()
        .map(|_| work.vec::<[f64; 3]>(out_corners))
        .transpose()?;
    let mut uv0 = mesh
        .corner_uv0
        .as_ref()
        .map(|_| work.vec::<[f64; 2]>(out_corners))
        .transpose()?;
    let mut colours = mesh
        .corner_colours
        .as_ref()
        .map(|_| work.vec::<[f64; 4]>(out_corners))
        .transpose()?;
    let mut removed_collinear = work.vec::<u32>(requests.len())?;
    let mut removed_approved = work.vec::<u32>(approved_removed.len())?;
    removed_approved.extend_from_slice(approved_removed);
    let mut split_parents = work.vec::<u32>(requests.len())?;
    let mut split_outputs = work.vec::<[u32; 2]>(requests.len())?;
    work.admit(mesh.id.len() as u64)?;
    let mut id = String::new();
    id.try_reserve_exact(mesh.id.len())
        .map_err(|_| refuse("allocation", "mesh ID allocation failed"))?;
    id.push_str(&mesh.id);
    for (fi, tri) in mesh.triangles.iter().enumerate() {
        work.step((1 + requests.len()) as u64)?;
        if fi & 4095 == 0 {
            work.check()?;
        }
        if approved_removed.binary_search(&(fi as u32)).is_ok() {
            continue;
        }
        if sites.iter().any(|s| s.degenerate as usize == fi) {
            removed_collinear.push(fi as u32);
            continue;
        }
        if let Some(s) = sites.iter().find(|s| s.host as usize == fi) {
            let mut ids = [0_u32; 2];
            for piece in 0..2 {
                let output = u32::try_from(triangles.len())
                    .map_err(|_| refuse("mesh", "output face index overflow"))?;
                ids[piece] = output;
                triangles.push(s.triangles[piece]);
                materials.push(s.material);
                faces.push(FaceOrigin::Split { parent: fi as u32 });
                split_corners.push(SplitCornerTrace {
                    face: output,
                    weights: s.weights[piece],
                });
                for corner in 0..3 {
                    let k = piece * 3 + corner;
                    if let (Some(dst), Some(src)) = (&mut normals, s.normals) {
                        dst.push(src[k]);
                    }
                    if let (Some(dst), Some(src)) = (&mut uv0, s.uv0) {
                        dst.push(src[k]);
                    }
                    if let (Some(dst), Some(src)) = (&mut colours, s.colours) {
                        dst.push(src[k]);
                    }
                }
            }
            split_parents.push(fi as u32);
            split_outputs.push(ids);
        } else {
            triangles.push(*tri);
            materials.push(mesh.face_materials[fi]);
            faces.push(FaceOrigin::Unchanged { parent: fi as u32 });
            let range = fi * 3..fi * 3 + 3;
            if let (Some(dst), Some(src)) = (&mut normals, &mesh.corner_normals) {
                dst.extend_from_slice(&src[range.clone()]);
            }
            if let (Some(dst), Some(src)) = (&mut uv0, &mesh.corner_uv0) {
                dst.extend_from_slice(&src[range.clone()]);
            }
            if let (Some(dst), Some(src)) = (&mut colours, &mesh.corner_colours) {
                dst.extend_from_slice(&src[range]);
            }
        }
    }
    if triangles.len() != out_count
        || removed_collinear.len() != requests.len()
        || split_parents.len() != requests.len()
    {
        return Err(refuse(
            "requests",
            "batch result does not match admitted source rows",
        ));
    }
    work.release((requests.len() * std::mem::size_of::<SiteRows>()) as u64);
    drop(sites);
    work.check()?;
    Ok(StitchBatchResult {
        mesh: Mesh {
            id,
            positions,
            triangles,
            corner_normals: normals,
            corner_uv0: uv0,
            corner_colours: colours,
            face_materials: materials,
        },
        faces,
        split_corners,
        report: StitchBatchReport {
            removed_collinear_parent_faces: removed_collinear,
            removed_approved_parent_faces: removed_approved,
            split_parent_faces: split_parents,
            split_output_faces: split_outputs,
            moved_vertices: 0,
            created_vertices: 0,
            does_not_establish: &[
                "whole-asset watertightness",
                "flap eligibility (supplied by separate validator)",
                "absence of intersections",
                "printability",
            ],
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Material, ModelAsset, ModelObject};
    use crate::modeller::operations::EditLimits;
    use serde_json::Value;

    // A,C are the long edge; B already appears on the other side. The six
    // source faces form one closed local shell except for the zero-area wedge.
    fn mesh() -> Mesh {
        let positions = vec![
            [0., 0., 0.],
            [1., 0., 0.],
            [2., 0., 0.],
            [0., 1., 0.],
            [0., 0., 1.],
        ];
        let triangles = vec![
            [0, 2, 1], // removed collinear A-C-B
            [2, 0, 3], // host C-A-D
            [0, 1, 4], // short A-B
            [1, 2, 4], // short B-C
            [3, 0, 4], // host outside D-A
            [2, 3, 4], // host outside C-D
        ];
        let mut uv = vec![[7., 9.]; 18];
        uv[3] = [0., 0.];
        uv[4] = [2., 0.];
        uv[5] = [0., 2.];
        uv[6] = [31., 32.]; // authored UV seam on untouched short neighbor
        let mut colours = vec![[0.2, 0.3, 0.4, 1.]; 18];
        colours[3] = [0., 0., 0., 1.];
        colours[4] = [1., 0., 0., 1.];
        colours[5] = [0., 1., 0., 1.];
        Mesh {
            id: "shell".into(),
            positions,
            triangles,
            corner_normals: Some(vec![[0., 0., 1.]; 18]),
            corner_uv0: Some(uv),
            corner_colours: Some(colours),
            face_materials: vec![Some(0), Some(1), Some(0), Some(0), Some(0), Some(0)],
        }
    }

    fn asset(m: &Mesh) -> ModelAsset {
        ModelAsset {
            meshes: vec![m.clone()],
            objects: vec![ModelObject {
                id: "object".into(),
                name: "shell".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![
                Material {
                    name: "gone".into(),
                    definition: Value::Null,
                },
                Material {
                    name: "kept".into(),
                    definition: Value::Null,
                },
            ],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    fn f(n: usize) -> FaceRef {
        FaceRef {
            object: 0,
            mesh: 0,
            face: n,
        }
    }
    fn request() -> StitchRequest {
        StitchRequest {
            degenerate: f(0),
            host: f(1),
            short_neighbors: [f(2), f(3)],
        }
    }
    fn sets(m: &Mesh) -> (FaceSet, FaceSet) {
        let a = asset(m);
        (
            FaceSet::from_faces(&a, [f(0), f(1)]).unwrap(),
            FaceSet::from_faces(&a, []).unwrap(),
        )
    }
    fn work() -> Work {
        Work::new(&EditLimits::default()).unwrap()
    }
    fn edge_uses(m: &Mesh, a: Point, b: Point) -> Vec<i8> {
        let target = edge(a, b);
        m.triangles
            .iter()
            .flat_map(|tri| {
                let p = tri.map(|i| m.positions[i as usize]);
                (0..3).filter_map(move |e| {
                    (edge(p[e], p[(e + 1) % 3]) == target).then_some(dir(p[e], p[(e + 1) % 3]))
                })
            })
            .collect()
    }

    #[test]
    fn stitches_closed_seam_without_moving_vertices_or_losing_attributes() {
        let m = mesh();
        let (selected, protected) = sets(&m);
        let out =
            stitch_collinear(&m, &request(), &selected, &protected, &[], &mut work()).unwrap();
        assert_eq!(out.mesh.positions, m.positions);
        assert_eq!(out.mesh.triangles.len(), m.triangles.len());
        assert_eq!(out.mesh.triangles[..2], [[2, 1, 3], [1, 0, 3]]);
        assert_eq!(out.mesh.face_materials[..2], [Some(1), Some(1)]);
        assert_eq!(out.report.removed_parent, 0);
        assert_eq!(out.report.split_parent, 1);
        assert_eq!(out.report.moved_vertices, 0);
        assert_eq!(out.report.created_vertices, 0);
        assert_eq!(
            out.faces[..2],
            [
                FaceOrigin::Split { parent: 1 },
                FaceOrigin::Split { parent: 1 }
            ]
        );
        assert_eq!(out.split_corners.len(), 2);
        assert_eq!(out.split_corners[0].weights[1], [0.5, 0.5, 0.]);
        assert_eq!(out.mesh.corner_uv0.as_ref().unwrap()[1], [1., 0.]);
        assert_eq!(
            out.mesh.corner_colours.as_ref().unwrap()[1],
            [0.5, 0., 0., 1.]
        );
        // Short neighbor's independent UV seam and every outside attribute row survive.
        for original in 2..m.triangles.len() {
            let output = original; // parent 0 removed, host 1 becomes two
            assert_eq!(out.mesh.triangles[output], m.triangles[original]);
            assert_eq!(out.mesh.face_materials[output], m.face_materials[original]);
            assert_eq!(
                &out.mesh.corner_uv0.as_ref().unwrap()[output * 3..output * 3 + 3],
                &m.corner_uv0.as_ref().unwrap()[original * 3..original * 3 + 3]
            );
            assert_eq!(
                &out.mesh.corner_normals.as_ref().unwrap()[output * 3..output * 3 + 3],
                &m.corner_normals.as_ref().unwrap()[original * 3..original * 3 + 3]
            );
            assert_eq!(
                &out.mesh.corner_colours.as_ref().unwrap()[output * 3..output * 3 + 3],
                &m.corner_colours.as_ref().unwrap()[original * 3..original * 3 + 3]
            );
            assert_eq!(
                out.faces[output],
                FaceOrigin::Unchanged {
                    parent: original as u32
                }
            );
        }
        for (a, b) in [
            (m.positions[0], m.positions[1]),
            (m.positions[1], m.positions[2]),
        ] {
            let uses = edge_uses(&out.mesh, a, b);
            assert_eq!(uses.len(), 2);
            assert_eq!(uses[0], -uses[1]);
        }
        assert!(edge_uses(&out.mesh, m.positions[0], m.positions[2]).is_empty());
    }

    #[test]
    fn protected_bore_boundary_or_touched_face_refuses() {
        let m = mesh();
        let (selected, _) = sets(&m);
        let protected = FaceSet::from_faces(&asset(&m), [f(2)]).unwrap();
        assert_eq!(
            stitch_collinear(&m, &request(), &selected, &protected, &[], &mut work())
                .unwrap_err()
                .code,
            "edit_stitch_refused"
        );
        let empty = FaceSet::from_faces(&asset(&m), []).unwrap();
        let bore = [ProtectedEdge {
            face: f(2),
            edge: 0,
        }];
        assert_eq!(
            stitch_collinear(&m, &request(), &selected, &empty, &bore, &mut work())
                .unwrap_err()
                .code,
            "edit_stitch_refused"
        );
    }

    #[test]
    fn refuses_wrong_host_ambiguous_edge_and_disconnected_middle_fan() {
        let m = mesh();
        let (_, protected) = sets(&m);
        let mut wrong = request();
        wrong.host = f(4);
        let selected = FaceSet::from_faces(&asset(&m), [f(0), f(4)]).unwrap();
        let e = stitch_collinear(&m, &wrong, &selected, &protected, &[], &mut work()).unwrap_err();
        assert_eq!(e.code, "edit_stitch_refused");
        assert!(e.message.contains("host must use the long edge"));
        let mut branched = m.clone();
        branched.triangles.push([0, 2, 4]);
        branched.face_materials.push(None);
        for _ in 0..3 {
            branched.corner_normals.as_mut().unwrap().push([0., 0., 1.]);
            branched.corner_uv0.as_mut().unwrap().push([0., 0.]);
            branched
                .corner_colours
                .as_mut()
                .unwrap()
                .push([0., 0., 0., 1.]);
        }
        let (s, p) = sets(&branched);
        assert_eq!(
            stitch_collinear(&branched, &request(), &s, &p, &[], &mut work())
                .unwrap_err()
                .code,
            "edit_stitch_refused"
        );
        let mut separate = m.clone();
        separate
            .positions
            .extend_from_slice(&[[1., 2., 0.], [1., 2., 1.]]);
        separate.triangles.push([1, 5, 6]);
        separate.face_materials.push(None);
        for _ in 0..3 {
            separate.corner_normals.as_mut().unwrap().push([0., 0., 1.]);
            separate.corner_uv0.as_mut().unwrap().push([0., 0.]);
            separate
                .corner_colours
                .as_mut()
                .unwrap()
                .push([0., 0., 0., 1.]);
        }
        let (s, p) = sets(&separate);
        assert_eq!(
            stitch_collinear(&separate, &request(), &s, &p, &[], &mut work())
                .unwrap_err()
                .code,
            "edit_stitch_refused"
        );
    }

    #[test]
    fn refuses_noncollinear_nonfinite_and_subnormal_without_snap() {
        let mut m = mesh();
        m.positions[1] = [1., 0.001, 0.];
        let (s, p) = sets(&m);
        assert_eq!(
            stitch_collinear(&m, &request(), &s, &p, &[], &mut work())
                .unwrap_err()
                .code,
            "edit_stitch_refused"
        );
        let mut m = mesh();
        m.positions[1][0] = f64::NAN;
        let (s, p) = sets(&m);
        assert_eq!(
            stitch_collinear(&m, &request(), &s, &p, &[], &mut work())
                .unwrap_err()
                .code,
            "edit_stitch_refused"
        );
        let mut m = mesh();
        m.positions[1] = [f64::from_bits(1), 0., 0.];
        let (s, p) = sets(&m);
        assert_eq!(
            stitch_collinear(&m, &request(), &s, &p, &[], &mut work())
                .unwrap_err()
                .code,
            "edit_stitch_refused"
        );
    }

    #[test]
    fn tight_work_budget_and_cancellation_refuse_before_output() {
        let m = mesh();
        let (s, p) = sets(&m);
        let mut limits = EditLimits::default();
        limits.max_work_steps = 3;
        let mut w = Work::new(&limits).unwrap();
        assert_eq!(
            stitch_collinear(&m, &request(), &s, &p, &[], &mut w)
                .unwrap_err()
                .code,
            "edit_budget_exceeded"
        );
        let token = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut limits = EditLimits::default();
        limits.cancellation = Some(token.clone());
        let mut w = Work::new(&limits).unwrap();
        token.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            stitch_collinear(&m, &request(), &s, &p, &[], &mut w)
                .unwrap_err()
                .exit_code,
            130
        );
    }

    #[test]
    fn advisory_zero_and_opposed_normals_stay_zero_but_nonfinite_refuses() {
        let mut m = mesh();
        for n in m.corner_normals.as_mut().unwrap() {
            *n = [0., 0., 0.];
        }
        let (s, p) = sets(&m);
        let out = stitch_collinear(&m, &request(), &s, &p, &[], &mut work()).unwrap();
        assert_eq!(out.mesh.corner_normals.as_ref().unwrap()[1], [0., 0., 0.]);
        let mut m = mesh();
        m.corner_normals.as_mut().unwrap()[3] = [0., 0., 1.];
        m.corner_normals.as_mut().unwrap()[4] = [0., 0., -1.];
        let (s, p) = sets(&m);
        let out = stitch_collinear(&m, &request(), &s, &p, &[], &mut work()).unwrap();
        assert_eq!(out.mesh.corner_normals.as_ref().unwrap()[1], [0., 0., 0.]);
        let mut m = mesh();
        m.corner_normals.as_mut().unwrap()[3][0] = f64::INFINITY;
        let (s, p) = sets(&m);
        assert_eq!(
            stitch_collinear(&m, &request(), &s, &p, &[], &mut work())
                .unwrap_err()
                .code,
            "edit_stitch_refused"
        );
    }

    #[test]
    fn retained_f32_middle_is_copied_exactly_with_non_dyadic_trace_weight() {
        // Gift-finished source 9dd523c1..., face 277875. Its A->C middle
        // fraction is exactly 75/107; host C->A trace uses 32/107 in f64.
        let mut m = mesh();
        m.positions[0] = [11.80361557006836, -25.200000762939453, 41.20000076293945];
        m.positions[1] = [11.803257942199707, -25.19971466064453, 41.20000076293945];
        m.positions[2] = [11.803105354309082, -25.19959259033203, 41.20000076293945];
        m.positions[3] = [11.8, -25.1, 41.3];
        m.positions[4] = [11.8, -25.3, 41.1];
        let (s, p) = sets(&m);
        let out = stitch_collinear(&m, &request(), &s, &p, &[], &mut work()).unwrap();
        assert_eq!(out.mesh.positions[1], m.positions[1]);
        assert_eq!(out.mesh.triangles[0][1], 1);
        let t = out.split_corners[0].weights[1][1];
        assert!((t - 32.0 / 107.0).abs() < f64::EPSILON);
        assert_eq!(out.report.created_vertices, 0);
    }

    #[test]
    fn refusal_after_fan_admission_returns_work_residency() {
        let mut m = mesh();
        m.triangles[3] = [1, 2, 3]; // short mate now has wrong edge fan
        let (s, p) = sets(&m);
        let mut w = work();
        let before = w.resident_bytes();
        assert!(stitch_collinear(&m, &request(), &s, &p, &[], &mut w).is_err());
        assert_eq!(w.resident_bytes(), before);
    }

    fn three_seams_and_flap() -> Mesh {
        let one = mesh();
        let mut all = one.clone();
        for copy in 1..3 {
            let offset = all.positions.len() as u32;
            let mut moved = one.positions.clone();
            for p in &mut moved {
                p[0] += 10.0 * copy as f64;
            }
            all.positions.extend(moved);
            all.triangles
                .extend(one.triangles.iter().map(|t| t.map(|v| v + offset)));
            all.face_materials.extend_from_slice(&one.face_materials);
            all.corner_normals
                .as_mut()
                .unwrap()
                .extend_from_slice(one.corner_normals.as_ref().unwrap());
            all.corner_uv0
                .as_mut()
                .unwrap()
                .extend_from_slice(one.corner_uv0.as_ref().unwrap());
            all.corner_colours
                .as_mut()
                .unwrap()
                .extend_from_slice(one.corner_colours.as_ref().unwrap());
        }
        let offset = all.positions.len() as u32;
        all.positions.extend_from_slice(&[
            [40., 1., 0.],
            [40., 0., 0.],
            [41., 0., 0.],
            [40., -1., 1.],
            [41., -1., -1.],
        ]);
        all.triangles
            .extend([[0, 1, 2], [1, 2, 3], [2, 1, 4]].map(|t| t.map(|v| v + offset)));
        all.face_materials.extend([None; 3]);
        all.corner_normals
            .as_mut()
            .unwrap()
            .extend([[0., 0., 1.]; 9]);
        all.corner_uv0.as_mut().unwrap().extend([[0., 0.]; 9]);
        all.corner_colours
            .as_mut()
            .unwrap()
            .extend([[0., 0., 0., 1.]; 9]);
        all
    }

    #[test]
    fn three_disjoint_stitches_and_validated_flap_are_one_original_parent_result() {
        let m = three_seams_and_flap();
        let a = asset(&m);
        let selected =
            FaceSet::from_faces(&a, [f(0), f(1), f(6), f(7), f(12), f(13), f(18)]).unwrap();
        let protected = FaceSet::from_faces(&a, []).unwrap();
        let requests = [0, 6, 12].map(|offset| StitchRequest {
            degenerate: f(offset),
            host: f(offset + 1),
            short_neighbors: [f(offset + 2), f(offset + 3)],
        });
        let out = stitch_mesh(
            &m,
            &requests,
            &[f(18)],
            &selected,
            &protected,
            &[],
            &[],
            &mut work(),
        )
        .unwrap();
        assert_eq!(out.mesh.positions, m.positions);
        assert_eq!(out.mesh.triangles.len(), m.triangles.len() - 1);
        assert_eq!(out.report.removed_collinear_parent_faces, [0, 6, 12]);
        assert_eq!(out.report.removed_approved_parent_faces, [18]);
        assert_eq!(out.report.split_parent_faces, [1, 7, 13]);
        assert_eq!(out.split_corners.len(), 6);
        assert!(out.faces.iter().all(|origin| match *origin {
            FaceOrigin::Unchanged { parent } | FaceOrigin::Split { parent } =>
                ![0, 6, 12, 18].contains(&parent),
            FaceOrigin::Generated { .. } => false,
        }));
        assert_eq!(
            out.faces.last(),
            Some(&FaceOrigin::Unchanged { parent: 20 })
        );
        assert_eq!(out.report.moved_vertices, 0);
        assert_eq!(out.report.created_vertices, 0);
    }

    #[test]
    fn batch_rejects_unqualified_flap_and_overlap_before_a_candidate() {
        let m = three_seams_and_flap();
        let a = asset(&m);
        let selected = FaceSet::from_faces(&a, [f(0), f(1), f(4), f(18)]).unwrap();
        let protected = FaceSet::from_faces(&a, []).unwrap();
        let site = request();
        assert_eq!(
            stitch_mesh(
                &m,
                &[site],
                &[f(4)],
                &selected,
                &protected,
                &[],
                &[],
                &mut work()
            )
            .unwrap_err()
            .code,
            "edit_flap_refused"
        );
        assert_eq!(
            stitch_mesh(
                &m,
                &[site, site],
                &[f(18)],
                &selected,
                &protected,
                &[],
                &[],
                &mut work()
            )
            .unwrap_err()
            .code,
            "edit_stitch_refused"
        );
        let protected = FaceSet::from_faces(&a, [f(18)]).unwrap();
        assert_eq!(
            stitch_mesh(
                &m,
                &[site],
                &[f(18)],
                &selected,
                &protected,
                &[],
                &[],
                &mut work()
            )
            .unwrap_err()
            .code,
            "edit_flap_refused"
        );
        let empty = FaceSet::from_faces(&a, []).unwrap();
        let seam = [ExactEdge {
            a: m.positions[0],
            b: m.positions[2],
        }];
        let e =
            stitch_mesh(&m, &[site], &[], &selected, &empty, &[], &seam, &mut work()).unwrap_err();
        assert_eq!(e.code, "edit_stitch_refused");
        assert_eq!(e.field.as_deref(), Some("protected_exact_edges"));
    }

    #[test]
    fn second_site_refusal_releases_first_site_and_batch_scratch_charges() {
        let m = three_seams_and_flap();
        let a = asset(&m);
        let selected = FaceSet::from_faces(&a, [f(0), f(1), f(6), f(10)]).unwrap();
        let protected = FaceSet::from_faces(&a, []).unwrap();
        let wrong = StitchRequest {
            degenerate: f(6),
            host: f(10),
            short_neighbors: [f(8), f(9)],
        };
        let mut w = work();
        let before = w.resident_bytes();
        let e = stitch_mesh(
            &m,
            &[request(), wrong],
            &[],
            &selected,
            &protected,
            &[],
            &[],
            &mut w,
        )
        .unwrap_err();
        assert_eq!(e.code, "edit_stitch_refused");
        assert_eq!(w.resident_bytes(), before);
    }
}
