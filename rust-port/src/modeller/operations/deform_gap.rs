//! FM10 protected-gap threshold proof over actual candidate geometry (world millimetres).
//!
//! A sampled clearance probe can miss the narrowest point of a gap. This check covers every
//! (moved, gap) triangle pair of two declared exact face sets and proves, pair by pair, that the
//! two whole triangles are at least `min_separation_mm + margin_mm` apart.
//!
//! Numerical scope. The proved geometry is the ROUNDED WORLD geometry: triangles whose vertices
//! are the f64 world positions `m[r][0]*p[0] + m[r][1]*p[1] + m[r][2]*p[2] + m[r][3]`, evaluated
//! left to right in round-to-nearest (the operation order of `check`'s world units and the
//! export codec). The real-arithmetic image of the mesh-local positions may differ from it by
//! the transform's rounding; that difference is not bounded here. Within that scope the proof
//! is exact up to outward rounding:
//! - axis bounds are exact f64 minima/maxima; a pair is pruned only when a downward-rounded
//!   axis gap is at least the upward-rounded threshold;
//! - otherwise a whole-triangle lower bound is the best separation over a finite set of
//!   arbitrary finite directions `u` (face normals, edge x edge crosses, vertex - vertex,
//!   vertex-to-edge perpendiculars, axes). Each projection is an outward-rounded interval
//!   (`next_down`/`next_up` around every product and sum); the separation's lower end is
//!   divided by an upward-rounded bound of |u|. Any finite nonzero `u` gives a valid bound, so
//!   none of these directions needs to be exact. The best bound is never called the distance.
//!
//! A pair not proved is `below_minimum` only on a witness: two points that lie exactly on the
//! two triangles (a vertex, or an exact nonnegative-weight convex combination of a triangle's
//! vertices, the weights chosen by a closest-point search) whose outward-rounded distance is
//! below the minimum. Everything else (near threshold, crossing, degenerate, underflow, no
//! finite direction) is `unresolved`. Only a report in which every pair is proved is `proven`.
use super::{Work, budget, edit_error, invalid};
use crate::modeller::mesh::{ModelAsset, ModelResult};
use crate::modeller::select::FaceSet;
use crate::modeller::spatial::FaceRef;
use serde::{Deserialize, Serialize};
use std::mem::size_of;

pub const GAP_SCHEMA: &str = "3dp/model-protected-gap/1";
const METHOD: &str = "Complete (moved x gap) triangle-pair coverage: exact axis-bound pruning over an x-sorted window, then an outward-rounded whole-triangle separation lower bound over normals, edge crosses, vertex directions, vertex-edge perpendiculars and axes, divided by an upward-rounded direction norm. Violations need an on-triangle witness pair with an outward-rounded distance below the minimum.";
const NUMERIC_SCOPE: &str = "rounded world geometry: f64 world vertices m*p+t evaluated left to right in round-to-nearest (check/export order); the transform's own rounding relative to real arithmetic is not bounded";
const MAX_EXAMPLES: usize = 4096;
/// Narrow-phase directions per pair: 2 normals + 9 crosses + 9 vertex pairs + 18 vertex-edge
/// perpendiculars + 3 axes.
const DIRECTIONS: u64 = 41;
/// Witness distances per pair: 9 vertex pairs + 6 vertex-to-triangle combinations.
const WITNESSES: u64 = 15;
const DOES_NOT_ESTABLISH: &[&str] = &[
    "distances to faces outside the declared gap set",
    "the exact minimum distance (only a conservative lower bound per pair)",
    "the real-arithmetic image of mesh-local positions under the transform (rounded world scope only)",
    "physical fit, print clearance or post-print dimensions",
];

type P = [f64; 3];

fn default_examples() -> usize {
    16
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GapOptions {
    /// Declared minimum separation, world mm, finite and > 0.
    pub min_separation_mm: f64,
    /// Explicit additional margin, world mm, finite and >= 0: a pair is proved only at
    /// `min_separation_mm + margin_mm`.
    pub margin_mm: f64,
    /// Located non-proved pairs retained in the report (at most 4096).
    #[serde(default = "default_examples")]
    pub max_examples: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairStatus {
    BelowMinimum,
    Unresolved,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GapExample {
    pub moved: FaceRef,
    pub gap: FaceRef,
    pub status: PairStatus,
    /// Proved separation lower bound (0 when no positive separation was proved).
    pub lower_bound_mm: f64,
    /// Upward-rounded distance of the best on-triangle witness pair; None when no witness has
    /// a finite outward-rounded distance.
    pub witness_upper_bound_mm: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GapReport {
    pub schema: &'static str,
    pub frame: &'static str,
    pub numeric_scope: &'static str,
    pub method: &'static str,
    pub min_separation_mm: f64,
    pub margin_mm: f64,
    pub moved_faces: u64,
    pub gap_faces: u64,
    pub moved_membership_sha256: String,
    pub gap_membership_sha256: String,
    pub pairs_in_scope: u64,
    pub pairs_pruned_by_bounds: u64,
    pub pairs_proved_by_directions: u64,
    pub pairs_below_minimum: u64,
    pub pairs_unresolved: u64,
    /// Every pair in scope is proved at least `min_separation_mm + margin_mm` apart.
    pub proven: bool,
    /// Smallest narrow-phase lower bound over pairs that reached it. A diagnostic, never an
    /// exact minimum distance.
    pub min_narrow_lower_bound_mm: Option<f64>,
    pub examples: Vec<GapExample>,
    pub examples_truncated: bool,
    pub work_steps: u64,
    pub does_not_establish: &'static [&'static str],
}

// ------------------------------------------------------------------ outward-rounded intervals

/// A closed interval containing a real value; every endpoint is rounded outward.
#[derive(Clone, Copy, Debug)]
struct I(f64, f64);

/// The real result whose round-to-nearest value is `x` lies within one step of `x`
/// (including at overflow, where `x` is infinite and `next_down` is `f64::MAX`).
fn around(x: f64) -> I {
    I(x.next_down(), x.next_up())
}
fn exact(x: f64) -> I {
    I(x, x)
}
fn iadd(a: I, b: I) -> I {
    I((a.0 + b.0).next_down(), (a.1 + b.1).next_up())
}
fn isub(a: I, b: I) -> I {
    I((a.0 - b.1).next_down(), (a.1 - b.0).next_up())
}
/// Exact f64 operands; the product's real value.
fn imul(a: f64, b: f64) -> I {
    around(a * b)
}
/// Division by a strictly positive interval.
fn idiv_pos(n: I, s: I) -> I {
    I(
        (n.0 / s.1).min(n.0 / s.0).next_down(),
        (n.1 / s.0).max(n.1 / s.1).next_up(),
    )
}
fn finite(i: I) -> bool {
    i.0.is_finite() && i.1.is_finite()
}
/// Real dot product of exact f64 vectors.
fn idot(p: P, u: P) -> I {
    iadd(iadd(imul(p[0], u[0]), imul(p[1], u[1])), imul(p[2], u[2]))
}
/// Upward-rounded bound of the Euclidean norm of a vector given coordinate-wise as intervals.
fn norm_up(v: [I; 3]) -> f64 {
    let sq = |i: I| {
        let m = i.0.abs().max(i.1.abs());
        (m * m).next_up()
    };
    let s = ((sq(v[0]) + sq(v[1])).next_up() + sq(v[2])).next_up();
    s.sqrt().next_up()
}

// ------------------------------------------------------------------ geometry

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: P, b: P) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: P, b: P) -> P {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn scale(a: P, s: f64) -> P {
    [a[0] * s, a[1] * s, a[2] * s]
}

/// One rounded-world triangle with its exact axis bounds.
#[derive(Clone, Copy, Debug)]
struct Tri {
    face: FaceRef,
    v: [P; 3],
    lo: P,
    hi: P,
}

fn world_tri(asset: &ModelAsset, face: FaceRef, field: &str) -> ModelResult<Tri> {
    let object = asset
        .objects
        .get(face.object)
        .ok_or_else(|| invalid(field, format!("{face:?} names no object of this asset")))?;
    let mesh = asset
        .meshes
        .get(face.mesh)
        .filter(|_| object.mesh == face.mesh)
        .ok_or_else(|| invalid(field, format!("{face:?} is not on its object's mesh")))?;
    let row = mesh
        .triangles
        .get(face.face)
        .ok_or_else(|| invalid(field, format!("{face:?} is out of range")))?;
    let m = &object.transform;
    // Every entry is part of the declared placement: a nonfinite or non-affine last row is
    // refused, never ignored because the evaluation below reads rows 0..=2 only.
    if !m.iter().flatten().all(|x| x.is_finite()) || m[3] != [0.0, 0.0, 0.0, 1.0] {
        return Err(invalid(
            field,
            format!(
                "{face:?}: object {} transform is not a finite affine matrix",
                face.object
            ),
        ));
    }
    let mut v = [[0.0; 3]; 3];
    for (k, &index) in row.iter().enumerate() {
        let p = *mesh
            .positions
            .get(index as usize)
            .ok_or_else(|| invalid(field, format!("{face:?}: vertex index out of range")))?;
        for r in 0..3 {
            v[k][r] = m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3];
        }
    }
    if !v.iter().flatten().all(|x| x.is_finite()) {
        return Err(invalid(
            field,
            format!("{face:?}: world position is not finite"),
        ));
    }
    let lo = std::array::from_fn(|r| v[0][r].min(v[1][r]).min(v[2][r]));
    let hi = std::array::from_fn(|r| v[0][r].max(v[1][r]).max(v[2][r]));
    Ok(Tri { face, v, lo, hi })
}

/// Separated along some axis by at least `threshold` (downward-rounded axis gap).
fn bounds_separated(a: &Tri, b: &Tri, threshold: f64) -> bool {
    (0..3).any(|r| {
        (b.lo[r] - a.hi[r]).next_down() >= threshold || (a.lo[r] - b.hi[r]).next_down() >= threshold
    })
}

/// Proved lower bound of the real distance between the two triangles along the finite
/// direction `u`, or None when `u` gives no positive finite bound.
fn along(a: &[P; 3], b: &[P; 3], u: P) -> Option<f64> {
    if !u.iter().all(|x| x.is_finite()) || u == [0.0; 3] {
        return None;
    }
    let pa = a.map(|p| idot(p, u));
    let pb = b.map(|p| idot(p, u));
    if !pa.iter().chain(&pb).all(|&i| finite(i)) {
        return None;
    }
    let a_lo = pa.iter().map(|i| i.0).fold(f64::INFINITY, f64::min);
    let a_hi = pa.iter().map(|i| i.1).fold(f64::NEG_INFINITY, f64::max);
    let b_lo = pb.iter().map(|i| i.0).fold(f64::INFINITY, f64::min);
    let b_hi = pb.iter().map(|i| i.1).fold(f64::NEG_INFINITY, f64::max);
    let sep = (b_lo - a_hi).next_down().max((a_lo - b_hi).next_down());
    let n = norm_up(u.map(exact));
    (sep > 0.0 && n.is_finite() && n > 0.0)
        .then(|| (sep / n).next_down())
        .filter(|x| x.is_finite() && *x > 0.0)
}

/// Best proved separation lower bound over the finite direction set; 0 when none is positive.
fn separation_lower_bound(a: &[P; 3], b: &[P; 3]) -> f64 {
    let ea: [P; 3] = std::array::from_fn(|i| sub(a[(i + 1) % 3], a[i]));
    let eb: [P; 3] = std::array::from_fn(|i| sub(b[(i + 1) % 3], b[i]));
    let mut best = 0.0_f64;
    let mut consider = |u: P| {
        if let Some(bound) = along(a, b, u) {
            best = best.max(bound);
        }
    };
    consider(cross(ea[0], sub(a[2], a[0])));
    consider(cross(eb[0], sub(b[2], b[0])));
    let perpendicular = |p: P, start: P, edge: P| -> P {
        let w = sub(p, start);
        let ee = dot(edge, edge);
        if ee > 0.0 && ee.is_finite() {
            sub(w, scale(edge, dot(w, edge) / ee))
        } else {
            w
        }
    };
    for i in 0..3 {
        for j in 0..3 {
            consider(cross(ea[i], eb[j]));
            consider(sub(b[j], a[i]));
            consider(perpendicular(b[j], a[i], ea[i]));
            consider(perpendicular(a[j], b[i], eb[i]));
        }
    }
    for axis in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] {
        consider(axis);
    }
    best
}

/// Barycentric weights of the closest point of triangle (a, b, c) to p (Ericson's region
/// test). Only a CHOICE of weights: the witness below uses them exactly, whatever their error.
fn closest_weights(p: P, a: P, b: P, c: P) -> [f64; 3] {
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return [1.0, 0.0, 0.0];
    }
    let bp = sub(p, b);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return [0.0, 1.0, 0.0];
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return [1.0 - v, v, 0.0];
    }
    let cp = sub(p, c);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return [0.0, 0.0, 1.0];
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return [1.0 - w, 0.0, w];
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return [0.0, 1.0 - w, w];
    }
    let denom = 1.0 / (va + vb + vc);
    let (v, w) = (vb * denom, vc * denom);
    [1.0 - v - w, v, w]
}

/// Upward-rounded distance from exact point `p` to the point of triangle `t` with weights `w`
/// (clamped nonnegative; the witness is the exact real convex combination they define, so it
/// lies on the triangle). None when the weights or arithmetic are unusable.
fn witness_distance(p: P, t: &[P; 3], w: [f64; 3]) -> Option<f64> {
    let w = w.map(|x| if x.is_finite() && x > 0.0 { x } else { 0.0 });
    let s = iadd(iadd(exact(w[0]), exact(w[1])), exact(w[2]));
    if !(finite(s) && s.0 > 0.0) {
        return None;
    }
    let diff: [I; 3] = std::array::from_fn(|k| {
        let num = iadd(
            iadd(imul(w[0], t[0][k]), imul(w[1], t[1][k])),
            imul(w[2], t[2][k]),
        );
        isub(exact(p[k]), idiv_pos(num, s))
    });
    diff.iter()
        .all(|&i| finite(i))
        .then(|| norm_up(diff))
        .filter(|d| d.is_finite())
}

/// Smallest upward-rounded distance over on-triangle witness pairs: vertex pairs, and each
/// vertex against its closest-point combination on the other triangle. None when no witness
/// distance is finite.
fn witness_upper_bound(a: &[P; 3], b: &[P; 3]) -> Option<f64> {
    let mut best = f64::INFINITY;
    for p in a {
        for q in b {
            let d = norm_up(std::array::from_fn(|k| isub(exact(p[k]), exact(q[k]))));
            if d.is_finite() {
                best = best.min(d);
            }
        }
    }
    for (points, other) in [(a, b), (b, a)] {
        for &p in points {
            let w = closest_weights(p, other[0], other[1], other[2]);
            if let Some(d) = witness_distance(p, other, w) {
                best = best.min(d);
            }
        }
    }
    best.is_finite().then_some(best)
}

// ------------------------------------------------------------------ public API

/// Prove that every moved triangle is at least `min_separation_mm + margin_mm` from every gap
/// triangle, in rounded world geometry. `moved` and `gap` are CURRENT-indexed exact face sets
/// of `asset`. On error every charge this call made in the shared `Work` is released; on
/// success the retained examples and digests stay charged.
pub fn check_protected_gap(
    asset: &ModelAsset,
    moved: &FaceSet,
    gap: &FaceSet,
    options: &GapOptions,
    work: &mut Work,
) -> ModelResult<GapReport> {
    let (steps_before, resident_before) = (work.steps(), work.resident_bytes());
    match run(asset, moved, gap, options, work) {
        Ok(mut report) => {
            report.work_steps = work.steps() - steps_before;
            Ok(report)
        }
        Err(error) => {
            let now = work.resident_bytes();
            if now > resident_before {
                work.release(now - resident_before);
            }
            Err(error)
        }
    }
}

/// Refuse unless every pair is proved (exit 1). Input and budget errors never reach here.
pub fn require_separation(report: &GapReport) -> ModelResult<()> {
    if report.proven {
        return Ok(());
    }
    let located = report
        .examples
        .first()
        .map(|e| {
            format!(
                " First: moved {:?} and gap {:?}: proved lower bound {:.9} mm, {}.",
                e.moved,
                e.gap,
                e.lower_bound_mm,
                e.witness_upper_bound_mm.map_or_else(
                    || "no finite witness distance".to_string(),
                    |u| format!("witness pair {u:.9} mm")
                )
            )
        })
        .unwrap_or_default();
    let (code, message) = if report.pairs_below_minimum > 0 {
        (
            "edit_gap_below_minimum",
            format!(
                "{} of {} moved/gap face pairs have points closer than the declared {} mm.{located}",
                report.pairs_below_minimum, report.pairs_in_scope, report.min_separation_mm
            ),
        )
    } else {
        (
            "edit_gap_unresolved",
            format!(
                "{} of {} moved/gap face pairs could not be proved at least {} mm (+{} mm margin) apart: near threshold, crossing, degenerate or below the achievable precision.{located}",
                report.pairs_unresolved,
                report.pairs_in_scope,
                report.min_separation_mm,
                report.margin_mm
            ),
        )
    };
    Err(edit_error(code, "gap", message, 1))
}

fn validate(moved: &FaceSet, gap: &FaceSet, options: &GapOptions) -> ModelResult<()> {
    if !(options.min_separation_mm.is_finite() && options.min_separation_mm > 0.0) {
        return Err(invalid(
            "min_separation_mm",
            "min_separation_mm must be finite and > 0",
        ));
    }
    if !(options.margin_mm.is_finite() && options.margin_mm >= 0.0) {
        return Err(invalid("margin_mm", "margin_mm must be finite and >= 0"));
    }
    if !(options.min_separation_mm + options.margin_mm).is_finite() {
        return Err(invalid(
            "margin_mm",
            "min_separation_mm + margin_mm overflows",
        ));
    }
    if options.max_examples > MAX_EXAMPLES {
        return Err(invalid(
            "max_examples",
            format!("max_examples must be at most {MAX_EXAMPLES}"),
        ));
    }
    if moved.is_empty() || gap.is_empty() {
        return Err(invalid(
            "faces",
            "both the moved and the protected-gap face sets must be nonempty",
        ));
    }
    Ok(())
}

/// Sorted sets: a face in both is a declaration error.
fn shared_face(moved: &FaceSet, gap: &FaceSet, work: &mut Work) -> ModelResult<Option<FaceRef>> {
    let (a, b) = (moved.faces(), gap.faces());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        work.step(1)?;
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => return Ok(Some(a[i])),
        }
    }
    Ok(None)
}

fn run(
    asset: &ModelAsset,
    moved: &FaceSet,
    gap: &FaceSet,
    options: &GapOptions,
    work: &mut Work,
) -> ModelResult<GapReport> {
    work.check()?;
    validate(moved, gap, options)?;
    if let Some(face) = shared_face(moved, gap, work)? {
        return Err(invalid(
            "gap",
            format!("{face:?} is in both the moved and the protected-gap set"),
        ));
    }
    let pairs_in_scope = (moved.len() as u64)
        .checked_mul(gap.len() as u64)
        .ok_or_else(|| budget("max_work_steps"))?;
    let min = options.min_separation_mm;
    // A pair is proved only at or above this upward-rounded threshold.
    let threshold = (min + options.margin_mm).next_up();

    // Validate every moved face up front (streamed; nothing is copied).
    for (i, &face) in moved.faces().iter().enumerate() {
        work.step(1)?;
        if i % 4096 == 0 {
            work.check()?;
        }
        world_tri(asset, face, "moved")?;
    }

    // The gap triangles: one admitted transient array, sorted in place by exact x-min.
    let entry_bytes = (gap.len() as u64).saturating_mul(size_of::<Tri>() as u64);
    let mut entries = work.vec::<Tri>(gap.len())?;
    for (i, &face) in gap.faces().iter().enumerate() {
        work.step(1)?;
        if i % 4096 == 0 {
            work.check()?;
        }
        entries.push(world_tri(asset, face, "gap")?);
    }
    let log2 = u64::from(usize::BITS - entries.len().leading_zeros());
    work.step((entries.len() as u64).saturating_mul(log2 + 1))?;
    entries.sort_unstable_by(|x, y| x.lo[0].total_cmp(&y.lo[0]));
    work.check()?;
    // Upward-rounded bound of every entry's x extent.
    let mut widest = 0.0_f64;
    for entry in &entries {
        work.step(1)?;
        widest = widest.max((entry.hi[0] - entry.lo[0]).next_up());
    }
    work.check()?;

    let mut examples = work.vec::<GapExample>(options.max_examples)?;
    let (mut pruned, mut proved, mut below, mut unresolved) = (0_u64, 0_u64, 0_u64, 0_u64);
    let mut truncated = false;
    let mut min_narrow: Option<f64> = None;
    for &face in moved.faces() {
        work.step(1)?;
        work.check()?;
        let a = world_tri(asset, face, "moved")?;
        // Before `start`: lo <= a.lo - threshold - widest, so hi <= a.lo - threshold.
        // From `end`:     lo >  a.hi + threshold.
        let before = ((a.lo[0] - threshold).next_down() - widest).next_down();
        let after = (a.hi[0] + threshold).next_up();
        if !(before.is_finite() && after.is_finite()) {
            return Err(invalid(
                "gap",
                "world coordinates are too large for a sound pruning window",
            ));
        }
        // Two binary searches, charged conservatively before they run (the sort is separate).
        work.step(2 * (log2 + 1))?;
        let start = entries.partition_point(|e| e.lo[0] < before);
        let end = entries.partition_point(|e| e.lo[0] <= after).max(start);
        pruned += (start + (entries.len() - end)) as u64;
        for b in &entries[start..end] {
            work.step(1)?;
            if bounds_separated(&a, b, threshold) {
                pruned += 1;
                continue;
            }
            work.step(DIRECTIONS + WITNESSES)?;
            let lower = separation_lower_bound(&a.v, &b.v);
            min_narrow = Some(min_narrow.map_or(lower, |m: f64| m.min(lower)));
            if lower >= threshold {
                proved += 1;
                continue;
            }
            let upper = witness_upper_bound(&a.v, &b.v);
            let status = if upper.is_some_and(|u| u < min) {
                below += 1;
                PairStatus::BelowMinimum
            } else {
                unresolved += 1;
                PairStatus::Unresolved
            };
            if examples.len() < options.max_examples {
                examples.push(GapExample {
                    moved: a.face,
                    gap: b.face,
                    status,
                    lower_bound_mm: lower,
                    witness_upper_bound_mm: upper,
                });
            } else {
                truncated = true;
            }
        }
    }
    drop(entries);
    work.release(entry_bytes);
    if pruned + proved + below + unresolved != pairs_in_scope {
        return Err(edit_error(
            "edit_gap_incomplete",
            "gap",
            format!(
                "pair accounting {pruned}+{proved}+{below}+{unresolved} != {pairs_in_scope}; nothing is proved"
            ),
            1,
        ));
    }

    // Bind the exact scope. The digests are retained strings (64 hex characters each).
    work.step((moved.len() + gap.len()) as u64)?;
    work.admit(128)?;
    let moved_membership_sha256 = moved.membership_sha256();
    let gap_membership_sha256 = gap.membership_sha256();
    work.check()?;
    Ok(GapReport {
        schema: GAP_SCHEMA,
        frame: "world_mm",
        numeric_scope: NUMERIC_SCOPE,
        method: METHOD,
        min_separation_mm: min,
        margin_mm: options.margin_mm,
        moved_faces: moved.len() as u64,
        gap_faces: gap.len() as u64,
        moved_membership_sha256,
        gap_membership_sha256,
        pairs_in_scope,
        pairs_pruned_by_bounds: pruned,
        pairs_proved_by_directions: proved,
        pairs_below_minimum: below,
        pairs_unresolved: unresolved,
        proven: below == 0 && unresolved == 0,
        min_narrow_lower_bound_mm: min_narrow,
        examples,
        examples_truncated: truncated,
        work_steps: 0,
        does_not_establish: DOES_NOT_ESTABLISH,
    })
}

#[cfg(test)]
mod tests {
    use super::super::EditLimits;
    use super::super::fixtures::{asset, mesh};
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Matrix4, Mesh};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Outward box faces over corner i = (x bit0, y bit1, z bit2). Faces 0, 1 are the bottom
    /// (z = lo), faces 2, 3 the top (z = hi), 4..=11 the sides.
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

    fn boxed(id: &str, lo: P, hi: P) -> Mesh {
        let positions = (0..8)
            .map(|i| {
                [
                    if i & 1 == 0 { lo[0] } else { hi[0] },
                    if i & 2 == 0 { lo[1] } else { hi[1] },
                    if i & 4 == 0 { lo[2] } else { hi[2] },
                ]
            })
            .collect();
        mesh(id, positions, BOX.to_vec())
    }
    fn translate(t: P) -> Matrix4 {
        let mut m = IDENTITY;
        for r in 0..3 {
            m[r][3] = t[r];
        }
        m
    }
    fn faces(asset: &ModelAsset, object: usize, list: &[usize]) -> FaceSet {
        let mesh = asset.objects[object].mesh;
        FaceSet::from_faces(
            asset,
            list.iter().map(|&face| FaceRef { object, mesh, face }),
        )
        .unwrap()
    }
    fn options(min: f64) -> GapOptions {
        GapOptions {
            min_separation_mm: min,
            margin_mm: 0.0,
            max_examples: 16,
        }
    }
    fn run_with(
        limits: &EditLimits,
        a: &ModelAsset,
        moved: &FaceSet,
        gap: &FaceSet,
        o: &GapOptions,
    ) -> ModelResult<GapReport> {
        let mut work = Work::new(limits).unwrap();
        check_protected_gap(a, moved, gap, o, &mut work)
    }
    fn check(a: &ModelAsset, moved: &FaceSet, gap: &FaceSet, o: &GapOptions) -> GapReport {
        let report = run_with(&EditLimits::default(), a, moved, gap, o).unwrap();
        assert_complete(&report);
        report
    }
    /// Independent accounting oracle: every pair is classified exactly once.
    fn assert_complete(r: &GapReport) {
        assert_eq!(r.pairs_in_scope, r.moved_faces * r.gap_faces);
        assert_eq!(
            r.pairs_pruned_by_bounds
                + r.pairs_proved_by_directions
                + r.pairs_below_minimum
                + r.pairs_unresolved,
            r.pairs_in_scope
        );
        assert_eq!(
            r.proven,
            r.pairs_below_minimum == 0 && r.pairs_unresolved == 0
        );
    }

    /// Plate (object 0, top at z = `top`) under a block whose mesh-local bottom is z = 0 and
    /// which is placed by z-scale 2 and z-translation `bottom`.
    fn two_blocks(top: f64, bottom: f64) -> ModelAsset {
        let mut place = translate([0.0, 0.0, bottom]);
        place[2][2] = 2.0;
        asset(
            vec![
                boxed("plate", [0.0; 3], [1.0, 1.0, top]),
                boxed("block", [0.0; 3], [1.0, 1.0, 0.4]),
            ],
            &[(0, IDENTITY), (1, place)],
        )
    }

    #[test]
    fn analytic_safe_gap_is_proved_in_world_frame() {
        // World gap 0.8 mm: plate top z = 1, block bottom at world z = 1.8.
        let a = two_blocks(1.0, 1.8);
        let (moved, gap) = (faces(&a, 0, &[2, 3]), faces(&a, 1, &[0, 1]));
        let r = check(&a, &moved, &gap, &options(0.5));
        assert!(r.proven);
        assert!(require_separation(&r).is_ok());
        assert_eq!((r.moved_faces, r.gap_faces, r.pairs_in_scope), (2, 2, 4));
        assert!(r.examples.is_empty());
        assert_eq!((r.frame, r.numeric_scope), ("world_mm", NUMERIC_SCOPE));
        assert_eq!(r.moved_membership_sha256, moved.membership_sha256());
        // The whole block (its local top 0.4 is world 2.6 under the z-scale) is proved too.
        let whole = faces(&a, 1, &(0..12).collect::<Vec<_>>());
        let r = check(&a, &moved, &whole, &options(0.5));
        assert!(r.proven);
        assert_eq!(r.pairs_in_scope, 24);
        // A minimum above the true 0.8 mm gap has a definite on-triangle witness.
        let r = check(&a, &moved, &gap, &options(0.85));
        assert!(!r.proven && r.pairs_below_minimum > 0);
        assert!(r.examples.iter().all(|e| {
            e.witness_upper_bound_mm
                .is_some_and(|u| (0.8..0.85).contains(&u))
        }));
        assert_eq!(
            require_separation(&r).unwrap_err().code,
            "edit_gap_below_minimum"
        );
    }

    /// The review's counterexample D: a gap surface of eight triangles at z = 1.8 whose centre
    /// vertex dips to z = 1.55, over a moved plate top at z = 1.3 (after a 0.3 mm offset).
    fn bumped_gap() -> ModelAsset {
        let mut positions = Vec::new();
        for j in 0..3 {
            for i in 0..3 {
                let z = if (i, j) == (1, 1) { 1.55 } else { 1.8 };
                positions.push([0.5 * i as f64, 0.5 * j as f64, z]);
            }
        }
        let mut triangles = Vec::new();
        for j in 0..2_u32 {
            for i in 0..2_u32 {
                let v = j * 3 + i;
                triangles.push([v, v + 3, v + 1]); // facing -z, toward the plate
                triangles.push([v + 1, v + 3, v + 4]);
            }
        }
        asset(
            vec![
                boxed("plate", [0.0; 3], [1.0, 1.0, 1.3]),
                mesh("bumped", positions, triangles),
            ],
            &[(0, IDENTITY), (1, IDENTITY)],
        )
    }

    #[test]
    fn narrowing_between_centroid_samples_is_refused() {
        let a = bumped_gap();
        let (moved, gap) = (
            faces(&a, 0, &[2, 3]),
            faces(&a, 1, &(0..8).collect::<Vec<_>>()),
        );
        // A sampled screen passes: every gap-face centroid is >= 0.4 mm above the plate top ...
        let gm = &a.meshes[1];
        for t in &gm.triangles {
            let z = t.iter().map(|&v| gm.positions[v as usize][2]).sum::<f64>() / 3.0;
            assert!(z - 1.3 >= 0.4, "centroid gap {}", z - 1.3);
        }
        // ... but the dip vertex is 0.25 mm above it: a definite on-triangle violation.
        let r = check(&a, &moved, &gap, &options(0.4));
        assert!(!r.proven && r.pairs_below_minimum > 0);
        let worst = r
            .examples
            .iter()
            .map(|e| {
                e.witness_upper_bound_mm
                    .expect("a below-minimum pair has a witness")
            })
            .fold(f64::INFINITY, f64::min);
        assert!(worst >= 0.25 && worst - 0.25 < 1e-12, "{worst}");
        // Exactly the six gap triangles using the dip vertex are unproved, against both plate
        // triangles (the dip lies over their shared diagonal); each pair is within 0.25 mm.
        assert_eq!((r.pairs_below_minimum, r.pairs_unresolved), (12, 0));
        assert!(r.examples.iter().all(|e| e.lower_bound_mm <= 0.25));
        let e = require_separation(&r).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("edit_gap_below_minimum", 1)
        );
        // Below the true 0.25 mm the same complete scope is proved.
        assert!(check(&a, &moved, &gap, &options(0.2)).proven);
        // Examples are bounded and truncation is disclosed.
        let few = GapOptions {
            max_examples: 1,
            ..options(0.4)
        };
        let r = check(&a, &moved, &gap, &few);
        assert_eq!(r.examples.len(), 1);
        assert!(r.examples_truncated);
    }

    fn plate_and_block(block_bottom: f64, placement: Matrix4) -> ModelAsset {
        asset(
            vec![
                boxed("plate", [0.0; 3], [1.0, 1.0, 1.0]),
                boxed("block", [0.0, 0.0, block_bottom], [1.0, 1.0, 3.0]),
            ],
            &[(0, placement), (1, placement)],
        )
    }

    #[test]
    fn near_threshold_and_precision_limited_gaps_stay_unresolved() {
        let moved_of = |a: &ModelAsset| faces(a, 0, &[2, 3]);
        let gap_of = |a: &ModelAsset| faces(a, 1, &[0, 1]);
        // Exactly at the minimum: outward rounding prevents a proof, and no witness is closer.
        let a = plate_and_block(1.5, IDENTITY);
        let r = check(&a, &moved_of(&a), &gap_of(&a), &options(0.5));
        assert!(!r.proven);
        assert_eq!(r.pairs_below_minimum, 0);
        assert!(r.pairs_unresolved > 0);
        assert!(
            r.examples
                .iter()
                .all(|e| e.status == PairStatus::Unresolved)
        );
        assert_eq!(
            require_separation(&r).unwrap_err().code,
            "edit_gap_unresolved"
        );
        // The explicit margin is required on top of the minimum: 0.6 mm cannot prove 0.5 + 0.2.
        let a = plate_and_block(1.6, IDENTITY);
        let margined = GapOptions {
            margin_mm: 0.2,
            ..options(0.5)
        };
        let r = check(&a, &moved_of(&a), &gap_of(&a), &margined);
        assert!(!r.proven && r.pairs_unresolved > 0 && r.pairs_below_minimum == 0);
        assert!(check(&a, &moved_of(&a), &gap_of(&a), &options(0.5)).proven);
        // Placed at z = 1e7 mm the proof is about the REPRESENTED world gap. Independent oracle:
        // the declared scope's own f64 expression m*p + t for this placement, and the spacing
        // 2^-29 of doubles in [2^23, 2^24), where 1e7 lies.
        let far = translate([0.0, 0.0, 1e7]);
        let world_z = |z: f64| 0.0 * 0.0 + 0.0 * 0.0 + 1.0 * z + 1e7;
        assert!((2f64.powi(23)..2f64.powi(24)).contains(&1e7));
        let ulp = 2f64.powi(-29);
        // A local excess of 5e-10 mm is below half that spacing: the represented gap is exactly
        // 0.5, so nothing sound can prove it, and no witness is below 0.5 either.
        assert_eq!(world_z(1.5 + 5e-10) - world_z(1.0), 0.5);
        let a = plate_and_block(1.5 + 5e-10, far);
        let r = check(&a, &moved_of(&a), &gap_of(&a), &options(0.5));
        assert!(!r.proven && r.pairs_below_minimum == 0 && r.pairs_unresolved > 0);
        // A local excess of 1e-9 mm is above half the spacing: the represented bottom rounds up
        // one step, the represented gap is 0.5 + 2^-29 exactly, and the exact axis subtraction
        // proves it (this is the rounded-world scope, not a real-arithmetic claim).
        assert_eq!(world_z(1.5 + 1e-9) - world_z(1.0), 0.5 + ulp);
        let a = plate_and_block(1.5 + 1e-9, far);
        let r = check(&a, &moved_of(&a), &gap_of(&a), &options(0.5));
        assert!(r.proven);
        // Yet a declared margin of one spacing is not provable at the same placement.
        let one_step = GapOptions {
            margin_mm: ulp,
            ..options(0.5)
        };
        let r = check(&a, &moved_of(&a), &gap_of(&a), &one_step);
        assert!(!r.proven && r.pairs_below_minimum == 0);
        // A 1 um excess at the same placement is proved.
        let a = plate_and_block(1.501, far);
        assert!(check(&a, &moved_of(&a), &gap_of(&a), &options(0.5)).proven);
    }

    #[test]
    fn crossing_and_coplanar_overlap_are_never_proved() {
        let plate = boxed("plate", [0.0; 3], [1.0, 1.0, 1.0]);
        // Pierces the top with a vertex 0.1 mm below it: a definite violation.
        let pierce = mesh(
            "pierce",
            vec![[0.2, 0.2, 0.9], [0.8, 0.2, 1.1], [0.5, 0.8, 1.1]],
            vec![[0, 1, 2]],
        );
        // A thin strip crossing the top whose vertices are all far from the plate: no close
        // witness is found, but it is never proved separated either.
        let strip = mesh(
            "strip",
            vec![[-2.0, 0.5, 0.3], [3.0, 0.5, 1.7], [3.0, 0.6, 1.7]],
            vec![[0, 1, 2]],
        );
        // Lies in the top plane over the plate: distance 0.
        let flat = mesh(
            "flat",
            vec![[0.1, 0.1, 1.0], [0.9, 0.1, 1.0], [0.5, 0.9, 1.0]],
            vec![[0, 1, 2]],
        );
        let a = asset(
            vec![plate, pierce, strip, flat],
            &[(0, IDENTITY), (1, IDENTITY), (2, IDENTITY), (3, IDENTITY)],
        );
        let moved = faces(&a, 0, &[2, 3]);
        let r = check(&a, &moved, &faces(&a, 1, &[0]), &options(0.3));
        assert!(!r.proven && r.pairs_below_minimum > 0);
        let r = check(&a, &moved, &faces(&a, 2, &[0]), &options(0.3));
        assert!(!r.proven);
        assert!(r.examples.iter().all(|e| e.lower_bound_mm == 0.0));
        let r = check(&a, &moved, &faces(&a, 3, &[0]), &options(0.3));
        assert!(!r.proven && r.pairs_below_minimum > 0);
        // The on-triangle witness is exact; only outward rounding separates it from 0.
        assert!(
            r.examples
                .iter()
                .any(|e| e.witness_upper_bound_mm.is_some_and(|u| u < 1e-12))
        );
        // Adjacent faces (sharing plate vertices) have a zero witness and are never proved.
        let r = check(&a, &moved, &faces(&a, 0, &[4, 5]), &options(0.3));
        assert!(!r.proven && r.pairs_below_minimum > 0);
    }

    #[test]
    fn invalid_scope_and_options_refuse() {
        let a = two_blocks(1.0, 1.8);
        let (moved, gap) = (faces(&a, 0, &[2, 3]), faces(&a, 1, &[0, 1]));
        let refuse = |m: &FaceSet, g: &FaceSet, o: &GapOptions| {
            run_with(&EditLimits::default(), &a, m, g, o).unwrap_err()
        };
        let e = refuse(&moved, &faces(&a, 0, &[3]), &options(0.5));
        assert_eq!((e.code.as_str(), e.exit_code), ("edit_invalid", 2));
        assert_eq!(
            refuse(&moved, &FaceSet::default(), &options(0.5)).code,
            "edit_invalid"
        );
        for bad in [
            options(0.0),
            options(f64::NAN),
            options(f64::INFINITY),
            GapOptions {
                margin_mm: -1.0,
                ..options(0.5)
            },
            GapOptions {
                max_examples: MAX_EXAMPLES + 1,
                ..options(0.5)
            },
        ] {
            assert_eq!(refuse(&moved, &gap, &bad).exit_code, 2);
        }
        // A set built for a larger asset names an object this asset does not have.
        let larger = asset(
            vec![
                boxed("plate", [0.0; 3], [1.0; 3]),
                boxed("block", [0.0; 3], [1.0; 3]),
                boxed("extra", [0.0; 3], [1.0; 3]),
            ],
            &[(0, IDENTITY), (1, IDENTITY), (2, IDENTITY)],
        );
        assert_eq!(
            refuse(&moved, &faces(&larger, 2, &[0]), &options(0.5)).code,
            "edit_invalid"
        );
        // A transform whose world image overflows is refused as input, never "proved".
        let mut huge = a.clone();
        huge.objects[1].transform[2][2] = f64::MAX;
        huge.meshes[1].positions[0][2] = 4.0;
        let e = run_with(&EditLimits::default(), &huge, &moved, &gap, &options(0.5)).unwrap_err();
        assert_eq!(e.code, "edit_invalid");
        // The unread last row still counts: a projective or nonfinite row 3 is refused with no
        // proof, although rows 0..=2 alone would place the same safe 0.8 mm gap.
        for (column, value) in [(3, 2.0), (0, 0.5), (2, f64::NAN), (3, f64::INFINITY)] {
            let mut bad = a.clone();
            bad.objects[1].transform[3][column] = value;
            let e =
                run_with(&EditLimits::default(), &bad, &moved, &gap, &options(0.5)).unwrap_err();
            assert_eq!((e.code.as_str(), e.exit_code), ("edit_invalid", 2));
            assert!(e.message.contains("finite affine"), "{}", e.message);
        }
        // So is a nonfinite entry of the moved object's placement.
        let mut bad = a.clone();
        bad.objects[0].transform[1][2] = f64::NAN;
        let e = run_with(&EditLimits::default(), &bad, &moved, &gap, &options(0.5)).unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("edit_invalid", 2));
    }

    #[test]
    fn overflowing_witness_distances_are_absent_not_infinite() {
        // Finite vertices whose differences overflow: no witness distance is finite ...
        let a = [[1e308, 0.0, 0.0], [1e308, 1.0, 0.0], [1e308, 0.0, 1.0]];
        let b = [[-1e308, 0.0, 0.0], [-1e308, 1.0, 0.0], [-1e308, 0.0, 1.0]];
        assert_eq!(witness_upper_bound(&a, &b), None);
        // ... while the outward-rounded projection still proves a valid (finite) lower bound:
        // an overflowed difference rounds down to f64::MAX, below the real 2e308.
        let lower = separation_lower_bound(&a, &b);
        assert!(lower.is_finite() && lower > 1e308, "{lower}");
        let example = GapExample {
            moved: FaceRef {
                object: 0,
                mesh: 0,
                face: 0,
            },
            gap: FaceRef {
                object: 1,
                mesh: 1,
                face: 0,
            },
            status: PairStatus::Unresolved,
            lower_bound_mm: 0.0,
            witness_upper_bound_mm: None,
        };
        let json = serde_json::to_value(&example).unwrap();
        assert!(json["witness_upper_bound_mm"].is_null());
        assert_eq!(json["status"], "unresolved");
    }

    #[test]
    fn budget_and_cancellation_refuse_without_retained_charges() {
        let a = bumped_gap();
        let (moved, gap) = (
            faces(&a, 0, &[2, 3]),
            faces(&a, 1, &(0..8).collect::<Vec<_>>()),
        );
        let o = options(0.4);
        for limits in [
            EditLimits {
                max_bytes: 64,
                ..EditLimits::default()
            },
            EditLimits {
                max_work_steps: 8,
                ..EditLimits::default()
            },
        ] {
            let mut work = Work::new(&limits).unwrap();
            let e = check_protected_gap(&a, &moved, &gap, &o, &mut work).unwrap_err();
            assert_eq!((e.code.as_str(), e.exit_code), ("edit_budget_exceeded", 2));
            assert_eq!(work.resident_bytes(), 0);
        }
        let flag = Arc::new(AtomicBool::new(false));
        let limits = EditLimits {
            cancellation: Some(flag.clone()),
            ..EditLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        flag.store(true, Ordering::Relaxed);
        let e = check_protected_gap(&a, &moved, &gap, &o, &mut work).unwrap_err();
        assert_eq!(e.exit_code, 130);
        assert_eq!(work.resident_bytes(), 0);
        // A successful run keeps only its retained report data charged.
        let limits = EditLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let r = check_protected_gap(&a, &moved, &gap, &o, &mut work).unwrap();
        assert_eq!(
            work.resident_bytes(),
            (r.examples.capacity() * size_of::<GapExample>()) as u64 + 128
        );
        assert_eq!(r.work_steps, work.steps());
    }
}
