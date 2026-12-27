//! Holes and blind recesses in an extruded outline base (FM07).
//!
//! A `polygon_prism` may carry inner hole outlines in world millimetres. A hole without
//! `depth_mm` passes through the full height; a hole with `depth_mm` is a blind recess that
//! opens at the declared bottom or top face (for example a magnet pocket in the underside).
//! The result is still one closed, outward-oriented primitive (genus = number of through
//! holes) that the existing Exact Boolean then attaches to the sculpture.
//!
//! Every hole must keep at least the declared `min_wall_mm` of material to the outer outline,
//! to every other hole and, for a recess, above or below its floor. A hole closer than that
//! refuses before any geometry is built; the measured minimum and the offending pair are named.
//!
//! Cap triangulation with holes uses the keyhole ear clipper of the already-pinned
//! `manifold-rust` dependency (`polygon::triangulate_idx`). Its output is not trusted: every
//! returned triangle must be strictly counter-clockwise under a robust orientation predicate,
//! the triangle count must equal V + 2H - 2, the summed area must match the analytic polygon
//! area, and every boundary edge must be used exactly once in loop direction with every interior
//! edge used once in each direction. A triangulation failing any of these refuses.
use super::construct_primitive::{PrimitiveFaceRole, PrimitiveParams, PrimitiveResult};
use super::{Work, cut, edit_error};
use crate::modeller::mesh::{Mesh, ModelError, ModelResult};
use manifold_rust::linalg::Vec2;
use manifold_rust::polygon::triangulate_idx;
use manifold_rust::types::PolyVert;
use robust::{Coord, orient2d};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::mem::size_of;

pub const MAX_HOLES: usize = 32;
pub const MAX_HOLE_VERTICES: usize = 1024;
pub const MAX_TOTAL_HOLE_VERTICES: usize = 4096;
const MAX_HOLE_ID_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoleOpening {
    Bottom,
    Top,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HoleShape {
    /// A regular polygon that circumscribes the declared circle: every point of a circle of
    /// `diameter_mm` at `center_xy_mm` lies inside the hole, so a part of that diameter fits.
    Circle {
        center_xy_mm: [f64; 2],
        diameter_mm: f64,
        segments: u16,
    },
    /// A simple polygon in world millimetres; either winding, no repeated closing point.
    Polygon { outline_xy_mm: Vec<[f64; 2]> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrismHole {
    /// Short name carried into the construct record and the generated-face roles.
    pub id: String,
    pub shape: HoleShape,
    /// Absent: a through hole over the full height. Present: a blind recess of this depth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth_mm: Option<f64>,
    /// Required with `depth_mm`: the face the recess opens at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_at: Option<HoleOpening>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Through,
    Blind(HoleOpening),
}

/// One validated hole: its loop in world millimetres (counter-clockwise), the z of its recess
/// ceiling (blind only) and its exact polygon area.
pub(super) struct HoleLoop {
    kind: Kind,
    points: Vec<[f64; 2]>,
    ceiling_z: f64,
    pub(super) area_mm2: f64,
}

impl HoleLoop {
    pub(super) fn vertex_count(&self) -> usize {
        self.points.len()
    }
}

fn refuse(field: &str, why: impl Into<String>) -> ModelError {
    edit_error("edit_primitive_invalid", field, why, 2)
}

fn wall_refusal(field: &str, why: impl Into<String>) -> ModelError {
    edit_error("edit_construct_hole_wall_below_minimum", field, why, 1)
}

fn numeric(field: &str) -> ModelError {
    edit_error(
        "edit_primitive_unrepresentable",
        field,
        "Requested hole dimensions collapse or lose ordinary f64 resolution at this offset",
        2,
    )
}

fn hole_vertex_count(hole: &PrismHole, index: usize) -> ModelResult<usize> {
    let field = format!("shape.holes[{index}].shape");
    let n = match &hole.shape {
        HoleShape::Circle { segments, .. } => *segments as usize,
        HoleShape::Polygon { outline_xy_mm } => outline_xy_mm.len(),
    };
    if !(3..=MAX_HOLE_VERTICES).contains(&n) {
        return Err(refuse(
            &field,
            format!("A hole needs 3..={MAX_HOLE_VERTICES} vertices or segments"),
        ));
    }
    Ok(n)
}

fn hole_kind(hole: &PrismHole, index: usize) -> ModelResult<Kind> {
    match (hole.depth_mm, hole.open_at) {
        (None, None) => Ok(Kind::Through),
        (Some(_), Some(open)) => Ok(Kind::Blind(open)),
        (Some(_), None) => Err(refuse(
            &format!("shape.holes[{index}].open_at"),
            "A blind recess (depth_mm) must name open_at: bottom or top",
        )),
        (None, Some(_)) => Err(refuse(
            &format!("shape.holes[{index}].depth_mm"),
            "open_at applies only to a blind recess with depth_mm; omit both for a through hole",
        )),
    }
}

/// Exact triangle count of a prism with these holes, validating counts and kinds only.
/// Bottom/top caps each have V + 2H - 2 triangles over the loops that open on that face; each
/// recess ceiling has m - 2; every loop edge contributes two wall triangles.
pub(super) fn face_count(outer: usize, holes: &[PrismHole]) -> ModelResult<usize> {
    if holes.len() > MAX_HOLES {
        return Err(refuse(
            "shape.holes",
            format!("At most {MAX_HOLES} holes"),
        ));
    }
    let mut total_vertices = 0usize;
    let (mut bottom_v, mut bottom_h) = (outer, 0usize);
    let (mut top_v, mut top_h) = (outer, 0usize);
    let mut ceilings = 0usize;
    let mut walls = outer * 2;
    for (i, hole) in holes.iter().enumerate() {
        let m = hole_vertex_count(hole, i)?;
        total_vertices += m;
        walls += 2 * m;
        match hole_kind(hole, i)? {
            Kind::Through => {
                bottom_v += m;
                bottom_h += 1;
                top_v += m;
                top_h += 1;
            }
            Kind::Blind(HoleOpening::Bottom) => {
                bottom_v += m;
                bottom_h += 1;
                ceilings += m - 2;
            }
            Kind::Blind(HoleOpening::Top) => {
                top_v += m;
                top_h += 1;
                ceilings += m - 2;
            }
        }
    }
    if total_vertices > MAX_TOTAL_HOLE_VERTICES {
        return Err(refuse(
            "shape.holes",
            format!("At most {MAX_TOTAL_HOLE_VERTICES} hole vertices in total"),
        ));
    }
    Ok((bottom_v + 2 * bottom_h - 2) + (top_v + 2 * top_h - 2) + ceilings + walls)
}

fn twice_area(p: &[[f64; 2]]) -> f64 {
    let o = p[0];
    let mut sum = 0.0;
    for i in 1..p.len() - 1 {
        let a = [p[i][0] - o[0], p[i][1] - o[1]];
        let b = [p[i + 1][0] - o[0], p[i + 1][1] - o[1]];
        sum += a[0] * b[1] - a[1] * b[0];
    }
    sum
}

fn orient(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    orient2d(
        Coord { x: a[0], y: a[1] },
        Coord { x: b[0], y: b[1] },
        Coord { x: c[0], y: c[1] },
    )
}

/// Even-odd point containment. Boundary contact is caught separately by `segments_meet`.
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

fn point_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1]];
    let len2 = d[0] * d[0] + d[1] * d[1];
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let q = [a[0] + d[0] * t, a[1] + d[1] * t];
    ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt()
}

fn on_segment(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> bool {
    p[0] >= a[0].min(b[0]) && p[0] <= a[0].max(b[0]) && p[1] >= a[1].min(b[1]) && p[1] <= a[1].max(b[1])
}

/// Exact (robust-predicate) test whether two closed segments share any point.
fn segments_meet(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let (o1, o2, o3, o4) = (orient(a, b, c), orient(a, b, d), orient(c, d, a), orient(c, d, b));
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

/// Minimum distance between two segments; zero when they meet.
fn segment_segment(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> f64 {
    if segments_meet(a, b, c, d) {
        return 0.0;
    }
    point_segment(a, c, d)
        .min(point_segment(b, c, d))
        .min(point_segment(c, a, b))
        .min(point_segment(d, a, b))
}

/// Minimum distance between two closed loops, billed per edge pair.
fn loop_distance(p: &[[f64; 2]], q: &[[f64; 2]], work: &mut Work) -> ModelResult<(f64, [f64; 2])> {
    let mut best = (f64::INFINITY, p[0]);
    for i in 0..p.len() {
        work.step(q.len() as u64)?;
        let (a, b) = (p[i], p[(i + 1) % p.len()]);
        for j in 0..q.len() {
            let d = segment_segment(a, b, q[j], q[(j + 1) % q.len()]);
            if d < best.0 {
                best = (d, a);
            }
        }
    }
    Ok(best)
}

fn simple_loop(points: &[[f64; 2]], field: &str, work: &mut Work) -> ModelResult<()> {
    let n = points.len();
    for i in 0..n {
        work.step(1)?;
        let a = points[(i + n - 1) % n];
        let b = points[i];
        let c = points[(i + 1) % n];
        if a == b || b == c {
            return Err(refuse(field, format!("Hole edge at vertex {i} collapses")));
        }
        if orient(a, b, c) == 0.0
            && (((a[0] < b[0] && c[0] < b[0]) || (a[0] > b[0] && c[0] > b[0]))
                || ((a[1] < b[1] && c[1] < b[1]) || (a[1] > b[1] && c[1] > b[1])))
        {
            return Err(refuse(field, format!("Hole outline backtracks at vertex {i}")));
        }
    }
    cut::check_loops(&[points.to_vec()], work).map_err(|e| {
        if e.code == "edit_cut_refused" {
            refuse(field, e.message)
        } else {
            e
        }
    })
}

/// Map, orient and validate every hole against the counter-clockwise outer outline (mm).
/// Wall gates run here, before any primitive vertex is allocated.
pub(super) fn validate(
    outer: &[[f64; 2]],
    holes: &[PrismHole],
    min_wall_mm: Option<f64>,
    z: (f64, f64),
    work: &mut Work,
) -> ModelResult<Vec<HoleLoop>> {
    let min_wall = min_wall_mm.ok_or_else(|| {
        refuse(
            "shape.min_wall_mm",
            "Holes require an explicit min_wall_mm: the least material allowed between a hole and the outline, another hole or a recess floor",
        )
    })?;
    if !min_wall.is_finite() || min_wall <= 0.0 {
        return Err(refuse("shape.min_wall_mm", "min_wall_mm must be finite and positive"));
    }
    let (zmin, zmax) = z;
    let height = zmax - zmin;
    let mut ids: Vec<&str> = Vec::new();
    let mut loops: Vec<HoleLoop> = Vec::new();
    for (i, hole) in holes.iter().enumerate() {
        work.check()?;
        let field = format!("shape.holes[{i}]");
        if hole.id.is_empty()
            || hole.id.len() > MAX_HOLE_ID_BYTES
            || !hole
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            || ids.contains(&hole.id.as_str())
        {
            return Err(refuse(
                &format!("{field}.id"),
                "Hole IDs are unique, nonempty, at most 64 bytes of letters, digits, _, - or .",
            ));
        }
        ids.push(&hole.id);
        let kind = hole_kind(hole, i)?;
        let m = hole_vertex_count(hole, i)?;
        let mut points = Vec::new();
        points
            .try_reserve_exact(m)
            .map_err(|_| numeric(&field))?;
        work.admit((m * size_of::<[f64; 2]>()) as u64)?;
        match &hole.shape {
            HoleShape::Circle {
                center_xy_mm,
                diameter_mm,
                segments,
            } => {
                if !center_xy_mm.iter().all(|v| v.is_finite())
                    || !diameter_mm.is_finite()
                    || *diameter_mm <= 0.0
                {
                    return Err(refuse(
                        &format!("{field}.shape"),
                        "A circle needs a finite centre and positive finite diameter_mm",
                    ));
                }
                let n = *segments as usize;
                // Circumscribed: the apothem equals the declared radius.
                let radius = diameter_mm * 0.5 / (std::f64::consts::PI / n as f64).cos();
                for k in 0..n {
                    work.step(1)?;
                    let angle = std::f64::consts::TAU * (k as f64) / (n as f64);
                    let (s, c) = angle.sin_cos();
                    points.push([center_xy_mm[0] + radius * c, center_xy_mm[1] + radius * s]);
                }
            }
            HoleShape::Polygon { outline_xy_mm } => {
                for p in outline_xy_mm {
                    work.step(1)?;
                    if !p.iter().all(|v| v.is_finite()) {
                        return Err(refuse(
                            &format!("{field}.shape.outline_xy_mm"),
                            "Hole coordinates must be finite millimetres",
                        ));
                    }
                    points.push(*p);
                }
            }
        }
        let area2 = twice_area(&points);
        if !area2.is_finite() || area2 == 0.0 {
            return Err(refuse(
                &format!("{field}.shape"),
                "Hole outline has zero or unrepresentable area",
            ));
        }
        if area2 < 0.0 {
            points[1..].reverse();
        }
        simple_loop(&points, &format!("{field}.shape"), work)?;
        let ceiling_z = match kind {
            Kind::Through => f64::NAN,
            Kind::Blind(open) => {
                let depth = hole.depth_mm.expect("blind hole has depth");
                if !depth.is_finite() || depth <= 0.0 || depth >= height {
                    return Err(refuse(
                        &format!("{field}.depth_mm"),
                        "A recess depth must be positive and less than the base height; omit depth_mm for a through hole",
                    ));
                }
                let floor = height - depth;
                if floor < min_wall {
                    return Err(wall_refusal(
                        &format!("{field}.depth_mm"),
                        format!(
                            "Hole {} leaves {floor} mm of material beyond its {depth} mm recess in a {height} mm base; min_wall_mm is {min_wall}",
                            hole.id
                        ),
                    ));
                }
                let level = match open {
                    HoleOpening::Bottom => zmin + depth,
                    HoleOpening::Top => zmax - depth,
                };
                let actual = match open {
                    HoleOpening::Bottom => level - zmin,
                    HoleOpening::Top => zmax - level,
                };
                if !level.is_finite()
                    || level <= zmin
                    || level >= zmax
                    || ((actual - depth) / depth).abs() > 1.0e-9
                {
                    return Err(numeric(&format!("{field}.depth_mm")));
                }
                level
            }
        };
        // Strictly inside the outer outline, with the declared wall to it.
        for (k, &p) in points.iter().enumerate() {
            work.step(outer.len() as u64)?;
            if !inside(outer, p) {
                return Err(wall_refusal(
                    &format!("{field}.shape"),
                    format!("Hole {} vertex {k} at {p:?} mm lies outside the base outline", hole.id),
                ));
            }
        }
        let (distance, at) = loop_distance(&points, outer, work)?;
        if distance < min_wall {
            return Err(wall_refusal(
                &format!("{field}.shape"),
                format!(
                    "Hole {} comes within {distance} mm of the base outline near {at:?} mm; min_wall_mm is {min_wall}",
                    hole.id
                ),
            ));
        }
        let area_mm2 = twice_area(&points).abs() * 0.5;
        loops.push(HoleLoop {
            kind,
            points,
            ceiling_z,
            area_mm2,
        });
    }
    // Holes are pairwise disjoint in plan, whichever face they open at, with the declared wall.
    for a in 0..loops.len() {
        for b in a + 1..loops.len() {
            work.check()?;
            cut::check_loops(&[loops[a].points.clone(), loops[b].points.clone()], work).map_err(
                |_| {
                    wall_refusal(
                        "shape.holes",
                        format!(
                            "Holes {} and {} touch, cross or nest",
                            holes[a].id, holes[b].id
                        ),
                    )
                },
            )?;
            let (distance, at) = loop_distance(&loops[a].points, &loops[b].points, work)?;
            if distance < min_wall {
                return Err(wall_refusal(
                    "shape.holes",
                    format!(
                        "Holes {} and {} are {distance} mm apart near {at:?} mm; min_wall_mm is {min_wall}",
                        holes[a].id, holes[b].id
                    ),
                ));
            }
        }
    }
    Ok(loops)
}

/// Triangulate one planar face region: the counter-clockwise outer loop with clockwise hole
/// loops (given here counter-clockwise and reversed internally). Indices refer to `index_of`
/// entries. Verified natively; see the module comment.
fn cap(
    loops: &[(&[[f64; 2]], &[u32], bool)],
    expected_area2: f64,
    field: &str,
    work: &mut Work,
) -> ModelResult<Vec<[u32; 3]>> {
    let total: usize = loops.iter().map(|(p, _, _)| p.len()).sum();
    let holes = loops.iter().filter(|(_, _, hole)| *hole).count();
    // The ear clipper's own cost is bounded by its input size; bill a quadratic allowance.
    work.step((total as u64).saturating_mul(total as u64))?;
    work.check()?;
    // Transient maps: vertex lookup and directed-edge counts (three per triangle).
    let map_charge = (total as u64 + 3 * expected_rows(total, holes) as u64) * 64;
    work.admit(map_charge)?;
    let mut by_index: HashMap<u32, [f64; 2]> = HashMap::new();
    let mut polys = Vec::new();
    for (points, indices, hole) in loops {
        let mut poly: Vec<PolyVert> = points
            .iter()
            .zip(indices.iter())
            .map(|(p, &i)| {
                by_index.insert(i, *p);
                PolyVert {
                    pos: Vec2::new(p[0], p[1]),
                    idx: i as i32,
                }
            })
            .collect();
        if *hole {
            poly.reverse();
        }
        polys.push(poly);
    }
    let raw = triangulate_idx(&polys, -1.0, false);
    let expected = expected_rows(total, holes);
    if raw.len() != expected {
        return Err(edit_error(
            "edit_construct_cap_triangulation",
            field,
            format!("Cap triangulation returned {} triangles; a region with {total} vertices and {holes} holes needs {expected}", raw.len()),
            1,
        ));
    }
    let mut out = work.vec::<[u32; 3]>(expected)?;
    let mut area2 = 0.0_f64;
    let mut directed: HashMap<(u32, u32), u8> = HashMap::new();
    for t in &raw {
        work.step(3)?;
        let row = [t.x, t.y, t.z].map(|i| i as u32);
        let p = row.map(|i| by_index.get(&i).copied());
        let [Some(a), Some(b), Some(c)] = p else {
            return Err(edit_error(
                "edit_construct_cap_triangulation",
                field,
                "Cap triangulation named an unknown vertex",
                1,
            ));
        };
        let o = orient(a, b, c);
        if !(o > 0.0) {
            return Err(edit_error(
                "edit_construct_cap_triangulation",
                field,
                format!("Cap triangle {row:?} is not strictly counter-clockwise"),
                1,
            ));
        }
        area2 += o;
        for e in 0..3 {
            *directed.entry((row[e], row[(e + 1) % 3])).or_default() += 1;
        }
        out.push(row);
    }
    // Boundary edges in loop direction (holes reversed) appear exactly once and their
    // reverses never; every other directed edge appears once and is paired by its reverse.
    let mut boundary: std::collections::HashSet<(u32, u32)> = std::collections::HashSet::new();
    for (points, indices, hole) in loops {
        let n = points.len();
        for k in 0..n {
            work.step(1)?;
            let (a, b) = if *hole {
                (indices[(k + 1) % n], indices[k])
            } else {
                (indices[k], indices[(k + 1) % n])
            };
            if directed.get(&(a, b)) != Some(&1) || directed.contains_key(&(b, a)) {
                return Err(edit_error(
                    "edit_construct_cap_triangulation",
                    field,
                    format!("Cap boundary edge {a}->{b} is not covered exactly once"),
                    1,
                ));
            }
            boundary.insert((a, b));
        }
    }
    for (&(a, b), &count) in &directed {
        work.step(1)?;
        if count != 1 || (!boundary.contains(&(a, b)) && directed.get(&(b, a)) != Some(&1)) {
            return Err(edit_error(
                "edit_construct_cap_triangulation",
                field,
                format!("Cap edge {a}->{b} is used {count} times or is unpaired"),
                1,
            ));
        }
    }
    drop(directed);
    drop(by_index);
    work.release(map_charge);
    let tolerance = 1.0e-9 * expected_area2.abs().max(1.0);
    if !((area2 - expected_area2).abs() <= tolerance) {
        return Err(edit_error(
            "edit_construct_cap_triangulation",
            field,
            format!("Cap triangles cover {} mm2; the region is {} mm2", area2 * 0.5, expected_area2 * 0.5),
            1,
        ));
    }
    Ok(out)
}

fn expected_rows(total: usize, holes: usize) -> usize {
    total + 2 * holes - 2
}

/// Build the closed holed prism. `outer` is the validated counter-clockwise outline (mm) and
/// `outer_twice_area` its doubled area. Returns the primitive and the analytic volume.
pub(super) fn build(
    params: &PrimitiveParams,
    outer: &[[f64; 2]],
    outer_twice_area: f64,
    holes: &[HoleLoop],
    z: (f64, f64),
    face_count: usize,
    work: &mut Work,
) -> ModelResult<PrimitiveResult> {
    let (zmin, zmax) = z;
    let height = zmax - zmin;
    let n = outer.len();
    // Vertex layout: outer bottom, outer top, then per hole its lower loop and upper loop.
    let hole_vertices: usize = holes.iter().map(|h| h.points.len()).sum();
    let vertex_count = 2 * (n + hole_vertices);
    let mut positions = work.vec::<[f64; 3]>(vertex_count)?;
    for &[x, y] in outer {
        positions.push([x, y, zmin]);
    }
    for &[x, y] in outer {
        positions.push([x, y, zmax]);
    }
    let mut starts = Vec::with_capacity(holes.len());
    for hole in holes {
        let (low, high) = match hole.kind {
            Kind::Through => (zmin, zmax),
            Kind::Blind(HoleOpening::Bottom) => (zmin, hole.ceiling_z),
            Kind::Blind(HoleOpening::Top) => (hole.ceiling_z, zmax),
        };
        starts.push(positions.len() as u32);
        for &[x, y] in &hole.points {
            positions.push([x, y, low]);
        }
        for &[x, y] in &hole.points {
            positions.push([x, y, high]);
        }
    }
    let outer_bottom: Vec<u32> = (0..n as u32).collect();
    let outer_top: Vec<u32> = (n as u32..2 * n as u32).collect();
    let lower = |k: usize| -> Vec<u32> {
        (0..holes[k].points.len() as u32).map(|i| starts[k] + i).collect()
    };
    let upper = |k: usize| -> Vec<u32> {
        let m = holes[k].points.len() as u32;
        (0..m).map(|i| starts[k] + m + i).collect()
    };
    let mut triangles = work.vec::<[u32; 3]>(face_count)?;
    let mut face_roles = work.vec::<PrimitiveFaceRole>(face_count)?;
    let mut face_materials = work.vec::<Option<u32>>(face_count)?;
    let mut push = |row: [u32; 3], role: PrimitiveFaceRole| {
        triangles.push(row);
        face_roles.push(role);
        face_materials.push(params.material);
    };

    // Bottom cap: the outer loop with every hole that opens at the bottom.
    let bottom_holes: Vec<usize> = (0..holes.len())
        .filter(|&k| matches!(holes[k].kind, Kind::Through | Kind::Blind(HoleOpening::Bottom)))
        .collect();
    let top_holes: Vec<usize> = (0..holes.len())
        .filter(|&k| matches!(holes[k].kind, Kind::Through | Kind::Blind(HoleOpening::Top)))
        .collect();
    let lowers: Vec<Vec<u32>> = (0..holes.len()).map(lower).collect();
    let uppers: Vec<Vec<u32>> = (0..holes.len()).map(upper).collect();
    for (face, cap_holes, outer_idx, hole_idx) in [
        ("bottom", &bottom_holes, &outer_bottom, &lowers),
        ("top", &top_holes, &outer_top, &uppers),
    ] {
        let mut region: Vec<(&[[f64; 2]], &[u32], bool)> = vec![(outer, outer_idx.as_slice(), false)];
        let mut area2 = outer_twice_area;
        for &k in cap_holes.iter() {
            region.push((holes[k].points.as_slice(), hole_idx[k].as_slice(), true));
            area2 -= holes[k].area_mm2 * 2.0;
        }
        let rows = cap(&region, area2, &format!("shape.holes.{face}_cap"), work)?;
        for (s, row) in rows.iter().enumerate() {
            let segment = s as u16;
            if face == "bottom" {
                push([row[2], row[1], row[0]], PrimitiveFaceRole::Bottom { segment });
            } else {
                push(*row, PrimitiveFaceRole::Top { segment });
            }
        }
        work.release((rows.capacity() * size_of::<[u32; 3]>()) as u64);
    }
    // Recess ceilings: the hole region at the recess level, facing the open side.
    for (k, hole) in holes.iter().enumerate() {
        let Kind::Blind(open) = hole.kind else { continue };
        let idx = match open {
            HoleOpening::Bottom => &uppers[k],
            HoleOpening::Top => &lowers[k],
        };
        let rows = cap(
            &[(hole.points.as_slice(), idx.as_slice(), false)],
            hole.area_mm2 * 2.0,
            &format!("shape.holes[{k}].ceiling"),
            work,
        )?;
        for (s, row) in rows.iter().enumerate() {
            let role = PrimitiveFaceRole::HoleCeiling {
                hole: k as u16,
                segment: s as u16,
            };
            match open {
                // Material is above a bottom recess: its ceiling faces down into the recess.
                HoleOpening::Bottom => push([row[2], row[1], row[0]], role),
                HoleOpening::Top => push(*row, role),
            }
        }
        work.release((rows.capacity() * size_of::<[u32; 3]>()) as u64);
    }
    // Outer walls face out; hole walls face into the hole.
    for i in 0..n {
        let j = (i + 1) % n;
        let segment = i as u16;
        let (a, b, ta, tb) = (i as u32, j as u32, (n + i) as u32, (n + j) as u32);
        push([a, b, tb], PrimitiveFaceRole::Side { segment });
        push([a, tb, ta], PrimitiveFaceRole::Side { segment });
    }
    for (k, hole) in holes.iter().enumerate() {
        let m = hole.points.len();
        for i in 0..m {
            let j = (i + 1) % m;
            let role = PrimitiveFaceRole::HoleWall {
                hole: k as u16,
                segment: i as u16,
            };
            let (a, b, ta, tb) = (lowers[k][i], lowers[k][j], uppers[k][i], uppers[k][j]);
            push([b, a, ta], role);
            push([b, ta, tb], role);
        }
    }
    if triangles.len() != face_count {
        return Err(numeric("shape.holes"));
    }
    let mut volume = outer_twice_area * 0.5 * height;
    for hole in holes {
        let depth = match hole.kind {
            Kind::Through => height,
            Kind::Blind(HoleOpening::Bottom) => hole.ceiling_z - zmin,
            Kind::Blind(HoleOpening::Top) => zmax - hole.ceiling_z,
        };
        volume -= hole.area_mm2 * depth;
    }
    if !volume.is_finite() || volume <= 0.0 {
        return Err(numeric("volume"));
    }
    let mut observed = [[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]];
    for p in &positions {
        work.step(1)?;
        for axis in 0..3 {
            observed[0][axis] = observed[0][axis].min(p[axis]);
            observed[1][axis] = observed[1][axis].max(p[axis]);
        }
    }
    work.admit(params.id.len() as u64)?;
    Ok(PrimitiveResult {
        mesh: Mesh {
            id: params.id.clone(),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials,
        },
        face_roles,
        bounds_mm: observed,
        polygon_volume_mm3: volume,
    })
}

#[cfg(test)]
mod tests {
    use super::super::construct_kernel::{ConstructOp, KernelLimits, construct_mesh};
    use super::super::construct_primitive::{
        PrimitiveShape, construct_primitive, primitive_face_count,
    };
    use super::super::{EditLimits, FaceOrigin, GeneratedRole};
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn work() -> Work {
        Work::new(&EditLimits::default()).unwrap()
    }
    fn square() -> Vec<[f64; 2]> {
        vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
    }
    fn circle(id: &str, c: [f64; 2], d: f64, segments: u16) -> PrismHole {
        PrismHole {
            id: id.into(),
            shape: HoleShape::Circle {
                center_xy_mm: c,
                diameter_mm: d,
                segments,
            },
            depth_mm: None,
            open_at: None,
        }
    }
    fn rect(id: &str, lo: [f64; 2], hi: [f64; 2]) -> PrismHole {
        PrismHole {
            id: id.into(),
            shape: HoleShape::Polygon {
                outline_xy_mm: vec![[lo[0], lo[1]], [lo[0], hi[1]], [hi[0], hi[1]], [hi[0], lo[1]]],
            },
            depth_mm: None,
            open_at: None,
        }
    }
    fn blind(mut hole: PrismHole, depth: f64, open: HoleOpening) -> PrismHole {
        hole.depth_mm = Some(depth);
        hole.open_at = Some(open);
        hole
    }
    /// A 20 x 12 x 3 mm base centred at the origin from z=0, with the given holes.
    fn base(holes: Vec<PrismHole>, min_wall: Option<f64>) -> PrimitiveParams {
        PrimitiveParams {
            id: "holed".into(),
            shape: PrimitiveShape::PolygonPrism {
                outline_uv: square(),
                holes,
                min_wall_mm: min_wall,
            },
            center_xy_mm: [0.0, 0.0],
            z_min_mm: 0.0,
            width_mm: 20.0,
            depth_mm: 12.0,
            height_mm: 3.0,
            material: None,
        }
    }
    fn circle_area(d: f64, n: usize) -> f64 {
        // Circumscribed regular polygon: apothem d/2.
        n as f64 * (d * 0.5).powi(2) * (std::f64::consts::PI / n as f64).tan()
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
    /// Independent oracle: signed volume, directed-edge closure and Euler characteristic,
    /// computed from returned coordinates only.
    fn closed_volume_euler(mesh: &Mesh) -> (f64, i64) {
        let key = |p: [f64; 3]| p.map(|x| (x + 0.0).to_bits());
        let mut uses: BTreeMap<([u64; 3], [u64; 3]), i32> = BTreeMap::new();
        let mut vertices = BTreeSet::new();
        let mut volume = 0.0;
        for row in &mesh.triangles {
            let p = row.map(|i| mesh.positions[i as usize]);
            volume += p[0][0] * (p[1][1] * p[2][2] - p[1][2] * p[2][1])
                - p[0][1] * (p[1][0] * p[2][2] - p[1][2] * p[2][0])
                + p[0][2] * (p[1][0] * p[2][1] - p[1][1] * p[2][0]);
            for e in 0..3 {
                let (a, b) = (key(p[e]), key(p[(e + 1) % 3]));
                vertices.insert(a);
                *uses.entry((a, b)).or_default() += 1;
            }
        }
        for (&(a, b), &n) in &uses {
            assert_eq!(n, 1, "directed edge used {n} times");
            assert_eq!(uses.get(&(b, a)), Some(&1), "unpaired edge");
        }
        let edges = uses.len() as i64 / 2;
        (
            volume / 6.0,
            vertices.len() as i64 - edges + mesh.triangles.len() as i64,
        )
    }

    #[test]
    fn two_holes_and_a_recess_are_closed_with_analytic_volume_and_genus() {
        let holes = vec![
            circle("bolt", [-6.0, 0.0], 4.0, 32),
            rect("slot", [3.0, -2.0], [6.0, 2.0]),
            blind(circle("magnet", [0.0, 0.0], 3.0, 24), 1.0, HoleOpening::Bottom),
        ];
        let params = base(holes, Some(1.0));
        let result = construct_primitive(&params, 1, &mut work()).unwrap();
        assert_eq!(result.mesh.triangles.len(), primitive_face_count(&params).unwrap());
        let (volume, euler) = closed_volume_euler(&result.mesh);
        // Two through holes: genus 2, Euler 2 - 2g = -2. The recess does not change genus.
        assert_eq!(euler, -2);
        let expected = 20.0 * 12.0 * 3.0 - circle_area(4.0, 32) * 3.0 - 12.0 * 3.0
            - circle_area(3.0, 24) * 1.0;
        assert!((volume - expected).abs() < 1e-9 * expected, "{volume} vs {expected}");
        assert!((result.polygon_volume_mm3 - expected).abs() < 1e-9 * expected);
        // Normals by role: bottom down, top up, a bottom-recess ceiling faces down at z=1.
        let mut ceilings = 0;
        for (face, row) in result.mesh.triangles.iter().enumerate() {
            let p = row.map(|i| result.mesh.positions[i as usize]);
            let n = cross(sub(p[1], p[0]), sub(p[2], p[0]));
            match result.face_roles[face] {
                PrimitiveFaceRole::Bottom { .. } => assert!(n[2] < 0.0 && p[0][2] == 0.0),
                PrimitiveFaceRole::Top { .. } => assert!(n[2] > 0.0 && p[0][2] == 3.0),
                PrimitiveFaceRole::HoleCeiling { hole, .. } => {
                    assert_eq!(hole, 2);
                    assert!(n[2] < 0.0 && p.iter().all(|q| q[2] == 1.0));
                    ceilings += 1;
                }
                PrimitiveFaceRole::HoleWall { hole, .. } => {
                    assert_eq!(n[2], 0.0);
                    // Faces into the hole: towards the hole centre.
                    let c = [[-6.0, 0.0], [4.5, 0.0], [0.0, 0.0]][hole as usize];
                    let m = [(p[0][0] + p[1][0] + p[2][0]) / 3.0, (p[0][1] + p[1][1] + p[2][1]) / 3.0];
                    assert!(n[0] * (c[0] - m[0]) + n[1] * (c[1] - m[1]) > 0.0);
                }
                PrimitiveFaceRole::Side { .. } => assert_eq!(n[2], 0.0),
            }
        }
        assert_eq!(ceilings, 22);
        // The declared magnet circle fits: every hole edge is at least d/2 from its centre.
        let mut apothem = f64::INFINITY;
        for row in &result.mesh.triangles {
            for e in 0..3 {
                let a = result.mesh.positions[row[e] as usize];
                let b = result.mesh.positions[row[(e + 1) % 3] as usize];
                if a[2] == 0.0 && b[2] == 0.0 && a[0].hypot(a[1]) < 2.0 && b[0].hypot(b[1]) < 2.0 {
                    apothem = apothem.min(point_segment([0.0, 0.0], [a[0], a[1]], [b[0], b[1]]));
                }
            }
        }
        assert!((apothem - 1.5).abs() < 1e-12, "{apothem}");
        // Deterministic: an identical request yields identical bytes.
        let again = construct_primitive(&params, 1, &mut work()).unwrap();
        assert_eq!(again.mesh, result.mesh);
    }

    #[test]
    fn top_recess_and_clockwise_hole_are_equivalent_closed_solids() {
        let mut cw = rect("slot", [3.0, -2.0], [6.0, 2.0]);
        let HoleShape::Polygon { outline_xy_mm } = &mut cw.shape else { unreachable!() };
        outline_xy_mm.reverse();
        let params = base(
            vec![cw, blind(rect("pocket", [-6.0, -2.0], [-2.0, 2.0]), 2.0, HoleOpening::Top)],
            Some(1.0),
        );
        let result = construct_primitive(&params, 1, &mut work()).unwrap();
        let (volume, euler) = closed_volume_euler(&result.mesh);
        assert_eq!(euler, 0);
        let expected = 720.0 - 12.0 * 3.0 - 16.0 * 2.0;
        assert!((volume - expected).abs() < 1e-9 * expected);
    }

    fn refusal(params: &PrimitiveParams) -> (String, String, i32) {
        let mut w = work();
        let error = construct_primitive(params, 1, &mut w).err().expect("must refuse");
        assert_eq!(w.resident_bytes(), 0, "a refusal leaves nothing admitted");
        (error.code, error.field.unwrap_or_default(), error.exit_code)
    }

    #[test]
    fn walls_below_the_declared_minimum_refuse_with_the_measured_gap() {
        let wall = "edit_construct_hole_wall_below_minimum";
        // 0.5 mm to the outline edge at x = 10.
        let near_edge = base(vec![circle("m", [8.5, 0.0], 2.0, 32)], Some(1.0));
        let (code, _, exit) = refusal(&near_edge);
        assert_eq!((code.as_str(), exit), (wall, 1));
        let ok = base(vec![circle("m", [7.9, 0.0], 2.0, 32)], Some(1.0));
        assert!(construct_primitive(&ok, 1, &mut work()).is_ok(), "1.1 mm wall passes");
        // Two holes 0.6 mm apart.
        let close = base(
            vec![rect("a", [-3.0, -1.0], [-0.3, 1.0]), rect("b", [0.3, -1.0], [3.0, 1.0])],
            Some(1.0),
        );
        let (code, field, _) = refusal(&close);
        assert_eq!((code.as_str(), field.as_str()), (wall, "shape.holes"));
        // A 2.5 mm recess in a 3 mm base leaves 0.5 mm.
        let thin = base(vec![blind(circle("m", [0.0, 0.0], 3.0, 24), 2.5, HoleOpening::Bottom)], Some(1.0));
        let (code, field, _) = refusal(&thin);
        assert_eq!((code.as_str(), field.as_str()), (wall, "shape.holes[0].depth_mm"));
        // Crossing the outline, lying outside it, and nesting refuse.
        for holes in [
            vec![rect("x", [8.0, -1.0], [12.0, 1.0])],
            vec![rect("x", [12.0, -1.0], [14.0, 1.0])],
            vec![rect("a", [-4.0, -4.0], [4.0, 4.0]), rect("b", [-1.0, -1.0], [1.0, 1.0])],
        ] {
            let (code, _, exit) = refusal(&base(holes, Some(0.1)));
            assert_eq!((code.as_str(), exit), (wall, 1));
        }
    }

    #[test]
    fn hole_declarations_refuse_when_incomplete_or_malformed() {
        let invalid = "edit_primitive_invalid";
        let cases = [
            base(vec![circle("m", [0.0, 0.0], 2.0, 32)], None),
            base(vec![], Some(1.0)),
            base(vec![circle("m", [0.0, 0.0], 2.0, 2)], Some(1.0)),
            base(vec![circle("m", [0.0, 0.0], -2.0, 32)], Some(1.0)),
            base(vec![circle("m", [0.0, 0.0], 2.0, 32)], Some(0.0)),
            base(vec![circle("m", [-5.0, 0.0], 2.0, 32), circle("m", [5.0, 0.0], 2.0, 32)], Some(1.0)),
            base(vec![blind(circle("m", [0.0, 0.0], 2.0, 32), 3.0, HoleOpening::Bottom)], Some(0.1)),
            base(
                vec![PrismHole {
                    open_at: Some(HoleOpening::Bottom),
                    ..circle("m", [0.0, 0.0], 2.0, 32)
                }],
                Some(1.0),
            ),
            base(
                vec![PrismHole {
                    depth_mm: Some(1.0),
                    ..circle("m", [0.0, 0.0], 2.0, 32)
                }],
                Some(1.0),
            ),
            base(
                vec![PrismHole {
                    shape: HoleShape::Polygon {
                        outline_xy_mm: vec![[0.0, 0.0], [2.0, 2.0], [2.0, 0.0], [0.0, 2.0]],
                    },
                    ..circle("bowtie", [0.0, 0.0], 2.0, 32)
                }],
                Some(0.5),
            ),
        ];
        for (i, params) in cases.iter().enumerate() {
            let (code, _, exit) = refusal(params);
            assert_eq!((code.as_str(), exit), (invalid, 2), "case {i}");
        }
        // Strict JSON: unknown hole fields are rejected.
        let parsed: Result<PrismHole, _> = serde_json::from_value(serde_json::json!(
            {"id":"m","shape":{"kind":"circle","center_xy_mm":[0,0],"diameter_mm":2,"segments":8},"radius":1}));
        assert!(parsed.is_err());
        // A prism without holes keeps its pre-existing serialized form (replay digests).
        let plain = base(vec![], None);
        let text = serde_json::to_string(&plain.shape).unwrap();
        assert!(!text.contains("holes") && !text.contains("min_wall"), "{text}");
    }

    #[test]
    fn holed_base_attaches_by_exact_boolean_with_analytic_volume_and_traceable_hole_faces() {
        // Closed unit cube on the base top; the base keeps a through hole and an underside recess
        // clear of the cube footprint.
        let cube = PrimitiveParams {
            id: "source".into(),
            shape: PrimitiveShape::Box,
            center_xy_mm: [0.5, 0.5],
            z_min_mm: 0.0,
            width_mm: 1.0,
            depth_mm: 1.0,
            height_mm: 1.0,
            material: Some(0),
        };
        let source = construct_primitive(&cube, 1, &mut work()).unwrap().mesh;
        let holes = vec![
            circle("bolt", [-1.2, 0.5], 1.0, 16),
            blind(rect("magnet", [2.0, 0.0], [3.0, 1.0]), 0.5, HoleOpening::Bottom),
        ];
        let base = PrimitiveParams {
            id: "base".into(),
            shape: PrimitiveShape::PolygonPrism {
                outline_uv: square(),
                holes,
                min_wall_mm: Some(0.4),
            },
            center_xy_mm: [0.5, 0.5],
            z_min_mm: -1.0,
            width_mm: 6.0,
            depth_mm: 4.0,
            height_mm: 1.0,
            material: Some(0),
        };
        let out = construct_mesh(&source, &base, 1, ConstructOp::Union, &KernelLimits::default(), &mut work())
            .unwrap();
        let expected = 24.0 - circle_area(1.0, 16) - 0.5 + 1.0;
        assert!((out.report.output_signed_volume_mm3 - expected).abs() < 1e-9, "{}", out.report.output_signed_volume_mm3);
        let (volume, euler) = closed_volume_euler(&out.mesh);
        assert!((volume - expected).abs() < 1e-9);
        assert_eq!(euler, 0, "one through hole: genus 1");
        // Generated faces trace back to the hole walls and the recess ceiling of the primitive.
        let primitive = construct_primitive(&base, 1, &mut work()).unwrap();
        let mut walls = BTreeSet::new();
        let mut ceiling = 0;
        for g in &out.generated_face_sources {
            match primitive.face_roles[g.primitive_face as usize] {
                PrimitiveFaceRole::HoleWall { hole, .. } => {
                    assert_eq!(g.role, GeneratedRole::Wall);
                    walls.insert(hole);
                }
                PrimitiveFaceRole::HoleCeiling { hole, .. } => {
                    assert_eq!((g.role, hole), (GeneratedRole::Cap, 1));
                    ceiling += 1;
                }
                _ => {}
            }
        }
        assert_eq!(walls, BTreeSet::from([0, 1]));
        assert!(ceiling >= 2);
        assert!(out.faces.iter().any(|f| matches!(f, FaceOrigin::Unchanged { .. })));
    }
}
