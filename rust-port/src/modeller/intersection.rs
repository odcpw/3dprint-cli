//! Bounded triangle intersections over the shared world-space BVH.
//! Robust predicate signs classify represented f64 geometry. Contacts, degeneracies and
//! arithmetic outside the predicate's supported exponent range remain explicitly unresolved.
use super::{
    mesh::ModelResult,
    spatial::{
        Aabb, FaceRef, Interval, SpatialIndex, SpatialLimits, Work, WorldTriangle, cross_interval,
        difference, dot_interval, failure,
    },
};
use serde::{Deserialize, Serialize};
use std::mem::size_of;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntersectionScope {
    AllObjects,
    WithinObjects,
    CrossObjects,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntersectionStatus {
    Completed,
    Failed,
    Unchecked,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairKind {
    Disjoint,
    SharedBoundary,
    ProperCrossing,
    CoplanarOverlap,
    Contact,
    Unresolved,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairClassification {
    pub kind: PairKind,
    pub reason: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntersectionPair {
    pub first: FaceRef,
    pub second: FaceRef,
    pub kind: PairKind,
    pub reason: Option<String>,
    /// World millimetres: a rounded point on both triangles where one triangle's edge meets
    /// the other (crossings), else the centre of their bounding-box overlap. A locator for
    /// windows and views, not an exact witness; classification never uses it.
    #[serde(default)]
    pub location_mm: Option<[f64; 3]>,
    /// World millimetres: the overlap of the two triangles' bounding boxes, `[lo, hi]`.
    #[serde(default)]
    pub bbox_mm: Option<[[f64; 3]; 2]>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IntersectionOptions {
    pub limits: SpatialLimits,
    pub scope: IntersectionScope,
    pub contact_tolerance_mm: f64,
    pub max_examples: usize,
}
impl Default for IntersectionOptions {
    fn default() -> Self {
        Self {
            limits: SpatialLimits::default(),
            scope: IntersectionScope::AllObjects,
            contact_tolerance_mm: 1e-7,
            max_examples: 64,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntersectionReport {
    pub status: IntersectionStatus,
    pub scope: IntersectionScope,
    pub triangle_count: usize,
    pub candidate_tests: u64,
    pub node_visits: u64,
    pub intersecting_pairs: u64,
    pub unresolved_pairs: u64,
    pub shared_boundary_pairs: u64,
    pub examples: Vec<IntersectionPair>,
    pub examples_truncated: bool,
    pub coverage_complete: bool,
    pub stop_reason: Option<String>,
}
fn result(kind: PairKind) -> PairClassification {
    PairClassification { kind, reason: None }
}
fn unresolved(reason: &str) -> PairClassification {
    PairClassification {
        kind: PairKind::Unresolved,
        reason: Some(reason.into()),
    }
}
fn contact(reason: &str) -> PairClassification {
    PairClassification {
        kind: PairKind::Contact,
        reason: Some(reason.into()),
    }
}
fn valid_tolerance(t: f64) -> ModelResult<()> {
    if !t.is_finite() || t < 0. {
        return Err(failure(
            "spatial_invalid_input",
            "contact_tolerance_mm",
            "Contact tolerance must be finite and nonnegative",
        ));
    }
    Ok(())
}
/// Budget/cancellation during enumeration returns an incomplete report, never a clear result.
/// Invalid options remain errors. The index is shared with picking and is not cloned.
pub fn check_intersections(
    index: &SpatialIndex,
    options: &IntersectionOptions,
) -> ModelResult<IntersectionReport> {
    valid_tolerance(options.contact_tolerance_mm)?;
    let mut report = IntersectionReport {
        status: IntersectionStatus::Unchecked,
        scope: options.scope,
        triangle_count: index.triangles().len(),
        candidate_tests: 0,
        node_visits: 0,
        intersecting_pairs: 0,
        unresolved_pairs: 0,
        shared_boundary_pairs: 0,
        examples: Vec::new(),
        examples_truncated: false,
        coverage_complete: false,
        stop_reason: None,
    };
    let mut work = match Work::new(&options.limits) {
        Ok(w) => w,
        Err(e) if e.code == "spatial_budget_exceeded" || e.code == "spatial_cancelled" => {
            report.stop_reason = Some(e.to_string());
            return Ok(report);
        }
        Err(e) => return Err(e),
    };
    // Include bounded reason strings in the example allowance. They are fixed kernel messages,
    // never input-sized strings. Allocation is lazy, after BVH query preflight validates bytes.
    let extra = options
        .max_examples
        .checked_mul(size_of::<IntersectionPair>() + 256)
        .and_then(|n| u64::try_from(n).ok());
    let Some(extra) = extra else {
        report.stop_reason = Some("spatial_budget_exceeded: example byte count overflow".into());
        return Ok(report);
    };
    let visited = index.visit_pairs(options.contact_tolerance_mm, &mut work, extra, |a, b| {
        let same_object = a.face.object == b.face.object;
        if (options.scope == IntersectionScope::WithinObjects && !same_object)
            || (options.scope == IntersectionScope::CrossObjects && same_object)
        {
            return Ok(());
        }
        let classification = classify_pair(a, b, options.contact_tolerance_mm)?;
        match classification.kind {
            PairKind::Disjoint => return Ok(()),
            PairKind::SharedBoundary => {
                report.shared_boundary_pairs += 1;
                return Ok(());
            }
            PairKind::ProperCrossing | PairKind::CoplanarOverlap => report.intersecting_pairs += 1,
            PairKind::Contact | PairKind::Unresolved => report.unresolved_pairs += 1,
        }
        if report.examples.len() < options.max_examples {
            if report.examples.capacity() == 0 {
                report
                    .examples
                    .try_reserve_exact(options.max_examples)
                    .map_err(|_| {
                        failure(
                            "spatial_budget_exceeded",
                            "max_bytes",
                            "Cannot allocate bounded intersection examples",
                        )
                    })?;
            }
            let (location_mm, bbox_mm) = locate_pair(a, b);
            report.examples.push(IntersectionPair {
                first: a.face,
                second: b.face,
                kind: classification.kind,
                reason: classification.reason,
                location_mm: Some(location_mm),
                bbox_mm: Some(bbox_mm),
            });
        } else {
            report.examples_truncated = true;
        }
        Ok(())
    });
    report.candidate_tests = work.candidates;
    report.node_visits = work.nodes;
    match visited {
        Ok(()) => report.coverage_complete = true,
        Err(e) if e.code == "spatial_budget_exceeded" || e.code == "spatial_cancelled" => {
            report.stop_reason = Some(e.to_string())
        }
        Err(e) => return Err(e),
    }
    report.status = if report.intersecting_pairs > 0 {
        IntersectionStatus::Failed
    } else if !report.coverage_complete || report.unresolved_pairs > 0 {
        IntersectionStatus::Unchecked
    } else {
        IntersectionStatus::Completed
    };
    Ok(report)
}
/// Rounded locator for a reported pair (never used to classify): the first point where an edge
/// of one triangle meets the other triangle within a relative tolerance, else the centre of
/// the two bounding boxes' overlap (their union when they only touch within tolerance).
pub fn locate_pair(a: &WorldTriangle, b: &WorldTriangle) -> ([f64; 3], [[f64; 3]; 2]) {
    let bounds = |t: &[[f64; 3]; 3]| {
        let mut lo = t[0];
        let mut hi = t[0];
        for p in &t[1..] {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        (lo, hi)
    };
    let (alo, ahi) = bounds(&a.positions);
    let (blo, bhi) = bounds(&b.positions);
    let mut lo = [0.0; 3];
    let mut hi = [0.0; 3];
    for k in 0..3 {
        lo[k] = alo[k].max(blo[k]);
        hi[k] = ahi[k].min(bhi[k]);
        if lo[k] > hi[k] {
            // Touching within tolerance only: report the gap between them instead.
            std::mem::swap(&mut lo[k], &mut hi[k]);
        }
    }
    let centre = [0, 1, 2].map(|k| 0.5 * (lo[k] + hi[k]));
    let witness = edge_hit(&a.positions, &b.positions).or_else(|| edge_hit(&b.positions, &a.positions));
    (witness.unwrap_or(centre), [lo, hi])
}
fn edge_hit(t: &[[f64; 3]; 3], u: &[[f64; 3]; 3]) -> Option<[f64; 3]> {
    let sub = |p: [f64; 3], q: [f64; 3]| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
    let dot = |p: [f64; 3], q: [f64; 3]| p[0] * q[0] + p[1] * q[1] + p[2] * q[2];
    let cross = |p: [f64; 3], q: [f64; 3]| {
        [
            p[1] * q[2] - p[2] * q[1],
            p[2] * q[0] - p[0] * q[2],
            p[0] * q[1] - p[1] * q[0],
        ]
    };
    let (e1, e2) = (sub(u[1], u[0]), sub(u[2], u[0]));
    let n = cross(e1, e2);
    let area2 = dot(n, n);
    if !(area2 > 0.0) {
        return None;
    }
    for i in 0..3 {
        let (p, q) = (t[i], t[(i + 1) % 3]);
        let (dp, dq) = (dot(n, sub(p, u[0])), dot(n, sub(q, u[0])));
        if dp == dq || (dp > 0.0 && dq > 0.0) || (dp < 0.0 && dq < 0.0) {
            continue;
        }
        let s = dp / (dp - dq);
        let x = [0, 1, 2].map(|k| p[k] + s * (q[k] - p[k]));
        let w = sub(x, u[0]);
        let (d11, d12, d22) = (dot(e1, e1), dot(e1, e2), dot(e2, e2));
        let (w1, w2) = (dot(w, e1), dot(w, e2));
        let det = d11 * d22 - d12 * d12;
        if !(det > 0.0) {
            continue;
        }
        let beta = (d22 * w1 - d12 * w2) / det;
        let gamma = (d11 * w2 - d12 * w1) / det;
        let slack = 1e-9;
        if beta >= -slack && gamma >= -slack && beta + gamma <= 1.0 + slack {
            return Some(x);
        }
    }
    None
}
fn coord(p: [f64; 3]) -> robust::Coord3D<f64> {
    robust::Coord3D {
        x: p[0],
        y: p[1],
        z: p[2],
    }
}
fn plane(t: [[f64; 3]; 3], p: [f64; 3]) -> f64 {
    robust::orient3d(coord(t[0]), coord(t[1]), coord(t[2]), coord(p))
}
fn o2(a: [f64; 3], b: [f64; 3], c: [f64; 3], drop: usize) -> f64 {
    let p = |v: [f64; 3]| robust::Coord {
        x: v[(drop + 1) % 3],
        y: v[(drop + 2) % 3],
    };
    robust::orient2d(p(a), p(b), p(c))
}
fn projection(t: [[f64; 3]; 3]) -> Option<usize> {
    (0..3)
        .filter(|&d| o2(t[0], t[1], t[2], d) != 0.)
        .max_by(|&a, &b| {
            o2(t[0], t[1], t[2], a)
                .abs()
                .total_cmp(&o2(t[0], t[1], t[2], b).abs())
        })
}
fn opposite(a: f64, b: f64) -> bool {
    (a < 0. && b > 0.) || (a > 0. && b < 0.)
}
fn same_strict_side(v: [f64; 3]) -> bool {
    v.iter().all(|v| *v > 0.) || v.iter().all(|v| *v < 0.)
}
fn all_same_or_zero(v: [f64; 3]) -> bool {
    v.iter().all(|v| *v >= 0.) || v.iter().all(|v| *v <= 0.)
}
fn inside(p: [f64; 3], t: [[f64; 3]; 3], d: usize) -> (bool, bool) {
    let s = [
        o2(t[0], t[1], p, d),
        o2(t[1], t[2], p, d),
        o2(t[2], t[0], p, d),
    ];
    (all_same_or_zero(s), same_strict_side(s))
}
fn on_segment(p: [f64; 3], a: [f64; 3], b: [f64; 3], d: usize) -> bool {
    o2(a, b, p, d) == 0.
        && (0..3)
            .filter(|&k| k != d)
            .all(|k| p[k] >= a[k].min(b[k]) && p[k] <= a[k].max(b[k]))
}
fn proper_segment_cross(a: [f64; 3], b: [f64; 3], c: [f64; 3], d: [f64; 3], drop: usize) -> bool {
    opposite(o2(a, b, c, drop), o2(a, b, d, drop)) && opposite(o2(c, d, a, drop), o2(c, d, b, drop))
}
fn numerical_domain(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> bool {
    // Shewchuk expansions assume no floating overflow/underflow. Bound input exponents and
    // nonzero represented differences well inside f64's range before cubic determinants.
    // These are arithmetic-domain guards, not millimetre contact/repair thresholds.
    let hi = 2.0f64.powi(200);
    let lo = 2.0f64.powi(-200);
    let p = [a[0], a[1], a[2], b[0], b[1], b[2]];
    if p.iter().flatten().any(|v| v.abs() > hi) {
        return false;
    }
    for i in 0..6 {
        for j in i + 1..6 {
            for k in 0..3 {
                let d = (p[i][k] - p[j][k]).abs();
                if d != 0. && d < lo {
                    return false;
                }
            }
        }
    }
    true
}
/// Classifies triangle geometry before recognizing a legitimate common boundary. In particular,
/// merely sharing a vertex/edge never exempts a coplanar overlap or a crossing elsewhere.
pub fn classify_pair(
    a: &WorldTriangle,
    b: &WorldTriangle,
    contact_tolerance_mm: f64,
) -> ModelResult<PairClassification> {
    valid_tolerance(contact_tolerance_mm)?;
    if a.positions
        .iter()
        .flatten()
        .chain(b.positions.iter().flatten())
        .any(|v| !v.is_finite())
    {
        return Err(failure(
            "spatial_invalid_input",
            "triangle.positions",
            "Nonfinite triangle position",
        ));
    }
    if !Aabb::triangle(a).overlaps(Aabb::triangle(b), contact_tolerance_mm) {
        return Ok(result(PairKind::Disjoint));
    }
    let (ta, tb) = (a.positions, b.positions);
    if !numerical_domain(ta, tb) {
        return Ok(unresolved(
            "Coordinate exponents exceed the robust predicate arithmetic domain",
        ));
    }
    let (Some(pa), Some(pb)) = (projection(ta), projection(tb)) else {
        return Ok(unresolved(
            "Degenerate triangle requires separate topology handling",
        ));
    };
    let da = ta.map(|p| plane(tb, p));
    let db = tb.map(|p| plane(ta, p));
    if da.iter().chain(db.iter()).any(|v| !v.is_finite()) {
        return Ok(unresolved("Nonfinite robust predicate result"));
    }
    let mut shared_points = [[0.; 3]; 3];
    let mut shared_count = 0;
    for p in ta {
        if tb.contains(&p) {
            shared_points[shared_count] = p;
            shared_count += 1;
        }
    }
    let shared = &shared_points[..shared_count];
    let legitimate_owner = a.face.object == b.face.object && a.face.mesh == b.face.mesh;
    if da.iter().all(|v| *v == 0.) && db.iter().all(|v| *v == 0.) {
        return Ok(coplanar(
            ta,
            tb,
            pa,
            shared,
            legitimate_owner,
            contact_tolerance_mm,
        ));
    }
    if same_strict_side(da) || same_strict_side(db) {
        return Ok(separated(ta, tb, contact_tolerance_mm));
    }
    // Distinct noncoplanar planes meet only on the line through an exact common edge. There
    // cannot be another overlap away from that edge when both triangles are nondegenerate.
    if shared.len() == 2 {
        return Ok(if legitimate_owner {
            result(PairKind::SharedBoundary)
        } else {
            contact("Different objects/meshes share an exact geometric edge")
        });
    }
    let both_straddle = [da, db]
        .iter()
        .all(|d| d.iter().any(|v| *v < 0.) && d.iter().any(|v| *v > 0.));
    let mut touched_elsewhere = false;
    for (t, u, distances, drop) in [(ta, tb, da, pb), (tb, ta, db, pa)] {
        let mut contained_section_endpoints = 0;
        for i in 0..3 {
            let (p, q) = (t[i], t[(i + 1) % 3]);
            let (dp, dq) = (distances[i], distances[(i + 1) % 3]);
            if dp == 0. && inside(p, u, drop).0 {
                contained_section_endpoints += 1;
                if !shared.contains(&p) {
                    touched_elsewhere = true;
                }
            }
            if opposite(dp, dq) {
                // Exact line/edge orientation signs locate the segment's plane crossing
                // without constructing a rounded intersection point.
                let sides = [
                    plane([p, q, u[0]], u[1]),
                    plane([p, q, u[1]], u[2]),
                    plane([p, q, u[2]], u[0]),
                ];
                if sides.iter().any(|v| !v.is_finite()) {
                    return Ok(unresolved("Nonfinite edge-plane predicate"));
                }
                if same_strict_side(sides) {
                    return Ok(result(PairKind::ProperCrossing));
                }
                if all_same_or_zero(sides) {
                    contained_section_endpoints += 1;
                    touched_elsewhere = true;
                }
            } else if dp == 0. && dq == 0. {
                // An edge can lie in the other face's plane while its triangle stays entirely
                // on one side. This is edge tangency, not a transverse interior crossing.
                // Keep testing the other edges: a genuinely straddling face still fails above.
                if inside(p, u, drop).1
                    || inside(q, u, drop).1
                    || (0..3).any(|j| proper_segment_cross(p, q, u[j], u[(j + 1) % 3], drop))
                {
                    touched_elsewhere = true;
                }
                for vertex in u {
                    if on_segment(vertex, p, q, drop) && !shared.contains(&vertex) {
                        touched_elsewhere = true;
                    }
                }
            }
        }
        // A strictly straddling nondegenerate triangle has two distinct endpoints
        // in the other plane: two strict edge crossings, or one crossing and one
        // on-plane vertex. If both endpoints lie in the other closed triangle,
        // their entire segment does too. With BOTH triangles straddling, the open
        // segment lies in both interiors, even when neither endpoint does. This
        // covers coincident section intervals without rounding intersection points;
        // a single shared endpoint or an edge resting on a face cannot qualify.
        if both_straddle && contained_section_endpoints == 2 {
            return Ok(result(PairKind::ProperCrossing));
        }
    }
    if touched_elsewhere {
        return Ok(contact(
            "Point/edge tangency or boundary contact is not a qualified clear pair",
        ));
    }
    if shared.len() == 1 {
        return Ok(if legitimate_owner {
            result(PairKind::SharedBoundary)
        } else {
            contact("Different objects/meshes touch at a vertex")
        });
    }
    Ok(separated(ta, tb, contact_tolerance_mm))
}
fn coplanar(
    a: [[f64; 3]; 3],
    b: [[f64; 3]; 3],
    drop: usize,
    shared: &[[f64; 3]],
    owner: bool,
    tolerance: f64,
) -> PairClassification {
    for (t, u) in [(a, b), (b, a)] {
        // Includes identical triangles and an inscribed triangle whose vertices are all on
        // the other boundary: a nondegenerate contained triangle has positive overlap area.
        if t.iter().all(|&p| inside(p, u, drop).0) || t.iter().any(|&p| inside(p, u, drop).1) {
            return result(PairKind::CoplanarOverlap);
        }
    }
    for i in 0..3 {
        for j in 0..3 {
            let (p, q, r, s) = (a[i], a[(i + 1) % 3], b[j], b[(j + 1) % 3]);
            if proper_segment_cross(p, q, r, s, drop) {
                return result(PairKind::CoplanarOverlap);
            }
            if o2(p, q, r, drop) == 0. && o2(p, q, s, drop) == 0. {
                let axis = (0..3)
                    .filter(|&k| k != drop)
                    .max_by(|&x, &y| (p[x] - q[x]).abs().total_cmp(&(p[y] - q[y]).abs()))
                    .unwrap();
                let length = p[axis].max(q[axis]).min(r[axis].max(s[axis]))
                    - p[axis].min(q[axis]).max(r[axis].min(s[axis]));
                if length > 0.
                    && !opposite(
                        o2(p, q, a[(i + 2) % 3], drop),
                        o2(p, q, b[(j + 2) % 3], drop),
                    )
                {
                    return result(PairKind::CoplanarOverlap);
                }
            }
        }
    }
    let mut touched = !shared.is_empty();
    let mut extra = false;
    for (t, u) in [(a, b), (b, a)] {
        for p in t {
            if inside(p, u, drop).0 {
                touched = true;
                if !shared.contains(&p) {
                    extra = true;
                }
            }
        }
    }
    if touched {
        if owner && !extra && (shared.len() == 1 || shared.len() == 2) {
            result(PairKind::SharedBoundary)
        } else {
            contact("Coplanar boundary contact lacks a qualified same-object common boundary")
        }
    } else {
        separated(a, b, tolerance)
    }
}
// Interval separating axes prove clearance; uncertain proximity stays unresolved.
fn gap_proven(a: [[f64; 3]; 3], b: [[f64; 3]; 3], axis: [Interval; 3], tolerance: f64) -> bool {
    let norm_squared = axis.into_iter().fold(0., |sum, v| {
        let max = v.lo.abs().max(v.hi.abs());
        (sum + (max * max).next_up()).next_up()
    });
    if !norm_squared.is_finite() {
        return false;
    }
    let threshold = (tolerance * norm_squared.sqrt().next_up()).next_up();
    let ap = a.map(|p| dot_interval(difference(p, a[0]), axis));
    let bp = b.map(|p| dot_interval(difference(p, a[0]), axis));
    let range = |p: [Interval; 3]| {
        (
            p.iter().map(|v| v.lo).fold(f64::INFINITY, f64::min),
            p.iter().map(|v| v.hi).fold(f64::NEG_INFINITY, f64::max),
        )
    };
    let (amin, amax) = range(ap);
    let (bmin, bmax) = range(bp);
    (bmin - amax).next_down() > threshold || (amin - bmax).next_down() > threshold
}
fn separated(a: [[f64; 3]; 3], b: [[f64; 3]; 3], tolerance: f64) -> PairClassification {
    if tolerance == 0. {
        return result(PairKind::Disjoint);
    }
    let ea = std::array::from_fn::<_, 3, _>(|i| difference(a[(i + 1) % 3], a[i]));
    let eb = std::array::from_fn::<_, 3, _>(|i| difference(b[(i + 1) % 3], b[i]));
    let na = cross_interval(ea[0], ea[1]);
    let nb = cross_interval(eb[0], eb[1]);
    if [na, nb]
        .iter()
        .any(|&axis| gap_proven(a, b, axis, tolerance))
    {
        return result(PairKind::Disjoint);
    }
    for ae in ea {
        for be in eb {
            if gap_proven(a, b, cross_interval(ae, be), tolerance) {
                return result(PairKind::Disjoint);
            }
        }
    }
    // Coplanar triangles also need in-plane edge-normal axes.
    for (edges, normal) in [(ea, na), (eb, nb)] {
        for edge in edges {
            if gap_proven(a, b, cross_interval(edge, normal), tolerance) {
                return result(PairKind::Disjoint);
            }
        }
    }
    unresolved(
        "No separating gap beyond contact tolerance could be certified with outward-rounded bounds",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
    use std::sync::{Arc, atomic::AtomicBool};
    #[test]
    fn concise_options_default_and_reject_typos_including_nested_limits() {
        let options: IntersectionOptions = serde_json::from_value(
            serde_json::json!({"scope":"within_objects","limits":{"max_candidate_tests":7}}),
        )
        .unwrap();
        assert_eq!(options.scope, IntersectionScope::WithinObjects);
        assert_eq!(options.limits.max_candidate_tests, 7);
        assert_eq!(
            options.max_examples,
            IntersectionOptions::default().max_examples
        );
        assert_eq!(
            options.contact_tolerance_mm,
            IntersectionOptions::default().contact_tolerance_mm
        );
        for value in [
            serde_json::json!({"scpoe":"within_objects"}),
            serde_json::json!({"limits":{"max_candidate_test":7}}),
        ] {
            assert!(serde_json::from_value::<IntersectionOptions>(value).is_err());
        }
        let invalid: IntersectionOptions =
            serde_json::from_value(serde_json::json!({"contact_tolerance_mm":-1.0})).unwrap();
        assert_eq!(
            classify_pair(&base(), &base(), invalid.contact_tolerance_mm)
                .unwrap_err()
                .code,
            "spatial_invalid_input"
        );
    }
    fn tri(face: usize, p: [[f64; 3]; 3]) -> WorldTriangle {
        WorldTriangle {
            face: FaceRef {
                object: 0,
                mesh: 0,
                face,
            },
            positions: p,
        }
    }
    fn base() -> WorldTriangle {
        tri(0, [[0., 0., 0.], [2., 0., 0.], [0., 2., 0.]])
    }
    fn kind(a: &WorldTriangle, b: &WorldTriangle) -> PairKind {
        classify_pair(a, b, 0.).unwrap().kind
    }
    fn asset(triangles: &[WorldTriangle]) -> ModelAsset {
        ModelAsset {
            meshes: vec![Mesh {
                id: "analytical".into(),
                positions: triangles.iter().flat_map(|t| t.positions).collect(),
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
                name: "analytical".into(),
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
    #[test]
    fn known_interior_crossing_and_separation_classify_symmetrically() {
        let a = base();
        let crossing = tri(1, [[0.5, 0.5, -1.], [0.5, 0.5, 1.], [0.5, 1.5, 0.]]);
        assert_eq!(kind(&a, &crossing), PairKind::ProperCrossing);
        assert_eq!(kind(&crossing, &a), PairKind::ProperCrossing);
        let above = tri(2, [[0., 0., 1.], [2., 0., 1.], [0., 2., 1.]]);
        assert_eq!(kind(&a, &above), PairKind::Disjoint);
        let outside = tri(3, [[1.5, 1.5, -1.], [1.5, 1.5, 1.], [1.5, 2., 0.]]);
        assert_eq!(kind(&a, &outside), PairKind::Disjoint);
        assert_eq!(kind(&outside, &a), PairKind::Disjoint);
    }
    #[test]
    fn reported_crossings_carry_a_located_witness_on_both_triangles() {
        // base() is z=0 over (0,0),(2,0),(0,2); the crossing face pierces it at x=0.5.
        let a = base();
        let crossing = tri(1, [[0.5, 0.5, -1.], [0.5, 0.5, 1.], [0.5, 1.5, 0.]]);
        let index = SpatialIndex::build(&asset(&[a, crossing]), &SpatialLimits::default()).unwrap();
        let report = check_intersections(&index, &IntersectionOptions::default()).unwrap();
        assert_eq!(report.examples.len(), 1);
        let pair = &report.examples[0];
        let p = pair.location_mm.expect("crossing pair is located");
        // On the plane of each triangle: z = 0 for base, x = 0.5 for the crossing face.
        assert!(p[2].abs() < 1e-12 && (p[0] - 0.5).abs() < 1e-12, "{p:?}");
        // Inside base's footprint and inside the crossing triangle's span.
        assert!(p[1] >= 0.5 - 1e-12 && p[1] <= 1.5 + 1e-12 && p[0] + p[1] <= 2.0, "{p:?}");
        let [lo, hi] = pair.bbox_mm.expect("crossing pair has a box");
        for k in 0..3 {
            assert!(lo[k] <= p[k] && p[k] <= hi[k], "{p:?} outside {lo:?}..{hi:?}");
        }
        // A disjoint pair far away is never reported, so no stale location can leak.
        let far = tri(2, [[10., 10., 10.], [11., 10., 10.], [10., 11., 10.]]);
        let index = SpatialIndex::build(&asset(&[a, far]), &SpatialLimits::default()).unwrap();
        assert!(check_intersections(&index, &IntersectionOptions::default()).unwrap().examples.is_empty());
    }
    #[test]
    fn coincident_plane_sections_cross_even_when_all_endpoints_are_on_boundaries() {
        // Exact faces 2 and 17 of the independently authored boxes [0,2]^3 and
        // [1,3]^3. Both sections are (x,1,2), 1<=x<=2; neither endpoint is strictly
        // inside either face, but the entire open segment is inside both.
        let a = tri(2, [[0., 0., 2.], [2., 0., 2.], [2., 2., 2.]]);
        let b = tri(17, [[1., 1., 1.], [3., 1., 3.], [1., 1., 3.]]);
        // Face 16 of the second box meets face 2 only at (2,1,2).
        let point_contact = tri(16, [[1., 1., 1.], [3., 1., 1.], [3., 1., 3.]]);
        for reverse_a in [false, true] {
            for reverse_b in [false, true] {
                let (mut a, mut b, mut point_contact) = (a, b, point_contact);
                if reverse_a {
                    a.positions.swap(0, 2);
                }
                if reverse_b {
                    b.positions.swap(0, 2);
                    point_contact.positions.swap(0, 2);
                }
                assert_eq!(kind(&a, &b), PairKind::ProperCrossing);
                assert_eq!(kind(&b, &a), PairKind::ProperCrossing);
                assert_eq!(kind(&a, &point_contact), PairKind::Contact);
                assert_eq!(kind(&point_contact, &a), PairKind::Contact);
            }
        }
        let index = SpatialIndex::build(&asset(&[a, b]), &SpatialLimits::default()).unwrap();
        let report = check_intersections(&index, &IntersectionOptions::default()).unwrap();
        assert_eq!(report.status, IntersectionStatus::Failed);
        assert_eq!(report.intersecting_pairs, 1);
        assert_eq!(report.unresolved_pairs, 0);
        assert!(report.coverage_complete);
        assert_eq!(report.examples.len(), 1);
        assert_eq!(report.examples[0].kind, PairKind::ProperCrossing);
        assert_eq!(report.examples[0].first.face, 0);
        assert_eq!(report.examples[0].second.face, 1);
    }
    #[test]
    fn coincident_plane_section_can_end_at_a_shared_vertex_without_becoming_a_contact() {
        // The common section is (x,x,0), 0<=x<=1. Each triangle straddles
        // the other's plane, with one on-plane vertex and one strict edge crossing.
        let a = base();
        let b = tri(1, [[0., 0., 0.], [2., 2., -1.], [0., 0., 1.]]);
        for reverse_a in [false, true] {
            for reverse_b in [false, true] {
                let (mut a, mut b) = (a, b);
                if reverse_a {
                    a.positions.swap(0, 2);
                }
                if reverse_b {
                    b.positions.swap(0, 2);
                }
                assert_eq!(kind(&a, &b), PairKind::ProperCrossing);
                assert_eq!(kind(&b, &a), PairKind::ProperCrossing);
            }
        }
        // A lone shared vertex with the other triangle entirely above the plane
        // remains a qualified common boundary, not an invented transverse segment.
        let tangent = tri(1, [[0., 0., 0.], [2., 2., 1.], [0., 0., 2.]]);
        assert_eq!(kind(&a, &tangent), PairKind::SharedBoundary);
        assert_eq!(kind(&tangent, &a), PairKind::SharedBoundary);
    }
    #[test]
    fn coplanar_overlap_includes_containment_identical_and_crossing_edges() {
        let a = base();
        for b in [
            tri(1, a.positions),
            tri(1, [[0.5, 0.5, 0.], [1., 0.5, 0.], [0.5, 1., 0.]]),
            tri(1, [[0., 1., 0.], [1., 0., 0.], [1., 1., 0.]]),
            tri(1, [[1., -0.5, 0.], [2., 1., 0.], [-0.5, 1., 0.]]),
        ] {
            assert_eq!(kind(&a, &b), PairKind::CoplanarOverlap);
            assert_eq!(kind(&b, &a), PairKind::CoplanarOverlap);
        }
        let apart = tri(1, [[1.5, 1.5, 0.], [3., 1.5, 0.], [1.5, 3., 0.]]);
        assert_eq!(kind(&a, &apart), PairKind::Disjoint); // Boxes overlap; triangles do not.
        assert_eq!(
            classify_pair(&a, &apart, 0.1).unwrap().kind,
            PairKind::Disjoint
        );
    }
    #[test]
    fn shared_vertices_and_edges_do_not_exempt_improper_intersections() {
        let a = base();
        let shared_vertex_crossing = tri(1, [[0., 0., 0.], [1., 0.5, -1.], [1., 0.5, 1.]]);
        assert_eq!(kind(&a, &shared_vertex_crossing), PairKind::ProperCrossing);
        let overlapping_edge = tri(1, [[0., 0., 0.], [2., 0., 0.], [1., 0.5, 0.]]);
        assert_eq!(kind(&a, &overlapping_edge), PairKind::CoplanarOverlap);
        let vertex_overlap = tri(1, [[0., 0., 0.], [1.5, 0.2, 0.], [0.2, 1.5, 0.]]);
        assert_eq!(kind(&a, &vertex_overlap), PairKind::CoplanarOverlap);
        let legitimate_edge = tri(1, [[0., 0., 0.], [2., 0., 0.], [0., -2., 0.]]);
        assert_eq!(kind(&a, &legitimate_edge), PairKind::SharedBoundary);
        let folded = tri(1, [[0., 0., 0.], [2., 0., 0.], [0., 0., 2.]]);
        assert_eq!(kind(&a, &folded), PairKind::SharedBoundary);
        let vertex_only = tri(1, [[0., 0., 0.], [-1., 0., 0.], [0., -1., 1.]]);
        assert_eq!(kind(&a, &vertex_only), PairKind::SharedBoundary);
    }
    #[test]
    fn tangency_t_junction_and_near_contact_remain_unresolved() {
        let a = base();
        let tangent = tri(1, [[0.5, 0.5, 0.], [0.5, 0.5, 1.], [1., 0.5, 1.]]);
        assert_eq!(kind(&a, &tangent), PairKind::Contact);
        let t_junction = tri(1, [[1., 0., 0.], [1., -1., 0.], [2., -1., 0.]]);
        assert_eq!(kind(&a, &t_junction), PairKind::Contact);
        let near = tri(1, [[0., 0., 1e-6], [2., 0., 1e-6], [0., 2., 1e-6]]);
        assert_eq!(kind(&a, &near), PairKind::Disjoint);
        assert_eq!(
            classify_pair(&a, &near, 1e-5).unwrap().kind,
            PairKind::Unresolved
        );
        // Thin, nearly parallel triangles must not turn an ill-conditioned distance solve
        // into a clear result. The exact pair is disjoint but closer than the tolerance.
        let slender = tri(
            1,
            [
                [0.5, 0.5, 1e-8],
                [1.5, 0.5, 1e-8],
                [1.5, 0.5000000001, 1e-8],
            ],
        );
        assert_eq!(
            classify_pair(&a, &slender, 1e-7).unwrap().kind,
            PairKind::Unresolved
        );
        let degenerate = tri(1, [[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]]);
        assert_eq!(kind(&a, &degenerate), PairKind::Unresolved);
    }
    #[test]
    fn edge_resting_on_face_is_contact_while_interior_straddling_is_crossing() {
        let face = base();
        let resting = tri(1, [[0.5, 0.5, 0.], [1., 0.5, 0.], [0.75, 0.5, -1.]]);
        for reverse in [false, true] {
            let mut edge = resting;
            if reverse {
                edge.positions.swap(0, 2);
            }
            assert_eq!(kind(&face, &edge), PairKind::Contact);
            assert_eq!(kind(&edge, &face), PairKind::Contact);
        }
        let crossing = tri(1, [[0.5, 0.5, -1.], [0.5, 0.5, 1.], [1., 0.5, 0.]]);
        assert_eq!(kind(&face, &crossing), PairKind::ProperCrossing);
        let index =
            SpatialIndex::build(&asset(&[face, resting]), &SpatialLimits::default()).unwrap();
        let report = check_intersections(&index, &IntersectionOptions::default()).unwrap();
        assert_eq!(report.status, IntersectionStatus::Unchecked);
        assert_eq!(report.intersecting_pairs, 0);
        assert_eq!(report.unresolved_pairs, 1);
        assert!(report.coverage_complete);
    }
    #[test]
    fn cross_object_contacts_are_explicit_and_signed_zero_does_not_invent_a_crack() {
        let a = base();
        let mut b = tri(1, [[-0., -0., 0.], [2., 0., 0.], [0., -2., 0.]]);
        assert_eq!(kind(&a, &b), PairKind::SharedBoundary);
        b.face.object = 1;
        assert_eq!(kind(&a, &b), PairKind::Contact);
        b.face.object = 0;
        b.face.mesh = 1;
        assert_eq!(kind(&a, &b), PairKind::Contact);
    }
    #[test]
    fn robust_predicates_handle_reversed_winding_and_large_translation() {
        let a = base();
        let b = tri(1, [[0.5, 0.5, -1.], [0.5, 0.5, 1.], [0.5, 1.5, 0.]]);
        for reverse_a in [false, true] {
            for reverse_b in [false, true] {
                let mut a = a;
                let mut b = b;
                if reverse_a {
                    a.positions.swap(0, 2);
                }
                if reverse_b {
                    b.positions.swap(0, 2);
                }
                for p in a.positions.iter_mut().chain(b.positions.iter_mut()) {
                    for v in p {
                        *v += 1e9;
                    }
                }
                assert_eq!(kind(&a, &b), PairKind::ProperCrossing);
            }
        }
        let tiny = tri(1, [[0., 0., 0.], [1e-100, 0., 0.], [0., 1e-100, 0.]]);
        assert_eq!(kind(&base(), &tiny), PairKind::Unresolved);
        let mut bad = base();
        bad.positions[0][0] = f64::NAN;
        assert_eq!(
            classify_pair(&bad, &b, 0.).unwrap_err().code,
            "spatial_invalid_input"
        );
        assert!(classify_pair(&a, &b, -1.).is_err());
    }
    #[test]
    fn closed_tetrahedron_has_only_legitimate_boundaries() {
        let p = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let triangles: Vec<_> = [[0, 2, 1], [0, 1, 3], [1, 2, 3], [2, 0, 3]]
            .iter()
            .enumerate()
            .map(|(i, f)| tri(i, [p[f[0]], p[f[1]], p[f[2]]]))
            .collect();
        let index = SpatialIndex::build(&asset(&triangles), &SpatialLimits::default()).unwrap();
        let report = check_intersections(&index, &IntersectionOptions::default()).unwrap();
        assert_eq!(report.status, IntersectionStatus::Completed);
        assert!(report.coverage_complete);
        assert_eq!(report.shared_boundary_pairs, 6);
        assert_eq!(report.intersecting_pairs, 0);
        assert_eq!(report.unresolved_pairs, 0);
    }
    #[test]
    fn reports_locate_pairs_preserve_scope_and_do_not_conflate_examples_with_coverage() {
        let crossing = tri(1, [[0.5, 0.5, -1.], [0.5, 0.5, 1.], [0.5, 1.5, 0.]]);
        let mut model = asset(&[base(), crossing]);
        let mut other = model.objects[0].clone();
        other.transform[0][3] = 10.;
        model.objects.push(other);
        let index = SpatialIndex::build(&model, &SpatialLimits::default()).unwrap();
        let report = check_intersections(&index, &IntersectionOptions::default()).unwrap();
        assert_eq!(report.status, IntersectionStatus::Failed);
        assert_eq!(report.intersecting_pairs, 2);
        assert!(report.coverage_complete);
        assert_eq!(
            report.examples[0].first,
            FaceRef {
                object: 0,
                mesh: 0,
                face: 0
            }
        );
        assert_eq!(report.examples[0].second.face, 1);
        assert_eq!(report.examples[1].first.object, 1);
        assert_eq!(report.examples[1].second.object, 1);
        let hidden = check_intersections(
            &index,
            &IntersectionOptions {
                max_examples: 0,
                ..IntersectionOptions::default()
            },
        )
        .unwrap();
        assert_eq!(hidden.status, IntersectionStatus::Failed);
        assert!(hidden.examples.is_empty());
        assert!(hidden.examples_truncated);
        let cross = check_intersections(
            &index,
            &IntersectionOptions {
                scope: IntersectionScope::CrossObjects,
                ..IntersectionOptions::default()
            },
        )
        .unwrap();
        assert_eq!(cross.status, IntersectionStatus::Completed);
        assert_eq!(cross.intersecting_pairs, 0);
        model.objects[1].transform = IDENTITY;
        let touching = SpatialIndex::build(&model, &SpatialLimits::default()).unwrap();
        let cross = check_intersections(
            &touching,
            &IntersectionOptions {
                scope: IntersectionScope::CrossObjects,
                ..IntersectionOptions::default()
            },
        )
        .unwrap();
        assert_eq!(cross.status, IntersectionStatus::Failed);
        assert!(
            cross
                .examples
                .iter()
                .all(|p| p.first.object != p.second.object)
        );
    }
    #[test]
    fn candidate_deadline_memory_and_cancellation_exhaustion_are_never_all_clear() {
        let index = SpatialIndex::build(
            &asset(&[base(), tri(1, base().positions)]),
            &SpatialLimits::default(),
        )
        .unwrap();
        for which in 0..4 {
            let mut options = IntersectionOptions::default();
            match which {
                0 => options.limits.max_candidate_tests = 0,
                1 => options.limits.max_elapsed_ms = 0,
                2 => options.limits.max_bytes = 0,
                _ => options.limits.cancellation = Some(Arc::new(AtomicBool::new(true))),
            }
            let report = check_intersections(&index, &options).unwrap();
            assert_eq!(report.status, IntersectionStatus::Unchecked);
            assert!(!report.coverage_complete);
            assert!(report.stop_reason.is_some());
        }
        let index = SpatialIndex::build(
            &asset(&[base(), tri(1, base().positions), tri(2, base().positions)]),
            &SpatialLimits::default(),
        )
        .unwrap();
        let options = IntersectionOptions {
            limits: SpatialLimits {
                max_candidate_tests: 1,
                ..SpatialLimits::default()
            },
            ..IntersectionOptions::default()
        };
        let report = check_intersections(&index, &options).unwrap();
        assert_eq!(report.status, IntersectionStatus::Failed);
        assert_eq!(report.intersecting_pairs, 1);
        assert_eq!(report.candidate_tests, 1);
        assert!(!report.coverage_complete);
        assert!(report.stop_reason.is_some());
    }
}
