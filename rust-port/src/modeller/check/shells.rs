//! Closed-shell orientation and nesting.
//!
//! Only closed, edge- and vertex-manifold, coherently wound components are shells.
//! Orientation is the sign of the signed enclosed volume, computed on exactly rescaled
//! coordinates with a forward error bound, combined with the sign of the unit's
//! transform determinant. A representable world volume is never required for the sign.
//! Nesting depth comes from generalized winding numbers of the other shells at sampled
//! vertices: even depth must face outward, odd depth (a cavity) inward.
//! A volume inside its error bound, a singular or unresolved transform, a sample on
//! another shell's surface, samples that disagree, an enclosing open component, another
//! object's enclosing bounds (per-object scope), or an exhausted containment budget
//! leaves the shell inconclusive; none of these is treated as valid.
use super::topology::{ORIENT3D_MIN_EXPONENT, Topology, Unit, exponent, mul_pow2, scaled_exact};
use super::{Budget, CheckLimits, Section, ShellOrientation, ShellRecord, Stop, finding};
use robust::{Coord, Coord3D, orient2d, orient3d};
use std::f64::consts::PI;

/// A shell whose |signed volume| is at most this fraction of the summed absolute
/// tetrahedron volumes has no resolvable orientation (for example a flat closed pair).
const VOLUME_RESOLUTION: f64 = 1e-9;
/// Winding numbers further than this from an integer are ambiguous.
const WINDING_TOLERANCE: f64 = 1e-6;

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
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
fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

/// `(q - p) * 2^k`, scaling each coordinate before subtracting so tiny or huge shells
/// keep their relative precision.
fn scaled_offset(q: [f64; 3], p: [f64; 3], k: i32) -> [f64; 3] {
    std::array::from_fn(|i| mul_pow2(q[i], k) - mul_pow2(p[i], k))
}

/// Power-of-two exponent bringing a shell's half extent into [1, 2).
fn shell_scale(lo: [f64; 3], hi: [f64; 3]) -> Option<i32> {
    let half = (0..3)
        .map(|k| hi[k] * 0.5 - lo[k] * 0.5)
        .fold(0.0_f64, f64::max);
    (half.is_finite() && half > 0.0).then(|| -exponent(half))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Containment {
    Inside,
    Outside,
    Ambiguous,
}

/// Exact: `p` lies on the closed triangle (coplanar and within it, edges included).
/// Inputs outside the exact predicate domain count as on the surface (ambiguous).
fn on_triangle(corners: [[f64; 3]; 3], p: [f64; 3]) -> bool {
    let Some([a, b, c, p]) = scaled_exact(
        [corners[0], corners[1], corners[2], p],
        ORIENT3D_MIN_EXPONENT,
    ) else {
        return true;
    };
    let c3 = |q: [f64; 3]| Coord3D {
        x: q[0],
        y: q[1],
        z: q[2],
    };
    if orient3d(c3(a), c3(b), c3(c), c3(p)) != 0.0 {
        return false;
    }
    let n = cross(sub(b, a), sub(c, a));
    if n == [0.0; 3] {
        return false; // a zero-area face subtends no solid angle
    }
    let drop = (0..3)
        .max_by(|&i, &j| n[i].abs().total_cmp(&n[j].abs()))
        .unwrap_or(2);
    let (x, y) = ((drop + 1) % 3, (drop + 2) % 3);
    let c2 = |q: [f64; 3]| Coord { x: q[x], y: q[y] };
    let s = [
        orient2d(c2(a), c2(b), c2(p)),
        orient2d(c2(b), c2(c), c2(p)),
        orient2d(c2(c), c2(a), c2(p)),
    ];
    s.iter().all(|&v| v >= 0.0) || s.iter().all(|&v| v <= 0.0)
}

/// Generalized winding number of a closed shell at `p` (Van Oosterom–Strackee),
/// evaluated on offsets scaled by 2^k (the enclosing shell's scale).
pub(super) fn containment(unit: &Unit, faces: &[u32], p: [f64; 3], k: i32) -> Containment {
    let mut total = 0.0;
    for &f in faces {
        let corners = unit.corner_points(f as usize);
        let [a, b, c] = corners.map(|q| scaled_offset(q, p, k));
        let (la, lb, lc) = (norm(a), norm(b), norm(c));
        if la == 0.0 || lb == 0.0 || lc == 0.0 {
            return Containment::Ambiguous; // p is (or collapses onto) a shell vertex
        }
        let det = dot(a, cross(b, c));
        if det.abs() <= 1e-12 * la * lb * lc && on_triangle(corners, p) {
            return Containment::Ambiguous; // p is on the shell surface
        }
        let denom = la * lb * lc + dot(a, b) * lc + dot(a, c) * lb + dot(b, c) * la;
        total += 2.0 * det.atan2(denom);
    }
    let w = total / (4.0 * PI);
    let r = w.round();
    if !w.is_finite() || (w - r).abs() > WINDING_TOLERANCE {
        Containment::Ambiguous
    } else if r == 0.0 {
        Containment::Outside
    } else if r.abs() == 1.0 {
        Containment::Inside
    } else {
        Containment::Ambiguous // a self-overlapping shell
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Volume {
    /// The sign, decided on rescaled coordinates beyond the forward error bound.
    pub positive: bool,
    /// Unit-coordinate magnitude; may underflow or overflow without affecting `positive`.
    pub local_mm3: f64,
}

pub(super) fn signed_volume(
    unit: &Unit,
    faces: &[u32],
    lo: [f64; 3],
    hi: [f64; 3],
) -> Option<Volume> {
    let k = shell_scale(lo, hi)?;
    let centre: [f64; 3] = std::array::from_fn(|i| lo[i] * 0.5 + hi[i] * 0.5);
    let (mut volume, mut magnitude, mut bound) = (0.0_f64, 0.0_f64, 0.0_f64);
    for &f in faces {
        let [a, b, c] = unit
            .corner_points(f as usize)
            .map(|q| scaled_offset(q, centre, k));
        let d = dot(a, cross(b, c));
        volume += d;
        magnitude += d.abs();
        bound += norm(a) * norm(b) * norm(c);
    }
    // Each triple product errs by at most a few ulps of |a||b||c|; summing n terms adds
    // at most n more. Absolute underflow of scaled coordinates is covered separately.
    let n = faces.len() as f64;
    let error = 4.0 * (n + 8.0) * f64::EPSILON * bound + 16.0 * (n + 8.0) * f64::MIN_POSITIVE;
    if !volume.is_finite() || volume.abs() <= error || volume.abs() <= VOLUME_RESOLUTION * magnitude
    {
        return None;
    }
    Some(Volume {
        positive: volume > 0.0,
        local_mm3: mul_pow2(volume / 6.0, -3 * k),
    })
}

struct Shell {
    closed: bool,
    first: u32,
    lo: [f64; 3],
    hi: [f64; 3],
    scale: Option<i32>,
    volume: Option<Volume>,
    samples: Vec<[f64; 3]>,
}

pub(super) fn bounds(unit: &Unit, faces: &[u32]) -> ([f64; 3], [f64; 3]) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for &f in faces {
        for p in unit.corner_points(f as usize) {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
    }
    (lo, hi)
}

fn world_bounds(unit: &Unit, faces: &[u32]) -> ([f64; 3], [f64; 3]) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for &f in faces {
        for p in unit.corner_points(f as usize) {
            let w = unit.world(p);
            for k in 0..3 {
                lo[k] = lo[k].min(w[k]);
                hi[k] = hi[k].max(w[k]);
            }
        }
    }
    (lo, hi)
}

/// Up to three distinct shell vertices: minimum x, maximum x and minimum z.
pub(super) fn samples(unit: &Unit, faces: &[u32]) -> Vec<[f64; 3]> {
    let mut picks: [Option<[f64; 3]>; 3] = [None; 3];
    for &f in faces {
        for p in unit.corner_points(f as usize) {
            if picks[0].is_none_or(|q| p[0] < q[0]) {
                picks[0] = Some(p);
            }
            if picks[1].is_none_or(|q| p[0] > q[0]) {
                picks[1] = Some(p);
            }
            if picks[2].is_none_or(|q| p[2] < q[2]) {
                picks[2] = Some(p);
            }
        }
    }
    let mut out: Vec<[f64; 3]> = Vec::with_capacity(3);
    for p in picks.into_iter().flatten() {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn box_encloses(outer_lo: [f64; 3], outer_hi: [f64; 3], lo: [f64; 3], hi: [f64; 3]) -> bool {
    (0..3).all(|k| outer_lo[k] <= lo[k] && hi[k] <= outer_hi[k])
}

/// World bounds of one other object, used only in per-object scope.
pub(super) struct Foreign {
    pub object: usize,
    pub lo: [f64; 3],
    pub hi: [f64; 3],
}

/// Classify every component of one unit. Returns the number of closed shells.
#[allow(clippy::too_many_arguments)]
pub(super) fn analyse(
    unit: &Unit,
    topo: &Topology,
    foreign: &[&Foreign],
    budget: &mut Budget,
    limits: &CheckLimits,
    visits: &mut u64,
    section: &mut Section,
    records: &mut Vec<ShellRecord>,
    records_truncated: &mut bool,
) -> Result<u64, Stop> {
    let count = topo.components();
    let mut shells = Vec::with_capacity(count);
    for c in 0..count {
        budget.poll()?;
        budget.shell(1)?;
        let faces = topo.component(c);
        budget.shell(faces.len() as u64)?;
        let (lo, hi) = bounds(unit, faces);
        let closed = topo.flags[c].closed_manifold();
        let volume = if closed {
            if shell_scale(lo, hi).is_some() {
                budget.shell(faces.len() as u64)?;
            }
            signed_volume(unit, faces, lo, hi)
        } else {
            None
        };
        let sample_points = if closed {
            budget.shell(faces.len() as u64)?;
            samples(unit, faces)
        } else {
            Vec::new()
        };
        shells.push(Shell {
            closed,
            first: faces[0],
            lo,
            hi,
            scale: shell_scale(lo, hi),
            volume,
            samples: sample_points,
        });
    }

    let exhausted_note = format!(
        "max_containment_visits {} exhausted",
        limits.max_containment_visits
    );
    let mut exhausted = false;
    let mut depth: Vec<Option<u32>> = shells.iter().map(|s| s.closed.then_some(0)).collect();
    let mut note: Vec<Option<String>> = vec![None; count];
    // Every candidate pair is charged one visit and polled, rejected or not.
    'inner: for b in 0..count {
        if !shells[b].closed {
            continue;
        }
        for a in 0..count {
            if a == b {
                continue;
            }
            budget.poll()?;
            budget.containment(1)?;
            *visits = visits.saturating_add(1);
            if *visits > limits.max_containment_visits {
                exhausted = true;
            }
            if !exhausted && !box_encloses(shells[a].lo, shells[a].hi, shells[b].lo, shells[b].hi) {
                continue;
            }
            if !exhausted && !shells[a].closed {
                depth[b] = None;
                note[b] = Some(
                    "the bounds of an open or non-manifold component enclose this shell".into(),
                );
                continue 'inner;
            }
            let cost = shells[b].samples.len() as u64 * topo.component(a).len() as u64;
            if exhausted || visits.saturating_add(cost) > limits.max_containment_visits {
                exhausted = true;
                for later in b..count {
                    if shells[later].closed {
                        depth[later] = None;
                        note[later] = Some(exhausted_note.clone());
                    }
                }
                break 'inner;
            }
            budget.containment(cost)?;
            *visits += cost;
            let Some(k) = shells[a].scale else {
                depth[b] = None;
                note[b] = Some("an enclosing shell has no resolvable extent".into());
                continue 'inner;
            };
            let found: Vec<Containment> = shells[b]
                .samples
                .iter()
                .map(|&p| containment(unit, topo.component(a), p, k))
                .collect();
            if found.iter().all(|&c| c == Containment::Inside) {
                depth[b] = depth[b].map(|d| d + 1);
            } else if !found.iter().all(|&c| c == Containment::Outside) {
                depth[b] = None;
                note[b] = Some(
                    "containment by another shell is ambiguous: touching, tangent or intersecting"
                        .into(),
                );
                continue 'inner;
            }
        }
    }
    budget.check()?;
    if exhausted {
        section.note(exhausted_note.clone());
    }

    // Per-object scope: another object's bounds around this shell make its nesting,
    // and so its expected orientation, unknowable without the declared world scope.
    let mut foreign_enclosed = 0_u64;
    if !foreign.is_empty() {
        for c in 0..count {
            if depth[c].is_none() {
                continue;
            }
            budget.shell(topo.component(c).len() as u64)?;
            let (lo, hi) = world_bounds(unit, topo.component(c));
            for other in foreign {
                budget.poll()?;
                budget.containment(1)?;
                *visits = visits.saturating_add(1);
                if *visits > limits.max_containment_visits {
                    depth[c] = None;
                    note[c] = Some(exhausted_note.clone());
                    if !exhausted {
                        exhausted = true;
                        section.note(exhausted_note.clone());
                    }
                    break;
                }
                if box_encloses(other.lo, other.hi, lo, hi) {
                    depth[c] = None;
                    note[c] = Some(format!(
                        "per_object scope: the bounds of object {} enclose this shell; cross-object nesting is not evaluated (use world scope)",
                        other.object
                    ));
                    foreign_enclosed += 1;
                    break;
                }
            }
        }
        budget.check()?;
    }
    if foreign_enclosed > 0 {
        section.note(format!(
            "per_object scope: {foreign_enclosed} shells lie within another object's bounds; their nesting is not evaluated"
        ));
    }

    let mut closed_shells = 0;
    for (c, shell) in shells.iter().enumerate() {
        budget.shell(1)?;
        let example = unit.faces[shell.first as usize];
        let location = Some(unit.centroid_mm(shell.first as usize));
        let faces = topo.component(c).len() as u64;
        let (orientation, world_volume) = match (shell.closed, shell.volume) {
            (false, _) => (ShellOrientation::NotClosedManifold, None),
            (true, Some(v)) if unit.det_sign != 0.0 => {
                let outward = v.positive == (unit.det_sign > 0.0);
                let w = v.local_mm3 * unit.det;
                (
                    if outward {
                        ShellOrientation::Outward
                    } else {
                        ShellOrientation::Inward
                    },
                    (w.is_finite() && w != 0.0 && (w > 0.0) == outward).then_some(w),
                )
            }
            (true, _) => (ShellOrientation::Unresolved, None),
        };
        let expected = depth[c].map(|d| {
            if d % 2 == 0 {
                ShellOrientation::Outward
            } else {
                ShellOrientation::Inward
            }
        });
        if shell.closed {
            closed_shells += 1;
            match (orientation, expected, depth[c]) {
                (ShellOrientation::Unresolved, _, _) => section.inconclusive(|| {
                    let why = if unit.det_sign == 0.0 {
                        "singular or numerically unresolved object transform"
                    } else {
                        "signed volume within its error bound"
                    };
                    finding(
                        "unresolved_shell_orientation",
                        vec![example],
                        location,
                        Some(why.into()),
                    )
                }),
                (_, None, _) => section.inconclusive(|| {
                    finding(
                        "ambiguous_nesting",
                        vec![example],
                        location,
                        note[c].clone(),
                    )
                }),
                (o, Some(e), _) if o == e => section.out.covered += faces,
                (ShellOrientation::Outward, _, Some(d)) => {
                    section.out.covered += faces;
                    section.find(|| {
                        finding(
                            "cavity_outward",
                            vec![example],
                            location,
                            Some(format!(
                                "nesting depth {d}: an enclosed cavity boundary must face inward"
                            )),
                        )
                    });
                }
                (_, _, d) => {
                    section.out.covered += faces;
                    section.find(|| {
                        finding(
                            "inverted_shell",
                            vec![example],
                            location,
                            Some(format!(
                                "nesting depth {}: this boundary must face outward",
                                d.unwrap_or(0)
                            )),
                        )
                    });
                }
            }
        }
        if records.len() < limits.max_shell_records {
            records.push(ShellRecord {
                object: unit.object,
                faces,
                example_face: example,
                closed: shell.closed,
                signed_volume_mm3: world_volume,
                orientation,
                nesting_depth: depth[c],
                expected_orientation: expected,
            });
        } else {
            *records_truncated = true;
        }
    }
    Ok(closed_shells)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::IDENTITY;
    use crate::modeller::spatial::FaceRef;

    const OUTWARD_BOX: [[u32; 3]; 12] = [
        [0, 2, 3],
        [0, 3, 1],
        [4, 5, 7],
        [4, 7, 6],
        [0, 1, 5],
        [0, 5, 4],
        [2, 6, 7],
        [2, 7, 3],
        [0, 4, 6],
        [0, 6, 2],
        [1, 3, 7],
        [1, 7, 5],
    ];

    fn unit(points: Vec<[f64; 3]>, corners: Vec<[u32; 3]>) -> (Unit, Vec<u32>) {
        let n = corners.len();
        let faces = (0..n)
            .map(|face| FaceRef {
                object: 0,
                mesh: 0,
                face,
            })
            .collect();
        let unit = Unit {
            object: Some(0),
            to_world: IDENTITY,
            det: 1.0,
            det_sign: 1.0,
            faces,
            corners,
            points,
        };
        (unit, (0..n as u32).collect())
    }

    /// Box [0,2s]^3; vertex i has x from bit 0, y from bit 1, z from bit 2.
    fn box_unit(outward: bool, s: f64) -> (Unit, Vec<u32>) {
        let points = (0..8)
            .map(|i| {
                [
                    if i & 1 == 0 { 0.0 } else { 2.0 * s },
                    if i & 2 == 0 { 0.0 } else { 2.0 * s },
                    if i & 4 == 0 { 0.0 } else { 2.0 * s },
                ]
            })
            .collect();
        let corners = OUTWARD_BOX
            .iter()
            .map(|&[a, b, c]| if outward { [a, b, c] } else { [a, c, b] })
            .collect();
        unit(points, corners)
    }

    fn contains(unit: &Unit, faces: &[u32], p: [f64; 3]) -> Containment {
        let (lo, hi) = bounds(unit, faces);
        containment(unit, faces, p, shell_scale(lo, hi).unwrap())
    }

    #[test]
    fn winding_number_classifies_inside_outside_and_surface_points() {
        let (unit, faces) = box_unit(true, 1.0);
        assert_eq!(
            contains(&unit, &faces, [1.0, 1.0, 1.0]),
            Containment::Inside
        );
        assert_eq!(
            contains(&unit, &faces, [1e-9, 1.0, 1.0]),
            Containment::Inside,
            "just inside a face"
        );
        assert_eq!(
            contains(&unit, &faces, [3.0, 1.0, 1.0]),
            Containment::Outside
        );
        assert_eq!(
            contains(&unit, &faces, [-1e-9, 1.0, 1.0]),
            Containment::Outside,
            "just outside a face"
        );
        assert_eq!(
            contains(&unit, &faces, [100.0, -50.0, 7.0]),
            Containment::Outside
        );
        for on_surface in [
            [0.0, 0.5, 1.5],
            [0.0, 1.0, 1.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [2.0, 2.0, 2.0],
        ] {
            assert_eq!(
                contains(&unit, &faces, on_surface),
                Containment::Ambiguous,
                "{on_surface:?}"
            );
        }
    }

    #[test]
    fn inward_shell_contains_with_negative_winding() {
        let (unit, faces) = box_unit(false, 1.0);
        assert_eq!(
            contains(&unit, &faces, [1.0, 1.0, 1.0]),
            Containment::Inside
        );
        assert_eq!(
            contains(&unit, &faces, [-1.0, 1.0, 1.0]),
            Containment::Outside
        );
        let (lo, hi) = bounds(&unit, &faces);
        let v = signed_volume(&unit, &faces, lo, hi).unwrap();
        assert!(!v.positive && (v.local_mm3 + 8.0).abs() < 1e-12, "{v:?}");
    }

    #[test]
    fn tiny_and_huge_shells_keep_orientation_and_containment() {
        // 2^-600 and 2^500 boxes: raw triple products underflow or overflow, but the
        // exactly rescaled computation keeps sign and containment.
        for s in [2.0_f64.powi(-600), 2.0_f64.powi(500)] {
            for outward in [true, false] {
                let (unit, faces) = box_unit(outward, s);
                let (lo, hi) = bounds(&unit, &faces);
                let v = signed_volume(&unit, &faces, lo, hi).unwrap_or_else(|| panic!("s={s:e}"));
                assert_eq!(v.positive, outward, "s={s:e}");
                assert_eq!(
                    contains(&unit, &faces, [s, s, s]),
                    Containment::Inside,
                    "s={s:e}"
                );
                assert_eq!(
                    contains(&unit, &faces, [3.0 * s, s, s]),
                    Containment::Outside,
                    "s={s:e}"
                );
                assert_eq!(
                    contains(&unit, &faces, [0.0, s, s]),
                    Containment::Ambiguous,
                    "s={s:e}"
                );
            }
        }
    }

    #[test]
    fn sol2_outward_tetrahedron_at_2_pow_minus_170_is_outward() {
        let s = 2.0_f64.powi(-170);
        let points = vec![[0.0; 3], [s, 0.0, 0.0], [0.0, s, 0.0], [0.0, 0.0, s]];
        let (unit, faces) = unit(points, vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]]);
        let (lo, hi) = bounds(&unit, &faces);
        let v = signed_volume(&unit, &faces, lo, hi).unwrap();
        assert!(v.positive);
        assert_eq!(v.local_mm3, 2.0_f64.powi(-510) / 6.0);
    }

    #[test]
    fn flat_closed_pair_has_no_volume_sign() {
        let (unit, faces) = unit(
            vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0, 1, 2], [0, 2, 1]],
        );
        let (lo, hi) = bounds(&unit, &faces);
        assert_eq!(signed_volume(&unit, &faces, lo, hi), None);
    }

    #[test]
    fn samples_are_distinct_extreme_vertices() {
        let (unit, faces) = box_unit(true, 1.0);
        let picks = samples(&unit, &faces);
        assert!(picks.len() >= 2 && picks.len() <= 3);
        assert!(picks.iter().any(|p| p[0] == 0.0) && picks.iter().any(|p| p[0] == 2.0));
        assert!(picks.iter().all(|p| unit.points.contains(p)));
    }
}
