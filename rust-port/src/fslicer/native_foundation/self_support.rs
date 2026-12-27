//! Bounded continuous WIDTH proof, not overlap area or centreline samples.
//! Full containment and a swept-disk diameter bound handle closed-wall corners.
//! The exact half-width threshold additionally admits axis-aligned parallel
//! beads extending past the entire required round sweep.
//! Every method proves the SAME centreline-diameter definition below, using
//! same-object prior beads whose exact top tick equals the required bottom.
//! Only the on-grid axis-aligned strip proof admits the exact-half boundary
//! without an epsilon margin; oblique/off-grid exact-half cases may be unresolved.
//! This is not full footprint contact, outer-endcap area, or bridge qualification.
use super::{
    BedDomain, Capsule, FrozenPolicy, bed_contains, capsules, d, dependency, distance, hash, p,
    understood,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// For every current centreline point p and every unit direction u, with current
/// radius R, the one-dimensional length of {t in [-R,R]: p+t*u is in the union
/// of eligible actual prior bead sweeps}, divided by 2R, is at least the frozen
/// fraction. Endpoints and vertices are included as centres. This says nothing
/// about every transverse slice in an outer endcap or full capsule contact area.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidthDefinition {
    EveryCentrelineCenteredDiameter,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidthProofMethod {
    /// Entire required capsule is inside one actual previous capsule.
    FullCapsuleContainment,
    /// Every diameter through every current centreline point, including the
    /// endpoint-centred disks. Does NOT claim the same fraction for transverse
    /// slices beyond an endpoint, full capsule area, or contact coverage.
    SweptDiskDiameterBound,
    /// Every centreline-centred diameter, including oblique directions, proved
    /// by constant actual parallel strips and exact transverse-interval extrema.
    ConstantParallelStrip,
    /// Inward actual prior rectangles cover an outward centered disk corridor.
    CenteredCorridorRectangleUnion,
    /// Inward actual capsule/rectangle unions cover entire centre/slope cells.
    ContinuousDiameterUnion,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidthSpanWitness {
    pub required_span: usize,
    /// Lower bound under WidthDefinition::EveryCentrelineCenteredDiameter.
    /// All methods share that domain; this is never an overlap AREA fraction.
    pub minimum_width_fraction: f64,
    pub method: WidthProofMethod,
    pub supporting_paths: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidthOverlapWitness {
    pub proved: bool,
    pub required_path: String,
    pub required_fraction: f64,
    pub spans: Vec<WidthSpanWitness>,
    pub supporting_paths: Vec<String>,
    pub unresolved_span: Option<usize>,
    pub unresolved_point_mm: Option<[f64; 2]>,
    pub unresolved_reason: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CircularSeedKind {
    AnchoredRow,
    SupportedJunction,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModelRoot {
    BedPlane,
    PriorModelDeposition {
        overlap: WidthOverlapWitness,
    },
    /// Real contact foundation or its width-supported descendants, not a bed
    /// root or a process-qualified model. None is reserved for the contact path
    /// itself; Some proves this descendant's actual same-object prior width.
    PendingContactProcess {
        contact_paths: Vec<String>,
        overlap: Option<WidthOverlapWitness>,
    },
    /// A rederived anchored-row or independently full-footprint-supported
    /// junction seed (None), or an actual width-supported descendant. The
    /// replayed certificate map distinguishes the two seed classes.
    /// Contact roots in a mixed supporting union remain separately pending.
    PendingBridgeProcess {
        bridge_paths: Vec<String>,
        contact_paths: Vec<String>,
        overlap: Option<WidthOverlapWitness>,
        /// Only a seed has a kind. Descendants cite actual seed IDs and keep
        /// their own independent previous-width overlap proof.
        seed_kind: Option<CircularSeedKind>,
    },
    Unsupported {
        code: String,
        overlap: Option<WidthOverlapWitness>,
    },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRootWitness {
    pub path_id: String,
    pub object_id: String,
    pub path_sha256: String,
    pub top_z_mm: f64,
    pub bead_bottom_z_mm: f64,
    pub root: ModelRoot,
}

/// Half-quantum integer units retain odd-tick bead widths exactly. This proof
/// admits only geometry already on the declared grid, within representation
/// roundoff; it never rounds a real displacement or edits an input path.
fn grid(v: f64, q: &p::Quantizer) -> p::Result<Option<i64>> {
    let tick = q.tick(v)?;
    let exact = q.mm(tick);
    Ok(((v - exact).abs() <= 4. * f64::EPSILON * v.abs().max(exact.abs()).max(1.)).then_some(tick))
}
struct AxisSpan {
    axis: usize,
    lo: i64,
    hi: i64,
    transverse: i64,
    radius: i64,
}
fn axis_span(c: Capsule<'_>, q: &p::Quantizer) -> p::Result<Option<AxisSpan>> {
    let mut xy = [[0_i64; 2]; 2];
    for (i, point) in [c.a, c.z].iter().enumerate() {
        for k in 0..2 {
            let Some(t) = grid(point[k], q)? else {
                return Ok(None);
            };
            xy[i][k] = 2 * t;
        }
    }
    let Some(radius) = grid(2. * c.radius, q)? else {
        return Ok(None);
    };
    if radius <= 0 {
        return Ok(None);
    }
    let axis = if xy[0][1] == xy[1][1] && xy[0][0] != xy[1][0] {
        0
    } else if xy[0][0] == xy[1][0] && xy[0][1] != xy[1][1] {
        1
    } else {
        return Ok(None);
    };
    Ok(Some(AxisSpan {
        axis,
        lo: xy[0][axis].min(xy[1][axis]),
        hi: xy[0][axis].max(xy[1][axis]),
        transverse: xy[0][1 - axis],
        radius,
    }))
}

/// Let I be the merged transverse intervals, relative to any current centreline
/// point. Every admitted prior straight segment spans [lo-R,hi+R], so I is
/// present throughout every centreline-centred radius-R disk. For a diameter
/// direction with transverse component s != 0, put h=|s|R. Its covered fraction
/// is exactly length(I intersect [-h,h])/(2h): the coordinate change y=s*t
/// multiplies covered and total lengths equally. Thus all oblique directions
/// are covered by h in (0,R]. For s=0 the diameter is wholly supported iff 0 is
/// in I; any positive h->0 bound implies this (even at an interval endpoint).
/// Between |interval endpoint| breakpoints the numerator is affine in h, so the
/// ratio is monotone. Exact breakpoint and h->0 checks prove the continuum,
/// not sampled angles. I is a subset of actual prior sweeps, never filled gaps.
fn minimum_fraction(
    intervals: &[(i64, i64)],
    radius: i64,
    b: &mut p::WorkBudget,
) -> p::Result<(i64, i64)> {
    b.charge((intervals.len() as u64 * 2 + 1) * 32, 1)?;
    let mut breaks = vec![radius];
    let mut limit = (0, 1);
    for &(lo, hi) in intervals {
        b.charge(0, 1)?;
        if lo < 0 && hi > 0 {
            limit = (1, 1);
        } else if ((lo == 0 && hi > 0) || (lo < 0 && hi == 0)) && limit.0 == 0 {
            limit = (1, 2);
        }
        for h in [lo.abs(), hi.abs()] {
            if h > 0 && h < radius {
                breaks.push(h);
            }
        }
    }
    let mut least = limit;
    for h in breaks {
        let mut width = 0;
        for &(lo, hi) in intervals {
            b.charge(0, 1)?;
            width += (hi.min(h) - lo.max(-h)).max(0);
        }
        if i128::from(width) * i128::from(least.1) < i128::from(least.0) * i128::from(2 * h) {
            least = (width, 2 * h);
        }
    }
    Ok(least)
}

// A sufficient union proof: the closed square corridor below contains a disk
// of radius required_fraction * R at EVERY current centreline point. Covering
// that corridor by actual prior-bead central rectangles therefore covers at
// least required_fraction of EVERY centered diameter, including endpoints and
// every direction. It does not infer support from area, samples or mesh solids.
//
// Only axis-aligned straight prior spans contribute their central rectangles;
// round endcaps are deliberately omitted. Prior bounds round inward and the
// required corridor rounds outward. The union decision uses only comparisons
// between these finite binary endpoints; no polygon reconstruction or snapping
// changes them. A positive result proves the continuum; inconclusive cases keep
// the earlier proof/refusal. Crossed dense rasters are one useful supported case.
// Error-free TwoSum keeps exact shared rectangle boundaries equal while
// enclosing only inexact arithmetic. This is a numerical bound, no tolerance.
pub(super) fn support_sum(a: f64, b: f64) -> [f64; 2] {
    let sum = a + b;
    let bv = sum - a;
    let error = (a - (sum - bv)) + (b - bv);
    [
        if error < 0. { sum.next_down() } else { sum },
        if error > 0. { sum.next_up() } else { sum },
    ]
}

fn corridor_union<'a>(
    current: Capsule<'_>,
    supports: &[Capsule<'a>],
    fraction: f64,
    budget: &mut p::WorkBudget,
) -> p::Result<Option<Vec<&'a str>>> {
    if !fraction.is_finite()
        || fraction <= 0.
        || fraction > 1.
        || !current.radius.is_finite()
        || current.radius <= 0.
        || !current
            .a
            .iter()
            .chain(current.z.iter())
            .all(|v| v.is_finite())
    {
        return Ok(None);
    }
    let radius = (current.radius * fraction).next_up();
    let required = [
        [
            support_sum(current.a[0].min(current.z[0]), -radius)[0],
            support_sum(current.a[1].min(current.z[1]), -radius)[0],
        ],
        [
            support_sum(current.a[0].max(current.z[0]), radius)[1],
            support_sum(current.a[1].max(current.z[1]), radius)[1],
        ],
    ];
    if !required.iter().flatten().all(|v| v.is_finite())
        || (0..2).any(|k| required[0][k] >= required[1][k])
    {
        return Ok(None);
    }
    budget.temporary(|budget| {
        // Exact-capacity rectangle, X-boundary, Y-interval and path-ID buffers.
        // Fixed headroom includes Vec headers and the surviving ID vector.
        let bytes = (supports.len() as u64)
            .checked_mul(256)
            .and_then(|v| v.checked_add(1024))
            .ok_or_else(|| p::error("resource_budget", "Support rectangle reservation overflow"))?;
        budget.charge(bytes, supports.len() as u64)?;
        struct Rect<'a> {
            bounds: [[f64; 2]; 2],
            path: &'a str,
        }
        let mut rects = Vec::with_capacity(supports.len());
        let mut xs = Vec::with_capacity(supports.len().saturating_mul(2).saturating_add(2));
        xs.extend([required[0][0], required[1][0]]);
        for s in supports {
            // min/max drop NaNs: validate before clipping so malformed spans
            // cannot turn into a fabricated full-corridor rectangle.
            if !s.radius.is_finite()
                || s.radius <= 0.
                || !s.a.iter().chain(s.z.iter()).all(|v| v.is_finite())
            {
                return Ok((None, 0));
            }
            let axis = if s.a[1] == s.z[1] && s.a[0] != s.z[0] {
                0
            } else if s.a[0] == s.z[0] && s.a[1] != s.z[1] {
                1
            } else {
                continue;
            };
            let cross = 1 - axis;
            let mut bounds = [[0.; 2]; 2];
            bounds[0][axis] = s.a[axis].min(s.z[axis]);
            bounds[1][axis] = s.a[axis].max(s.z[axis]);
            bounds[0][cross] = support_sum(s.a[cross], -s.radius)[1];
            bounds[1][cross] = support_sum(s.a[cross], s.radius)[0];
            if !bounds.iter().flatten().all(|v| v.is_finite()) {
                return Ok((None, 0));
            }
            for k in 0..2 {
                bounds[0][k] = bounds[0][k].max(required[0][k]);
                bounds[1][k] = bounds[1][k].min(required[1][k]);
            }
            if (0..2).any(|k| bounds[0][k] >= bounds[1][k]) {
                continue;
            }
            xs.extend([bounds[0][0], bounds[1][0]]);
            rects.push(Rect {
                bounds,
                path: s.path,
            });
        }
        if rects.is_empty() {
            return Ok((None, 0));
        }
        budget.charge(
            0,
            (xs.len() as u64).saturating_mul(xs.len().max(1).ilog2() as u64 + 1),
        )?;
        xs.sort_unstable_by(f64::total_cmp);
        xs.dedup();
        let mut ys: Vec<[f64; 2]> = Vec::with_capacity(rects.len());
        // Every rectangle is closed. Coverage of every nonempty X slab by
        // rectangles spanning the entire slab includes all shared boundaries
        // and the outer endpoints, so no isolated boundary point is omitted.
        for pair in xs.windows(2) {
            budget.charge(0, rects.len() as u64)?;
            ys.clear();
            for r in &rects {
                if r.bounds[0][0] <= pair[0] && r.bounds[1][0] >= pair[1] {
                    ys.push([r.bounds[0][1], r.bounds[1][1]]);
                }
            }
            budget.charge(
                0,
                (ys.len() as u64).saturating_mul(ys.len().max(1).ilog2() as u64 + 1),
            )?;
            ys.sort_unstable_by(|a, z| a[0].total_cmp(&z[0]).then(a[1].total_cmp(&z[1])));
            let mut covered = required[0][1];
            for interval in &ys {
                if interval[0] > covered {
                    return Ok((None, 0));
                }
                covered = covered.max(interval[1]);
                if covered >= required[1][1] {
                    break;
                }
            }
            if covered < required[1][1] {
                return Ok((None, 0));
            }
        }
        let mut used: Vec<_> = rects.iter().map(|r| r.path).collect();
        budget.charge(
            0,
            (used.len() as u64).saturating_mul(used.len().max(1).ilog2() as u64 + 1),
        )?;
        used.sort_unstable();
        used.dedup();
        let retained = 64 + used.capacity() as u64 * std::mem::size_of::<&str>() as u64;
        Ok((Some(used), retained))
    })
}

// Closed interval arithmetic on finite binary inputs. Every operation rounds
// outwards; disk/box clipping then selects the INNER endpoints. No distance or
// angular tolerance is added to actual support geometry.
#[derive(Clone, Copy)]
struct Bound(f64, f64);
impl Bound {
    fn exact(v: f64) -> Self {
        Self(v, v)
    }
    fn add(self, v: Self) -> Self {
        Self((self.0 + v.0).next_down(), (self.1 + v.1).next_up())
    }
    fn sub(self, v: Self) -> Self {
        Self((self.0 - v.1).next_down(), (self.1 - v.0).next_up())
    }
    fn mul(self, v: Self) -> Self {
        let a = [self.0 * v.0, self.0 * v.1, self.1 * v.0, self.1 * v.1];
        Self(
            a.into_iter().fold(f64::INFINITY, f64::min).next_down(),
            a.into_iter().fold(f64::NEG_INFINITY, f64::max).next_up(),
        )
    }
    fn square(self) -> Self {
        let max = self.0.abs().max(self.1.abs());
        let min = if self.0 <= 0. && self.1 >= 0. {
            0.
        } else {
            self.0.abs().min(self.1.abs())
        };
        Self((min * min).next_down().max(0.), (max * max).next_up())
    }
    fn positive_div(self, v: Self) -> Self {
        debug_assert!(v.0 > 0.);
        self.mul(Self((1. / v.1).next_down(), (1. / v.0).next_up()))
    }
}
struct SupportBox {
    bounds: [[f64; 2]; 2],
    parents: Vec<usize>,
}
#[derive(Clone, Copy)]
struct DiameterCell {
    lo: f64,
    hi: f64,
    slope: [f64; 2],
    wedge: usize,
    depth: u8,
}
#[derive(Clone, Copy)]
struct Chord {
    lo: f64,
    hi: f64,
    // Box parents or one original capsule index; never synthetic ancestry.
    index: usize,
    is_box: bool,
}
fn box_chord(bounds: [[f64; 2]; 2], point: [f64; 2], v: [f64; 2], half: f64) -> Option<[f64; 2]> {
    if !half.is_finite() || !bounds.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    let mut result = [-half, half];
    for k in 0..2 {
        if bounds[0][k] >= bounds[1][k] {
            return None;
        }
        if v[k] == 0. {
            if point[k] < bounds[0][k] || point[k] > bounds[1][k] {
                return None;
            }
        } else {
            let a = Bound::exact(bounds[0][k]).sub(Bound::exact(point[k]));
            let z = Bound::exact(bounds[1][k]).sub(Bound::exact(point[k]));
            let interval = if v[k] > 0. {
                [(a.1 / v[k]).next_up(), (z.0 / v[k]).next_down()]
            } else {
                [(z.0 / v[k]).next_up(), (a.1 / v[k]).next_down()]
            };
            result[0] = result[0].max(interval[0]);
            result[1] = result[1].min(interval[1]);
        }
    }
    (result[0] < result[1]).then_some(result)
}
fn disk_chord(
    centre: [f64; 2],
    radius: f64,
    point: [f64; 2],
    v: [f64; 2],
    half: f64,
) -> Option<[f64; 2]> {
    if radius <= 0. {
        return None;
    }
    let dx = Bound::exact(centre[0]).sub(Bound::exact(point[0]));
    let dy = Bound::exact(centre[1]).sub(Bound::exact(point[1]));
    let vx = Bound::exact(v[0]);
    let vy = Bound::exact(v[1]);
    let norm2 = vx.square().add(vy.square());
    let dot = dx.mul(vx).add(dy.mul(vy));
    let cross = dx.mul(vy).sub(dy.mul(vx));
    let discriminant = Bound::exact(radius).square().mul(norm2).sub(cross.square());
    if discriminant.0 <= 0. || !discriminant.0.is_finite() {
        return None;
    }
    let centre = dot.positive_div(norm2);
    let inner_half = (discriminant.0.sqrt().next_down() / norm2.1).next_down();
    let lo = (centre.1 - inner_half).next_up().max(-half);
    let hi = (centre.0 + inner_half).next_down().min(half);
    (lo < hi).then_some([lo, hi])
}

// Exact unions of axis rectangles with an identical other-axis extent remain
// rectangles. Merge BEFORE erosion: separately eroding almost-abutting rows
// would invent unsupported seams in a genuinely continuous deposited band.
fn merge_support_boxes(
    mut boxes: Vec<SupportBox>,
    axis: usize,
    b: &mut p::WorkBudget,
) -> p::Result<Vec<SupportBox>> {
    let cross = 1 - axis;
    b.charge(
        0,
        boxes.len() as u64 * (boxes.len().max(1).ilog2() as u64 + 2),
    )?;
    boxes.sort_unstable_by(|a, z| {
        a.bounds[0][cross]
            .total_cmp(&z.bounds[0][cross])
            .then(a.bounds[1][cross].total_cmp(&z.bounds[1][cross]))
            .then(a.bounds[0][axis].total_cmp(&z.bounds[0][axis]))
            .then(a.bounds[1][axis].total_cmp(&z.bounds[1][axis]))
    });
    let mut out: Vec<SupportBox> = Vec::with_capacity(boxes.len());
    for mut next in boxes {
        b.charge(0, 1 + next.parents.len() as u64)?;
        if let Some(last) = out.last_mut() {
            if last.bounds[0][cross] == next.bounds[0][cross]
                && last.bounds[1][cross] == next.bounds[1][cross]
                && next.bounds[0][axis] <= last.bounds[1][axis]
            {
                last.bounds[1][axis] = last.bounds[1][axis].max(next.bounds[1][axis]);
                last.parents.append(&mut next.parents);
                continue;
            }
        }
        out.push(next);
    }
    Ok(out)
}

/// An inward rectangle from an actual capsule, including a shallow oblique
/// body. At every longitudinal coordinate between the endpoints there is an
/// actual centreline point at that coordinate. Its transverse coordinate lies
/// between the endpoint extrema. Intersecting ALL those transverse radius
/// intervals therefore stays within distance r of that real centreline point:
/// [min(a_u,z_u),max(a_u,z_u)] x [max(a_v,z_v)-r,min(a_v,z_v)+r].
/// No line direction or bead is snapped. Empty intersections give no proof.
/// Axis-aligned spans reproduce the existing central body exactly.
fn diameter_support_body(s: Capsule<'_>) -> Option<[[f64; 2]; 2]> {
    if !s.radius.is_finite() || s.radius <= 0. || !s.a.into_iter().chain(s.z).all(f64::is_finite) {
        return None;
    }
    let delta = [(s.z[0] - s.a[0]).abs(), (s.z[1] - s.a[1]).abs()];
    if !delta.into_iter().all(f64::is_finite) || delta == [0., 0.] {
        return None;
    }
    let axis = usize::from(delta[1] > delta[0]);
    let cross = 1 - axis;
    let mut lo = std::array::from_fn(|k| s.a[k].min(s.z[k]));
    let mut hi = std::array::from_fn(|k| s.a[k].max(s.z[k]));
    lo[cross] = support_sum(s.a[cross].max(s.z[cross]), -s.radius)[1];
    hi[cross] = support_sum(s.a[cross].min(s.z[cross]), s.radius)[0];
    (0..2)
        .all(|k| lo[k].is_finite() && hi[k].is_finite() && lo[k] < hi[k])
        .then_some([lo, hi])
}

/// Bound every exact current centre p(t)=a+t(z-a), t in [lo,hi], around one
/// representable centre used for chord clipping. Endpoint interpolation uses
/// outward arithmetic, so the displacement also includes subtraction,
/// multiplication and chosen-midpoint rounding, not only half the span length.
/// An affine segment is inside the interval hull of its two endpoints.
fn oblique_center_cell(
    current: Capsule<'_>,
    lo: f64,
    hi: f64,
    middle: f64,
) -> Option<([f64; 2], f64)> {
    let mut point = [0.; 2];
    let mut displacement = [0.; 2];
    for k in 0..2 {
        let delta = Bound::exact(current.z[k]).sub(Bound::exact(current.a[k]));
        let at = |t| Bound::exact(current.a[k]).add(delta.mul(Bound::exact(t)));
        let left = at(lo);
        let right = at(hi);
        let mid = at(middle);
        let lower = left.0.min(right.0);
        let upper = left.1.max(right.1);
        point[k] = mid.0 * 0.5 + mid.1 * 0.5;
        displacement[k] = [lower, upper]
            .into_iter()
            .map(|edge| {
                let difference = Bound::exact(edge).sub(Bound::exact(point[k]));
                difference.0.abs().max(difference.1.abs())
            })
            .fold(0., f64::max)
            .next_up();
        if !point[k].is_finite() || !displacement[k].is_finite() {
            return None;
        }
    }
    let radial = Bound::exact(displacement[0])
        .square()
        .add(Bound::exact(displacement[1]).square())
        .1
        .sqrt()
        .next_up();
    radial.is_finite().then_some((point, radial))
}

// For each closed cell of centre positions and slopes, intersect the diameter
// at its midpoint with inward actual boxes/disks eroded by
//     delta_position + R * delta_slope.
// Write the two direction wedges as v(s)=(1,s) and (s,1), s in [-1,1]. They
// cover every unoriented diameter, without trigonometry or sampled authority.
// Restrict t to [-R/max|v|,R/max|v|]. For any point/slope in the cell, movement
// of p+t*v(s) from the midpoint is <= delta_position + R*delta_slope. Axis
// centres retain their original coordinate cells; oblique centres use their
// exact affine parameter t in [0,1] with outward position displacement. Thus each
// retained interval is IN support for the WHOLE cell. Its physical length is
// at least its parameter length * min|v|. Summing the UNION proves the original
// every-centred-diameter definition. Splitting inconclusive cells does not
// change geometry. An unresolved depth bound returns no proof, never success.
fn diameter_union<'a>(
    current: Capsule<'_>,
    supports: &[Capsule<'a>],
    fraction: f64,
    b: &mut p::WorkBudget,
) -> p::Result<Option<Vec<&'a str>>> {
    b.charge(0, supports.len() as u64 + 1)?;
    if !fraction.is_finite()
        || fraction <= 0.
        || fraction > 1.
        || !current.radius.is_finite()
        || current.radius <= 0.
        || !current.a.into_iter().chain(current.z).all(f64::is_finite)
        || current.a == current.z
        || supports.iter().any(|s| {
            !s.radius.is_finite()
                || s.radius <= 0.
                || !s.a.into_iter().chain(s.z).all(f64::is_finite)
        })
    {
        return Ok(None);
    }
    let axis = if current.a[1] == current.z[1] && current.a[0] != current.z[0] {
        Some(0)
    } else if current.a[0] == current.z[0] && current.a[1] != current.z[1] {
        Some(1)
    } else {
        None
    };
    b.temporary(|b| {
        // At most N inner boxes, two simultaneously live box arrays, <=4N
        // parent slots across Vec growth, 3N chords and N bools. The 1024 bytes/N
        // reservation exceeds these typed buffers, transient parent copies and
        // the <=2N capacity of the surviving borrowed-ID vector;
        // fixed 16KiB covers the <=26-cell DFS stack and Vec headers. Only
        // surviving borrowed IDs escape; all work survives the scratch scope.
        let reserve = (supports.len() as u64)
            .checked_mul(1024)
            .and_then(|n| n.checked_add(16 * 1024))
            .ok_or_else(|| p::error("resource_budget", "Diameter proof reservation overflow"))?;
        b.charge(reserve, supports.len() as u64)?;
        let mut boxes = Vec::with_capacity(supports.len());
        for (i, s) in supports.iter().enumerate() {
            b.charge(0, 16)?;
            if let Some(bounds) = diameter_support_body(*s) {
                boxes.push(SupportBox {
                    bounds,
                    parents: vec![i],
                });
            }
        }
        let boxes = merge_support_boxes(merge_support_boxes(boxes, 0, b)?, 1, b)?;
        let mut used = vec![false; supports.len()];
        let mut chords = Vec::<Chord>::with_capacity(3 * supports.len());
        let mut stack = Vec::with_capacity(26);
        for wedge in [0, 1] {
            stack.push(DiameterCell {
                lo: axis.map_or(0., |k| current.a[k].min(current.z[k])),
                hi: axis.map_or(1., |k| current.a[k].max(current.z[k])),
                slope: [-1., 1.],
                wedge,
                depth: 0,
            });
            while let Some(cell) = stack.pop() {
                b.charge(0, 64 + boxes.len() as u64 * 32 + supports.len() as u64 * 8)?;
                let middle = cell.lo * 0.5 + cell.hi * 0.5;
                let slope = cell.slope[0] * 0.5 + cell.slope[1] * 0.5;
                let Some((point, delta_p)) = (if let Some(axis) = axis {
                    let mut point = current.a;
                    point[axis] = middle;
                    Some((
                        point,
                        (middle - cell.lo)
                            .abs()
                            .max((cell.hi - middle).abs())
                            .next_up(),
                    ))
                } else {
                    oblique_center_cell(current, cell.lo, cell.hi, middle)
                }) else {
                    return Ok((None, 0));
                };
                let delta_s = (slope - cell.slope[0])
                    .abs()
                    .max((cell.slope[1] - slope).abs())
                    .next_up();
                let erosion = (delta_p + (current.radius * delta_s).next_up()).next_up();
                if !erosion.is_finite() {
                    return Ok((None, 0));
                }
                let min_s = if cell.slope[0] <= 0. && cell.slope[1] >= 0. {
                    0.
                } else {
                    cell.slope[0].abs().min(cell.slope[1].abs())
                };
                let max_s = cell.slope[0].abs().max(cell.slope[1].abs());
                let min_norm = Bound::exact(1.)
                    .add(Bound::exact(min_s).square())
                    .0
                    .sqrt()
                    .next_down();
                let max_norm = Bound::exact(1.)
                    .add(Bound::exact(max_s).square())
                    .1
                    .sqrt()
                    .next_up();
                let half = (current.radius / max_norm).next_down();
                let v = if cell.wedge == 0 {
                    [1., slope]
                } else {
                    [slope, 1.]
                };
                chords.clear();
                for (i, rect) in boxes.iter().enumerate() {
                    let mut inner = rect.bounds;
                    for k in 0..2 {
                        inner[0][k] = (inner[0][k] + erosion).next_up();
                        inner[1][k] = (inner[1][k] - erosion).next_down();
                    }
                    if let Some([lo, hi]) = box_chord(inner, point, v, half) {
                        chords.push(Chord {
                            lo,
                            hi,
                            index: i,
                            is_box: true,
                        });
                    }
                }
                for (i, s) in supports.iter().enumerate() {
                    let radius = (s.radius - erosion).next_down();
                    if radius <= 0. {
                        continue;
                    }
                    for centre in [s.a, s.z] {
                        // Rejection only: |v[k]|<=1, so this outward AABB
                        // contains the entire parametric diameter plus disk.
                        let reach = (radius + half).next_up();
                        if (0..2).any(|k| {
                            centre[k] < support_sum(point[k], -reach)[0]
                                || centre[k] > support_sum(point[k], reach)[1]
                        }) {
                            continue;
                        }
                        b.charge(0, 128)?;
                        if let Some([lo, hi]) = disk_chord(centre, radius, point, v, half) {
                            chords.push(Chord {
                                lo,
                                hi,
                                index: i,
                                is_box: false,
                            });
                        }
                    }
                }
                b.charge(
                    0,
                    chords.len() as u64 * (chords.len().max(1).ilog2() as u64 + 2),
                )?;
                chords.sort_unstable_by(|a, z| a.lo.total_cmp(&z.lo).then(a.hi.total_cmp(&z.hi)));
                let mut length = 0.;
                let mut end = -half;
                for chord in &chords {
                    let start = end.max(chord.lo);
                    if chord.hi > start {
                        let extra = (chord.hi - start).next_down().max(0.);
                        length = (length + extra).next_down().max(0.);
                    }
                    end = end.max(chord.hi);
                }
                let lower = (length * min_norm).next_down();
                let required = Bound::exact(2.)
                    .mul(Bound::exact(current.radius))
                    .mul(Bound::exact(fraction))
                    .1;
                if lower.is_finite() && required.is_finite() && lower >= required {
                    for chord in &chords {
                        if chord.is_box {
                            for &parent in &boxes[chord.index].parents {
                                used[parent] = true;
                            }
                        } else {
                            used[chord.index] = true;
                        }
                    }
                    continue;
                }
                if cell.depth == 24 {
                    return Ok((None, 0));
                }
                let mut left = cell;
                let mut right = cell;
                left.depth += 1;
                right.depth += 1;
                if delta_p >= current.radius * delta_s {
                    if middle <= cell.lo || middle >= cell.hi {
                        return Ok((None, 0));
                    }
                    left.hi = middle;
                    right.lo = middle;
                } else {
                    if slope <= cell.slope[0] || slope >= cell.slope[1] {
                        return Ok((None, 0));
                    }
                    left.slope[1] = slope;
                    right.slope[0] = slope;
                }
                stack.push(right);
                stack.push(left);
            }
        }
        let mut ids: Vec<_> = supports
            .iter()
            .zip(used)
            .filter_map(|(s, used)| used.then_some(s.path))
            .collect();
        b.charge(0, ids.len() as u64 * (ids.len().max(1).ilog2() as u64 + 1))?;
        ids.sort_unstable();
        ids.dedup();
        let retained = 64 + ids.capacity() as u64 * std::mem::size_of::<&str>() as u64;
        Ok((Some(ids), retained))
    })
}

#[cfg(test)]
#[path = "upright_width_tests.rs"]
mod upright_width_tests;

fn width_overlap(
    path: &d::NativePath,
    supports: &[Capsule<'_>],
    required_fraction: f64,
    q: &p::Quantizer,
    b: &mut p::WorkBudget,
) -> p::Result<WidthOverlapWitness> {
    b.charge(1024 + path.id.len() as u64, 1)?;
    let mut proof = WidthOverlapWitness {
        proved: true,
        required_path: path.id.clone(),
        required_fraction,
        spans: vec![],
        supporting_paths: vec![],
        unresolved_span: None,
        unresolved_point_mm: None,
        unresolved_reason: None,
    };
    let mut all_used = BTreeSet::<&str>::new();
    for r in capsules(path, None, b)? {
        b.charge(1024, 1)?;
        let mut used = BTreeSet::<&str>::new();
        for &s in supports {
            b.charge(0, 1)?;
            let same = (r.a == s.a && r.z == s.z) || (r.a == s.z && r.z == s.a);
            let scale =
                r.a.into_iter()
                    .chain(r.z)
                    .chain(s.a)
                    .chain(s.z)
                    .map(f64::abs)
                    .fold(1., f64::max)
                    .max(r.radius)
                    .max(s.radius);
            if (same && r.radius <= s.radius)
                || distance(r.a, s).max(distance(r.z, s)) + r.radius + 128. * f64::EPSILON * scale
                    < s.radius
            {
                b.charge(128, 1)?;
                used.insert(s.path);
                break;
            }
        }
        let mut minimum = 1.;
        let mut method = WidthProofMethod::FullCapsuleContainment;
        let mut reason = None;
        if used.is_empty() {
            for &s in supports {
                b.charge(0, 1)?;
                // Distance to a convex segment is convex along the required
                // segment, hence its maximum is at an endpoint. This is a
                // continuum bound, not samples used to infer interior support.
                let scale =
                    r.a.into_iter()
                        .chain(r.z)
                        .chain(s.a)
                        .chain(s.z)
                        .map(f64::abs)
                        .fold(1., f64::max)
                        .max(r.radius)
                        .max(s.radius);
                let eps = 128. * f64::EPSILON * scale;
                let d = distance(r.a, s).max(distance(r.z, s)) + eps;
                let radius = r.radius + eps;
                let prior_radius = s.radius - eps;
                if d >= prior_radius {
                    continue;
                }
                // Every point along the current sweep has a prior swept disk
                // whose centre is at distance <= d. For a diameter of current
                // radius R, intersected with a disk of radius r at distance d,
                // a lower bound over ALL diameter directions is
                // min(2R, 2 sqrt(r²-d²), R+r-d). This follows by projection q:
                // h=sqrt(r²-d²+q²), length=min(R,h+q)+min(R,h-q), |q|<=d.
                // Its extrema are q=0 or |q|=d. Applies at vertices/endpoints
                // too, but is NOT an outer-endcap transverse-slice/area proof.
                let width = (2. * radius)
                    .min(2. * ((prior_radius - d) * (prior_radius + d)).sqrt())
                    .min(radius + prior_radius - d);
                let lower = ((width - eps).max(0.) / (2. * radius)).min(1.);
                if lower >= required_fraction {
                    b.charge(128, 1)?;
                    used.insert(s.path);
                    minimum = lower;
                    method = WidthProofMethod::SweptDiskDiameterBound;
                    break;
                }
            }
        }
        if used.is_empty() {
            minimum = 0.;
            method = WidthProofMethod::ConstantParallelStrip;
            if let Some(current) = axis_span(r, q)? {
                let mut intervals = Vec::<(i64, i64)>::new();
                for &s in supports {
                    b.charge(0, 1)?;
                    let Some(prior) = axis_span(s, q)? else {
                        continue;
                    };
                    if prior.axis != current.axis
                        || prior.lo > current.lo - current.radius
                        || prior.hi < current.hi + current.radius
                    {
                        continue;
                    }
                    let offset = prior.transverse - current.transverse;
                    let lo = (offset - prior.radius).max(-current.radius);
                    let hi = (offset + prior.radius).min(current.radius);
                    if lo < hi {
                        b.charge(256, 1)?;
                        intervals.push((lo, hi));
                        used.insert(s.path);
                    }
                }
                b.charge(
                    0,
                    intervals.len() as u64 * (usize::BITS - intervals.len().leading_zeros()) as u64,
                )?;
                intervals.sort_unstable();
                let mut count = 0;
                for i in 0..intervals.len() {
                    b.charge(0, 1)?;
                    if count > 0 && intervals[i].0 <= intervals[count - 1].1 {
                        intervals[count - 1].1 = intervals[count - 1].1.max(intervals[i].1);
                    } else {
                        intervals[count] = intervals[i];
                        count += 1;
                    }
                }
                intervals.truncate(count);
                let (numerator, denominator) = minimum_fraction(&intervals, current.radius, b)?;
                minimum = numerator as f64 / denominator as f64;
                if (numerator as f64) < required_fraction * denominator as f64 {
                    reason = Some("minimum_local_width_overlap_not_proved");
                }
            } else {
                reason = Some("partial_width_requires_axis_aligned_already_quantized_geometry");
            }
        }
        let mut union_charged = false;
        if reason.is_some() {
            let replacement = b.temporary(|b| {
                let (paths, method) =
                    if let Some(paths) = corridor_union(r, supports, required_fraction, b)? {
                        (paths, WidthProofMethod::CenteredCorridorRectangleUnion)
                    } else if let Some(paths) = diameter_union(r, supports, required_fraction, b)? {
                        (paths, WidthProofMethod::ContinuousDiameterUnion)
                    } else {
                        return Ok((None, 0));
                    };
                let retained = paths.iter().map(|s| 256 + s.len() as u64 * 4).sum();
                b.charge(retained, paths.len() as u64)?;
                let paths: BTreeSet<_> = paths.into_iter().collect();
                // Intermediate ID Vecs are dropped; retain only the same
                // per-ID reservation the original proof uses below.
                Ok((Some((paths, method)), retained))
            })?;
            if let Some((paths, replacement_method)) = replacement {
                used = paths;
                union_charged = true;
                minimum = required_fraction; // proved lower bound, not an estimate
                method = replacement_method;
                reason = None;
            }
        }
        if !union_charged {
            b.charge(
                used.iter().map(|s| 256 + s.len() as u64 * 4).sum(),
                used.len() as u64,
            )?;
        }
        let ids: Vec<String> = used.iter().map(|s| (*s).into()).collect();
        proof.spans.push(WidthSpanWitness {
            required_span: r.span,
            minimum_width_fraction: minimum,
            method,
            supporting_paths: ids,
        });
        if let Some(reason) = reason {
            proof.proved = false;
            proof.unresolved_span = Some(r.span);
            proof.unresolved_point_mm = Some([(r.a[0] + r.z[0]) / 2., (r.a[1] + r.z[1]) / 2.]);
            proof.unresolved_reason = Some(reason.into());
            break;
        }
        all_used.extend(used);
    }
    b.charge(
        all_used.iter().map(|s| 256 + s.len() as u64 * 4).sum(),
        all_used.len() as u64,
    )?;
    proof.supporting_paths = all_used.into_iter().map(str::to_owned).collect();
    Ok(proof)
}

/// Only successfully classified actual paths enter this index. The key is an
/// exact top tick, not layer label, caller order, or a rounded Z interval.
/// Buckets retain deterministic top/id traversal order. No all-path prior scan.
#[derive(Default)]
struct PriorIndex<'a> {
    by_top: BTreeMap<i64, Vec<&'a d::NativePath>>,
}
impl<'a> PriorIndex<'a> {
    fn insert(
        &mut self,
        top: i64,
        path: &'a d::NativePath,
        b: &mut p::WorkBudget,
    ) -> p::Result<()> {
        // Conservative B-tree node plus vector growth per entry; check before
        // allocation. Charge logarithmic lookup/insert even for duplicate ticks.
        b.charge(
            512,
            16 * (usize::BITS - self.by_top.len().leading_zeros()) as u64 + 1,
        )?;
        self.by_top.entry(top).or_default().push(path);
        Ok(())
    }
    fn at(&self, bottom: i64, b: &mut p::WorkBudget) -> p::Result<&[&'a d::NativePath]> {
        b.charge(
            0,
            16 * (usize::BITS - self.by_top.len().leading_zeros()) as u64 + 1,
        )?;
        let paths = self.by_top.get(&bottom).map(Vec::as_slice).unwrap_or(&[]);
        b.charge(0, paths.len() as u64)?;
        Ok(paths)
    }
}
fn append_support<'a>(
    index: &PriorIndex<'a>,
    path: &d::NativePath,
    bottom: i64,
    support: &mut Vec<Capsule<'a>>,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    for &prior in index.at(bottom, b)? {
        if prior.object_id == path.object_id {
            let cs = capsules(prior, None, b)?;
            b.charge(cs.len() as u64 * 256, 1)?;
            support.extend(cs);
        }
    }
    Ok(())
}

pub(super) fn classify_models(
    plan: &d::DepositionPlan,
    policy: &FrozenPolicy,
    layers: &p::ResolvedLayerPolicy,
    bed: &BedDomain,
    q: &p::Quantizer,
    declared_contacts: &BTreeSet<&str>,
    verified_contacts: &BTreeSet<&str>,
    higher_contact_members: &BTreeSet<String>,
    verified_bridges: &BTreeMap<String, crate::fill::BridgeWitness>,
    verified_junctions: &BTreeMap<String, crate::fill::SupportedJunction>,
    edges: &mut BTreeMap<(String, String), d::Dependency>,
    b: &mut p::WorkBudget,
) -> p::Result<Vec<ModelRootWitness>> {
    b.charge(
        plan.paths.len() as u64 * 512,
        plan.paths.len() as u64 * (plan.objects.len() as u64 + 1),
    )?;
    let mut paths: Vec<_> = plan
        .paths
        .values()
        .filter(|path| {
            plan.objects
                .iter()
                .any(|o| o.id == path.object_id && o.role == d::ObjectRole::FinishedModel)
        })
        .collect();
    b.charge(
        0,
        paths.len() as u64 * (usize::BITS - paths.len().leading_zeros()) as u64,
    )?;
    paths.sort_by(|a, z| {
        a.stratum
            .top_z_mm
            .total_cmp(&z.stratum.top_z_mm)
            .then(a.id.cmp(&z.id))
    });
    let mut rooted = PriorIndex::default();
    let mut pending = PriorIndex::default();
    let mut ancestry = BTreeMap::<&str, Vec<String>>::new();
    let mut bridge_ancestry = BTreeMap::<&str, Vec<String>>::new();
    let mut witnesses = Vec::new();
    for &path in &paths {
        b.metadata(path)?;
        let top = q.tick(path.stratum.top_z_mm)?;
        let height = q.tick(path.bead.height_mm)?;
        let bottom = top - height;
        let mut failure = None;
        let bridge_seed = verified_bridges.contains_key(&path.id);
        let junction_seed = verified_junctions.contains_key(&path.id);
        if bridge_seed && junction_seed {
            return Err(p::error(
                "bridge_provenance",
                "One circular path cannot be both an anchored row and supported junction",
            ));
        }
        if !bridge_seed
            && !junction_seed
            && (!understood(path) || path.role != d::ExtrusionRole::Model)
        {
            failure = Some("unsupported_bead_profile_or_role");
        } else if height <= 0
            || bottom < 0
            || path.bead.height_mm < layers.minimum_height_mm
            || path.bead.height_mm > layers.maximum_height_mm
        {
            failure = Some("model_layer_outside_profile");
        } else if !bed_contains(path, bed, b)? {
            failure = Some("model_outside_bound_bed_domain");
        }
        let root = if let Some(code) = failure {
            ModelRoot::Unsupported {
                code: code.into(),
                overlap: None,
            }
        } else if bridge_seed || junction_seed {
            // Only full source replay can populate either private seed map.
            // A junction has its own full previous-footprint certificate,
            // never a fabricated unsupported span or two-anchor witness.
            b.charge(256 + path.id.len() as u64, 1)?;
            ModelRoot::PendingBridgeProcess {
                bridge_paths: vec![path.id.clone()],
                contact_paths: Vec::new(),
                overlap: None,
                seed_kind: Some(if junction_seed {
                    CircularSeedKind::SupportedJunction
                } else {
                    CircularSeedKind::AnchoredRow
                }),
            }
        } else if verified_contacts.contains(path.id.as_str()) {
            // Only the actual rooted pin footprint at the declared gap starts
            // contact ancestry. A broad source region may also label later
            // model layers; those still need real previous-model support.
            b.charge(256 + path.id.len() as u64, 1)?;
            ModelRoot::PendingContactProcess {
                contact_paths: vec![path.id.clone()],
                overlap: None,
            }
        } else if declared_contacts.contains(path.id.as_str())
            && !higher_contact_members.contains(path.id.as_str())
        {
            // A failed first contact, obstructed gap or insufficient tip
            // footprint cannot borrow ordinary model rooting. Only a member
            // strictly above a realized contact plane may try that proof.
            ModelRoot::Unsupported {
                code: "declared_contact_foundation_unresolved".into(),
                overlap: None,
            }
        } else if !declared_contacts.contains(path.id.as_str())
            && bottom == 0
            && height == q.tick(layers.first_height_mm)?
        {
            ModelRoot::BedPlane
        } else {
            let mut support = Vec::new();
            append_support(&rooted, path, bottom, &mut support, b)?;
            let mut overlap = if support.is_empty() {
                None
            } else {
                Some(width_overlap(
                    path,
                    &support,
                    policy.minimum_previous_width_overlap_fraction,
                    q,
                    b,
                )?)
            };
            if overlap.as_ref().is_some_and(|p| p.proved) {
                ModelRoot::PriorModelDeposition {
                    overlap: overlap.unwrap(),
                }
            } else {
                let before = support.len();
                append_support(&pending, path, bottom, &mut support, b)?;
                if support.len() > before {
                    overlap = Some(width_overlap(
                        path,
                        &support,
                        policy.minimum_previous_width_overlap_fraction,
                        q,
                        b,
                    )?);
                }
                match overlap {
                    Some(overlap) if overlap.proved => {
                        let mut contacts = BTreeSet::new();
                        let mut bridges = BTreeSet::new();
                        for prior in &overlap.supporting_paths {
                            b.charge(
                                0,
                                16 * (usize::BITS - ancestry.len().leading_zeros()) as u64 + 1,
                            )?;
                            if let Some(seeds) = ancestry.get(prior.as_str()) {
                                for seed in seeds {
                                    b.charge(
                                        256 + seed.len() as u64 * 2,
                                        16 * (usize::BITS - contacts.len().leading_zeros()) as u64
                                            + 1,
                                    )?;
                                    contacts.insert(seed.clone());
                                }
                            }
                        }
                        for prior in &overlap.supporting_paths {
                            b.charge(0, 16 * (bridge_ancestry.len().max(1).ilog2() as u64 + 1))?;
                            if let Some(seeds) = bridge_ancestry.get(prior.as_str()) {
                                for seed in seeds {
                                    b.charge(
                                        256 + seed.len() as u64 * 2,
                                        16 * (bridges.len().max(1).ilog2() as u64 + 1),
                                    )?;
                                    bridges.insert(seed.clone());
                                }
                            }
                        }
                        // A successful bed-only proof returned above. The union
                        // proof here must actually cite pending contact/bridge material.
                        if contacts.is_empty() && bridges.is_empty() {
                            return Err(p::error(
                                "foundation_ancestry",
                                "Pending proof lost its contact/bridge source",
                            ));
                        }
                        if bridges.is_empty() {
                            ModelRoot::PendingContactProcess {
                                contact_paths: contacts.into_iter().collect(),
                                overlap: Some(overlap),
                            }
                        } else {
                            ModelRoot::PendingBridgeProcess {
                                bridge_paths: bridges.into_iter().collect(),
                                contact_paths: contacts.into_iter().collect(),
                                overlap: Some(overlap),
                                seed_kind: None,
                            }
                        }
                    }
                    overlap => ModelRoot::Unsupported {
                        code: if overlap.is_some() {
                            "insufficient_proved_local_width_overlap"
                        } else {
                            "no_rooted_previous_model_deposition"
                        }
                        .into(),
                        overlap,
                    },
                }
            }
        };
        match &root {
            ModelRoot::BedPlane => rooted.insert(top, path, b)?,
            ModelRoot::PriorModelDeposition { overlap } => {
                for prior in &overlap.supporting_paths {
                    dependency(
                        edges,
                        prior,
                        &path.id,
                        "actual previous model local-width support",
                        b,
                    )?;
                }
                rooted.insert(top, path, b)?;
            }
            ModelRoot::PendingContactProcess {
                contact_paths,
                overlap,
            } => {
                if let Some(overlap) = overlap {
                    for prior in &overlap.supporting_paths {
                        dependency(
                            edges,
                            prior,
                            &path.id,
                            "actual model local-width support; contact process pending",
                            b,
                        )?;
                    }
                }
                b.metadata(contact_paths)?;
                b.charge(
                    512,
                    16 * (usize::BITS - ancestry.len().leading_zeros()) as u64 + 1,
                )?;
                ancestry.insert(path.id.as_str(), contact_paths.clone());
                pending.insert(top, path, b)?;
            }
            ModelRoot::PendingBridgeProcess {
                bridge_paths,
                contact_paths,
                overlap,
                ..
            } => {
                if let Some(overlap) = overlap {
                    for prior in &overlap.supporting_paths {
                        dependency(
                            edges,
                            prior,
                            &path.id,
                            "actual model local-width support; bridge/contact process pending",
                            b,
                        )?;
                    }
                }
                b.metadata(&(bridge_paths, contact_paths))?;
                b.charge(1024, 32 * (ancestry.len().max(1).ilog2() as u64 + 1))?;
                ancestry.insert(path.id.as_str(), contact_paths.clone());
                bridge_ancestry.insert(path.id.as_str(), bridge_paths.clone());
                pending.insert(top, path, b)?;
            }
            ModelRoot::Unsupported { .. } => {}
        }
        b.charge(1024, 1)?;
        witnesses.push(ModelRootWitness {
            path_id: path.id.clone(),
            object_id: path.object_id.clone(),
            path_sha256: hash(path, b)?,
            top_z_mm: q.mm(top),
            bead_bottom_z_mm: q.mm(bottom),
            root,
        });
    }
    Ok(witnesses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manufacturing::ResourceBudget;

    fn budget(memory: u64) -> p::WorkBudget {
        p::WorkBudget::new(&ResourceBudget {
            memory_bytes: memory,
            wall_time_seconds: 30,
            max_input_bytes: 1024,
            max_candidates: 1,
        })
        .unwrap()
    }

    #[test]
    fn parallel_strip_bound_includes_oblique_diameters_and_horizontal_boundary() {
        for (intervals, expected) in [
            (vec![(-200, 0)], 0.5),
            (vec![(0, 200)], 0.5),
            (vec![(-200, -20), (0, 200)], 0.5),
            // Near-total transverse width is not every-diameter support: a
            // centre hole leaves the horizontal diameter entirely unsupported.
            (vec![(-200, -1), (1, 200)], 0.0),
        ] {
            let (n, d) = minimum_fraction(&intervals, 200, &mut budget(1024 * 1024)).unwrap();
            let lower = n as f64 / d as f64;
            assert_eq!(lower, expected);
            for transverse in [-1.0_f64, -0.75, -0.2, -1e-8, 0., 1e-8, 0.2, 0.75, 1.] {
                // Independent clipping in diameter parameter t, not the
                // production h-extrema algorithm. These angles are regression
                // cases; the continuum proof is the coordinate-change argument.
                let fraction = if transverse == 0. {
                    if intervals.iter().any(|&(lo, hi)| lo <= 0 && hi >= 0) {
                        1.
                    } else {
                        0.
                    }
                } else {
                    intervals
                        .iter()
                        .map(|&(lo, hi)| {
                            let a = lo as f64 / transverse;
                            let z = hi as f64 / transverse;
                            (a.max(z).min(200.) - a.min(z).max(-200.)).max(0.)
                        })
                        .sum::<f64>()
                        / 400.
                };
                assert!(
                    fraction + 1e-15 >= lower,
                    "{intervals:?}, s={transverse}, {fraction} < {lower}"
                );
                if intervals.len() == 1 && transverse != 0. {
                    assert_eq!(fraction, 0.5);
                }
            }
        }
    }

    fn native_path(id: String, top: f64) -> d::NativePath {
        let height = if top == 0.2 { 0.2 } else { 0.16 };
        d::NativePath {
            id,
            object_id: "model".into(),
            material_id: "material".into(),
            tool: 0,
            role: d::ExtrusionRole::Model,
            stratum: d::Stratum {
                id: format!("slab-{top}"),
                top_z_mm: top,
                height_mm: height,
            },
            points: vec![d::PointMm([100., 100., top]), d::PointMm([101., 100., top])],
            bead: d::DesiredBead {
                width_mm: 0.4,
                height_mm: height,
                cross_section: d::CrossSection::RoundedRectangle,
            },
            desired_volume_mm3: height * (0.4 - height)
                + std::f64::consts::PI * height * height / 4.,
            memberships: vec![vec![]],
        }
    }

    #[test]
    fn rooted_top_index_checks_only_the_exact_tick_bucket() {
        let mut paths: Vec<_> = (0..2048)
            .map(|i| native_path(format!("path-{i:04}"), (20 + (i / 2) * 16) as f64 / 100.))
            .collect();
        paths.push(native_path("path-2048".into(), 0.36));
        let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
        let mut b = budget(4 * 1024 * 1024);
        let mut index = PriorIndex::default();
        for path in &paths[..2048] {
            index
                .insert(q.tick(path.stratum.top_z_mm).unwrap(), path, &mut b)
                .unwrap();
        }
        index
            .insert(
                q.tick(paths[2048].stratum.top_z_mm).unwrap(),
                &paths[2048],
                &mut b,
            )
            .unwrap();
        let matching = index.at(36_000, &mut b).unwrap();
        assert_eq!(
            matching.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["path-0002", "path-0003", "path-2048"]
        );
        assert!(index.at(35_999, &mut b).unwrap().is_empty());
        b.cancel();
        assert_eq!(index.at(36_000, &mut b).unwrap_err().code, "cancelled");
    }
    fn crossed_rows() -> (d::NativePath, Vec<d::NativePath>) {
        let mut current = native_path("upper".into(), 0.36);
        current.points = vec![d::PointMm([0., 0., 0.36]), d::PointMm([0., 1., 0.36])];
        let supports = (0..6)
            .map(|i| {
                let mut path = native_path(format!("prior-{i}"), 0.2);
                path.bead.width_mm = 0.24;
                let y = i as f64 / 5.;
                path.points = vec![d::PointMm([-1., y, 0.2]), d::PointMm([1., y, 0.2])];
                path
            })
            .collect();
        (current, supports)
    }
    #[test]
    fn crossed_dense_rows_prove_every_centered_diameter_and_exact_parent_union() {
        let (current, paths) = crossed_rows();
        let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
        let mut b = budget(8 * 1024 * 1024);
        let prior: Vec<_> = paths
            .iter()
            .flat_map(|path| capsules(path, None, &mut b).unwrap())
            .collect();
        let witness = width_overlap(&current, &prior, 0.5, &q, &mut b).unwrap();
        assert!(witness.proved, "{witness:?}");
        assert_eq!(
            witness.spans[0].method,
            WidthProofMethod::CenteredCorridorRectangleUnion
        );
        assert_eq!(witness.spans[0].minimum_width_fraction, 0.5);
        assert_eq!(
            witness.supporting_paths,
            paths.iter().map(|p| p.id.clone()).collect::<Vec<_>>()
        );
        // Independent geometric probes exercise the claimed inner disk using
        // actual capsule distance, not rectangle construction. The continuum
        // guarantee comes from the closed-corridor proof above, never samples.
        for i in 0..=20 {
            let centre = [0., i as f64 / 20.];
            for j in 0..32 {
                let angle = j as f64 * std::f64::consts::TAU / 32.;
                let point = [centre[0] + 0.1 * angle.cos(), centre[1] + 0.1 * angle.sin()];
                assert!(prior.iter().any(|s| distance(point, *s) <= s.radius));
            }
        }
    }
    #[test]
    fn crossed_row_union_preserves_real_holes_endpoints_and_inward_bounds() {
        let (current, mut paths) = crossed_rows();
        let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
        paths.remove(2);
        let mut b = budget(8 * 1024 * 1024);
        let prior: Vec<_> = paths
            .iter()
            .flat_map(|path| capsules(path, None, &mut b).unwrap())
            .collect();
        let witness = width_overlap(&current, &prior, 0.5, &q, &mut b).unwrap();
        assert!(!witness.proved, "missing actual row must remain a hole");
        let needed = Capsule {
            a: [0., 0.],
            z: [0., 1.],
            radius: 0.2,
            path: "upper",
            span: 0,
        };
        let (_, paths) = crossed_rows();
        let mut prior: Vec<_> = paths
            .iter()
            .flat_map(|path| capsules(path, None, &mut b).unwrap())
            .collect();
        // A finite positive gap narrower than the quantizer is still a gap;
        // no endpoint snapping or occupancy raster may close it.
        prior[2].radius = 0.08 - 1e-10;
        prior[3].radius = 0.12;
        assert!(
            corridor_union(needed, &prior, 0.5, &mut b)
                .unwrap()
                .is_none()
        );
        let mut shortened = needed;
        shortened.a[1] = -0.1;
        assert!(
            corridor_union(shortened, &prior, 0.5, &mut b)
                .unwrap()
                .is_none()
        );
        let mut cancel = budget(8 * 1024 * 1024);
        cancel.cancel();
        assert_eq!(
            corridor_union(needed, &prior, 0.5, &mut cancel)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
    #[test]
    fn crossed_union_is_rotation_symmetric_and_does_not_use_diagonal_bounding_boxes() {
        let (mut current, mut paths) = crossed_rows();
        for path in std::iter::once(&mut current).chain(paths.iter_mut()) {
            for p in &mut path.points {
                p.0.swap(0, 1);
            }
        }
        let mut b = budget(8 * 1024 * 1024);
        let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
        let prior: Vec<_> = paths
            .iter()
            .flat_map(|path| capsules(path, None, &mut b).unwrap())
            .collect();
        assert!(
            width_overlap(&current, &prior, 0.5, &q, &mut b)
                .unwrap()
                .proved
        );
        let needed = Capsule {
            a: [0., 0.],
            z: [0., 1.],
            radius: 0.2,
            path: "upper",
            span: 0,
        };
        let diagonal = Capsule {
            a: [-1., -1.],
            z: [1., 2.],
            radius: 0.01,
            path: "diagonal",
            span: 0,
        };
        assert!(
            corridor_union(needed, &[diagonal], 0.5, &mut b)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn rectangle_union_checks_multiple_closed_slabs_exact_meetings_and_real_gaps() {
        let current = Capsule {
            a: [-0.5, 0.],
            z: [0.5, 0.],
            radius: 0.25,
            path: "upper",
            span: 0,
        };
        let left = Capsule {
            a: [-1., 0.],
            z: [0., 0.],
            radius: 0.25,
            path: "left-row",
            span: 0,
        };
        let right = Capsule {
            a: [0.5, -1.],
            z: [0.5, 1.],
            radius: 0.5,
            path: "right-wall",
            span: 0,
        };
        let mut b = budget(8 * 1024 * 1024);
        let result = corridor_union(current, &[left, right], 0.5, &mut b)
            .unwrap()
            .unwrap();
        assert_eq!(result, ["left-row", "right-wall"]);
        let mut gap = right;
        gap.a[0] = 0.5_f64.next_up();
        gap.z[0] = gap.a[0];
        assert!(
            corridor_union(current, &[left, gap], 0.5, &mut b)
                .unwrap()
                .is_none()
        );
        let mut short = left;
        short.z[0] = -0.25;
        assert!(
            corridor_union(current, &[short, right], 0.5, &mut b)
                .unwrap()
                .is_none()
        );
        for radius in [f64::NAN, f64::INFINITY, -1., 0.] {
            let mut invalid = right;
            invalid.radius = radius;
            assert!(
                corridor_union(current, &[left, invalid], 0.5, &mut b)
                    .unwrap()
                    .is_none()
            );
        }
        let mut invalid = right;
        invalid.a[0] = f64::NAN;
        assert!(
            corridor_union(current, &[left, invalid], 0.5, &mut b)
                .unwrap()
                .is_none()
        );
        // Binary-exact row abutment remains closed, with no artificial ULP gap.
        let vertical = Capsule {
            a: [0., 0.],
            z: [0., 1.],
            radius: 0.25,
            path: "upper",
            span: 0,
        };
        let rows: Vec<_> = (0..=4)
            .map(|i| Capsule {
                a: [-1., i as f64 * 0.25],
                z: [1., i as f64 * 0.25],
                radius: 0.125,
                path: "abutting",
                span: i,
            })
            .collect();
        // Wider terminal rows contain the outward radius at the two endpoints.
        let mut rows = rows;
        rows[0].radius = 0.25;
        rows[4].radius = 0.25;
        assert!(
            corridor_union(vertical, &rows, 0.5, &mut b)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn diameter_cells_prove_finite_band_endpoints_without_a_centered_half_disk() {
        let current = Capsule {
            a: [0., -0.42028],
            z: [0., 0.42028],
            radius: 0.2,
            path: "upper",
            span: 0,
        };
        let rows: Vec<_> = (-2..=2)
            .map(|i| Capsule {
                a: [-2., i as f64 * 0.2],
                z: [2., i as f64 * 0.2],
                radius: 0.12,
                path: "actual-row",
                span: (i + 2) as usize,
            })
            .collect();
        let mut b = budget(8 * 1024 * 1024);
        assert!(
            corridor_union(current, &rows, 0.5, &mut b)
                .unwrap()
                .is_none()
        );
        // Their real central rectangles form [-2,2] x [-0.52,0.52]. At either
        // endpoint the nearest side is 0.09972 away; the opposite ray reaches
        // R=0.2 in every direction. Thus the exact least diameter fraction is
        // (0.2+0.09972)/0.4=0.7493, attained vertically at either endpoint.
        let exact_fraction = (0.2 + (0.52 - 0.42028)) / 0.4;
        assert!((exact_fraction - 0.7493_f64).abs() < 1e-14);
        assert_eq!(
            diameter_union(current, &rows, 0.7, &mut b)
                .unwrap()
                .unwrap(),
            ["actual-row"]
        );
        // The perpendicular endpoint diameter independently disproves 0.75.
        assert!(
            diameter_union(current, &rows, 0.75, &mut b)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn diameter_cells_keep_actual_bridge_cap_seams_and_refuse_missing_rows() {
        let mut prior = vec![
            Capsule {
                a: [100.16, 105.84],
                z: [102.88, 105.84],
                radius: 0.16,
                path: "left-top",
                span: 0,
            },
            Capsule {
                a: [102.88, 100.16],
                z: [102.88, 105.84],
                radius: 0.16,
                path: "left-side",
                span: 0,
            },
        ];
        prior.extend((0..37).map(|i| Capsule {
            a: [103.085, 100.16 + i as f64 * 0.15777],
            z: [116.915, 100.16 + i as f64 * 0.15777],
            radius: 0.08,
            path: "bridge",
            span: i,
        }));
        let current = Capsule {
            a: [102.98, 105.84],
            z: [103.24, 105.84],
            radius: 0.16,
            path: "roof",
            span: 0,
        };
        let mut b = budget(8 * 1024 * 1024);
        assert!(
            corridor_union(current, &prior, 0.5, &mut b)
                .unwrap()
                .is_none()
        );
        let parents = diameter_union(current, &prior, 0.5, &mut b)
            .unwrap()
            .unwrap();
        assert!(parents.contains(&"bridge"));
        assert!(parents.contains(&"left-top") || parents.contains(&"left-side"));
        let mut rotated_positive = prior.clone();
        for s in &mut rotated_positive {
            s.a.swap(0, 1);
            s.z.swap(0, 1);
        }
        let mut rotated_current = current;
        rotated_current.a.swap(0, 1);
        rotated_current.z.swap(0, 1);
        assert!(
            diameter_union(rotated_current, &rotated_positive, 0.5, &mut b)
                .unwrap()
                .is_some()
        );
        // Remove the last two deposited rows: at x=103.24,y=105.84 the entire
        // horizontal diameter is now outside all remaining capsules.
        prior.truncate(prior.len() - 2);
        assert!(
            diameter_union(current, &prior, 0.5, &mut b)
                .unwrap()
                .is_none()
        );
        for s in &mut prior {
            s.a.swap(0, 1);
            s.z.swap(0, 1);
        }
        let mut rotated = current;
        rotated.a.swap(0, 1);
        rotated.z.swap(0, 1);
        assert!(
            diameter_union(rotated, &prior, 0.5, &mut b)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn diameter_cells_retain_sub_grid_gaps_and_propagate_cancel() {
        let current = Capsule {
            a: [0., -0.1],
            z: [0., 0.1],
            radius: 0.2,
            path: "upper",
            span: 0,
        };
        let prior = [
            Capsule {
                a: [-1., -0.1],
                z: [1., -0.1],
                radius: 0.1 - 1e-10,
                path: "below",
                span: 0,
            },
            Capsule {
                a: [-1., 0.1],
                z: [1., 0.1],
                radius: 0.1 - 1e-10,
                path: "above",
                span: 0,
            },
        ];
        let mut b = budget(8 * 1024 * 1024);
        // At p=(0,0), the horizontal diameter has ZERO support even though
        // almost all footprint area is covered. No quantization closes it.
        assert!(
            diameter_union(current, &prior, 0.5, &mut b)
                .unwrap()
                .is_none()
        );
        let mut stopped = budget(8 * 1024 * 1024);
        stopped.cancel();
        assert_eq!(
            diameter_union(current, &prior, 0.5, &mut stopped)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
    #[test]
    fn diameter_disk_chords_are_inward_for_axis_and_oblique_parameters() {
        let axis = disk_chord([0.3, 0.4], 0.5, [0., 0.], [1., 0.], 1.).unwrap();
        // Exact real values of the binary inputs differ slightly from the
        // decimal 3-4-5 triangle. These independent endpoint-distance checks
        // use a margin smaller than the directed interval enclosure.
        for t in axis {
            assert!((t - 0.3).hypot(0.4) <= 0.5);
        }
        assert!(axis[0].abs() < 1e-14 && (axis[1] - 0.6).abs() < 1e-14);
        let oblique = disk_chord([0., 0.], 1., [0., 0.], [1., 1.], 1.).unwrap();
        for t in oblique {
            assert!(t.abs() <= 1. / 2_f64.sqrt());
        }
        assert!(oblique[1] - oblique[0] > 1.4);
        assert!(disk_chord([0., 0.], 0.1, [0., 0.1000000001], [1., 0.], 1.).is_none());
    }
}
