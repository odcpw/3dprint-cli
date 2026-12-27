//! Exact area witness for a local replacement of emitted fill paths.
//! No Boolean result is used as the required set: its newly rounded vertices
//! could erase a real sliver narrower than one grid tick.
use super::*;

#[derive(Debug, Clone, Copy)]
pub(super) struct FaceWitness {
    pub edge: [p::Point; 2],
    pub numerator: i128,
    pub denominator: i128,
    pub side: i8,
}

#[derive(Clone, Copy)]
struct Edge {
    a: p::Point,
    z: p::Point,
}

#[derive(Clone, Copy)]
struct Fraction {
    n: i128,
    d: i128,
}

#[derive(Clone, Copy)]
struct Sample {
    edge: Edge,
    t: Fraction,
    side: i8,
}

fn uncertain() -> p::PlanarError {
    p::error("numeric_uncertainty", "Exact local face arithmetic overflow")
}
fn add(a: i128, z: i128) -> p::Result<i128> { a.checked_add(z).ok_or_else(uncertain) }
fn sub(a: i128, z: i128) -> p::Result<i128> { a.checked_sub(z).ok_or_else(uncertain) }
fn mul(a: i128, z: i128) -> p::Result<i128> { a.checked_mul(z).ok_or_else(uncertain) }

fn cross(dx: i128, dy: i128, x: i128, y: i128) -> p::Result<i128> {
    sub(mul(dx, y)?, mul(dy, x)?)
}
fn orient(e: Edge, p: p::Point) -> p::Result<i128> {
    cross(
        sub(e.z.x as i128, e.a.x as i128)?,
        sub(e.z.y as i128, e.a.y as i128)?,
        sub(p.x as i128, e.a.x as i128)?,
        sub(p.y as i128, e.a.y as i128)?,
    )
}
fn bounds(e: Edge) -> [[i64; 2]; 2] {
    [[e.a.x.min(e.z.x), e.a.y.min(e.z.y)],
     [e.a.x.max(e.z.x), e.a.y.max(e.z.y)]]
}
fn touches(a: [[i64; 2]; 2], z: [[i64; 2]; 2]) -> bool {
    (0..2).all(|k| a[0][k] <= z[1][k] && z[0][k] <= a[1][k])
}
fn push_edge(
    edges: &mut Vec<Edge>, a: p::Point, z: p::Point,
    interest: [[i64; 2]; 2], b: &mut WorkBudget,
) -> p::Result<()> {
    if a != z && touches(bounds(Edge { a, z }), interest) {
        grow(edges, b)?;
        edges.push(Edge { a, z });
    }
    Ok(())
}
fn set_edges(
    set: &PolygonSet, edges: &mut Vec<Edge>, interest: [[i64; 2]; 2],
    b: &mut WorkBudget,
) -> p::Result<()> {
    for ring in set.rings() {
        for (a, z) in ring.points.iter().copied().zip(
            ring.points.iter().copied().cycle().skip(1)).take(ring.points.len())
        {
            b.charge(0, 1)?;
            push_edge(edges, a, z, interest, b)?;
        }
    }
    Ok(())
}
fn box_edges(
    rect: [[i64; 2]; 2], edges: &mut Vec<Edge>,
    interest: [[i64; 2]; 2], b: &mut WorkBudget,
) -> p::Result<()> {
    if rect[0][0] >= rect[1][0] || rect[0][1] >= rect[1][1] { return Ok(()); }
    let [lo, hi] = rect;
    let p = [
        p::Point { x: lo[0], y: lo[1] }, p::Point { x: hi[0], y: lo[1] },
        p::Point { x: hi[0], y: hi[1] }, p::Point { x: lo[0], y: hi[1] },
    ];
    for i in 0..4 { push_edge(edges, p[i], p[(i + 1) % 4], interest, b)?; }
    Ok(())
}
fn rectangle_edges(rect: [[i64; 2]; 2]) -> [Edge; 4] {
    let [lo, hi] = rect;
    let p = [
        p::Point { x: lo[0], y: lo[1] }, p::Point { x: hi[0], y: lo[1] },
        p::Point { x: hi[0], y: hi[1] }, p::Point { x: lo[0], y: hi[1] },
    ];
    std::array::from_fn(|i| Edge { a: p[i], z: p[(i + 1) % 4] })
}
fn interest_bounds(
    required: &PolygonSet, boxes: &[[[i64; 2]; 2]], b: &mut WorkBudget,
) -> p::Result<Option<[[i64; 2]; 2]>> {
    let mut r = [[i64::MAX; 2], [i64::MIN; 2]];
    for point in required.rings().flat_map(|ring| &ring.points) {
        b.charge(0, 1)?;
        r[0][0] = r[0][0].min(point.x); r[0][1] = r[0][1].min(point.y);
        r[1][0] = r[1][0].max(point.x); r[1][1] = r[1][1].max(point.y);
    }
    let mut w = [[i64::MAX; 2], [i64::MIN; 2]];
    for rect in boxes {
        b.charge(0, 1)?;
        if rect[0][0] >= rect[1][0] || rect[0][1] >= rect[1][1] { continue; }
        for k in 0..2 {
            w[0][k] = w[0][k].min(rect[0][k]);
            w[1][k] = w[1][k].max(rect[1][k]);
        }
    }
    let out = [[r[0][0].max(w[0][0]), r[0][1].max(w[0][1])],
               [r[1][0].min(w[1][0]), r[1][1].min(w[1][1])]];
    Ok(((0..2).all(|k| out[0][k] < out[1][k])).then_some(out))
}

fn between(x: i128, z: i128) -> bool {
    x == 0 || z == 0 || x.signum() != z.signum()
}
fn push_fraction(cuts: &mut Vec<Fraction>, n: i128, d: i128, b: &mut WorkBudget) -> p::Result<()> {
    if d == 0 { return Ok(()); }
    let (n, d) = if d < 0 { (n.checked_neg().ok_or_else(uncertain)?,
                              d.checked_neg().ok_or_else(uncertain)?) } else { (n, d) };
    if n > 0 && n < d {
        grow(cuts, b)?;
        cuts.push(Fraction { n, d });
    }
    Ok(())
}
fn split_at(e: Edge, f: Edge, cuts: &mut Vec<Fraction>, b: &mut WorkBudget) -> p::Result<()> {
    b.charge(0, 1)?;
    if !touches(bounds(e), bounds(f)) { return Ok(()); }
    let a = orient(f, e.a)?;
    let z = orient(f, e.z)?;
    if a == 0 && z == 0 {
        let dx = sub(e.z.x as i128, e.a.x as i128)?;
        let dy = sub(e.z.y as i128, e.a.y as i128)?;
        let x_axis = dx.abs() >= dy.abs();
        let (start, span) = if x_axis { (e.a.x as i128, dx) } else { (e.a.y as i128, dy) };
        for point in [f.a, f.z] {
            let value = if x_axis { point.x as i128 } else { point.y as i128 };
            push_fraction(cuts, sub(value, start)?, span, b)?;
        }
    } else if between(a, z) && between(orient(e, f.a)?, orient(e, f.z)?) {
        push_fraction(cuts, a, sub(a, z)?, b)?;
    }
    Ok(())
}

// Sign of a vertex coordinate minus P(ε), where P is the exact rational
// mediant on e plus ε times its side normal and ε² times its tangent.
fn coordinate_minus_sample(value: i64, axis: usize, s: Sample) -> p::Result<i8> {
    let (start, delta, normal) = if axis == 0 {
        (s.edge.a.x as i128, sub(s.edge.z.x as i128, s.edge.a.x as i128)?,
         sub(s.edge.a.y as i128, s.edge.z.y as i128)? * s.side as i128)
    } else {
        (s.edge.a.y as i128, sub(s.edge.z.y as i128, s.edge.a.y as i128)?,
         sub(s.edge.z.x as i128, s.edge.a.x as i128)? * s.side as i128)
    };
    let base = sub(mul(sub(value as i128, start)?, s.t.d)?, mul(delta, s.t.n)?)?;
    if base != 0 { return Ok(base.signum() as i8); }
    if normal != 0 { return Ok((-normal.signum()) as i8); }
    Ok((-delta.signum()) as i8)
}
fn orientation_at(e: Edge, s: Sample) -> p::Result<i8> {
    let start = orient(e, s.edge.a)?;
    let end = orient(e, s.edge.z)?;
    let base = add(mul(start, s.t.d)?, mul(sub(end, start)?, s.t.n)?)?;
    if base != 0 { return Ok(base.signum() as i8); }
    let ex = sub(e.z.x as i128, e.a.x as i128)?;
    let ey = sub(e.z.y as i128, e.a.y as i128)?;
    let tx = sub(s.edge.z.x as i128, s.edge.a.x as i128)?;
    let ty = sub(s.edge.z.y as i128, s.edge.a.y as i128)?;
    let side = cross(ex, ey, -ty * s.side as i128, tx * s.side as i128)?;
    if side != 0 { return Ok(side.signum() as i8); }
    let tangent = cross(ex, ey, tx, ty)?;
    if tangent == 0 { return Err(uncertain()); }
    Ok(tangent.signum() as i8)
}
fn ring_contains(ring: &p::Ring, s: Sample, b: &mut WorkBudget) -> p::Result<bool> {
    let mut winding = 0i64;
    for (a, z) in ring.points.iter().copied().zip(
        ring.points.iter().copied().cycle().skip(1)).take(ring.points.len())
    {
        b.charge(0, 1)?;
        if a == z { continue; }
        let ay = coordinate_minus_sample(a.y, 1, s)?;
        let zy = coordinate_minus_sample(z.y, 1, s)?;
        if ay <= 0 && zy > 0 && orientation_at(Edge { a, z }, s)? > 0 {
            winding = winding.checked_add(1).ok_or_else(uncertain)?;
        }
        if ay > 0 && zy <= 0 && orientation_at(Edge { a, z }, s)? < 0 {
            winding = winding.checked_sub(1).ok_or_else(uncertain)?;
        }
    }
    Ok(winding != 0)
}
fn set_contains(set: &PolygonSet, s: Sample, b: &mut WorkBudget) -> p::Result<bool> {
    for region in &set.regions {
        if !ring_contains(&region.outer, s, b)? { continue; }
        let mut in_hole = false;
        for hole in &region.holes {
            if ring_contains(hole, s, b)? { in_hole = true; break; }
        }
        if !in_hole { return Ok(true); }
    }
    Ok(false)
}
fn box_contains(rect: [[i64; 2]; 2], s: Sample) -> p::Result<bool> {
    if (0..2).any(|k| rect[0][k] >= rect[1][k]) { return Ok(false); }
    let x = coordinate_minus_sample(rect[0][0], 0, s)? < 0
        && coordinate_minus_sample(rect[1][0], 0, s)? > 0;
    let y = coordinate_minus_sample(rect[0][1], 1, s)? < 0
        && coordinate_minus_sample(rect[1][1], 1, s)? > 0;
    Ok(x && y)
}
fn any_box_contains(
    boxes: &[[[i64; 2]; 2]], s: Sample, b: &mut WorkBudget,
) -> p::Result<bool> {
    for &rect in boxes {
        b.charge(0, 1)?;
        if box_contains(rect, s)? { return Ok(true); }
    }
    Ok(false)
}

/// Finds a positive-area face of target ∩ boxes ∩ required outside both
/// neighbour and candidate. The five inputs are the original integer rings;
/// no intersection or difference polygon is constructed or rounded.
pub(super) fn uncovered_face(
    target: &PolygonSet, required: &PolygonSet, neighbour: &PolygonSet,
    candidate: &PolygonSet, boxes: &[[[i64; 2]; 2]], b: &mut WorkBudget,
) -> p::Result<Option<FaceWitness>> {
    b.temporary(|b| {
        let Some(interest) = interest_bounds(required, boxes, b)? else {
            return Ok((None, 0));
        };
        let mut edges = Vec::new();
        for set in [target, required, neighbour, candidate] {
            set_edges(set, &mut edges, interest, b)?;
        }
        for rect in boxes { box_edges(*rect, &mut edges, interest, b)?; }
        let interest_sides = rectangle_edges(interest);
        for &edge in &edges {
            let found = b.temporary(|b| {
                let mut cuts = Vec::new();
                grow(&mut cuts, b)?; cuts.push(Fraction { n: 0, d: 1 });
                grow(&mut cuts, b)?; cuts.push(Fraction { n: 1, d: 1 });
                for &other in &edges { split_at(edge, other, &mut cuts, b)?; }
                for &side in &interest_sides { split_at(edge, side, &mut cuts, b)?; }
                let max = cuts.iter().fold(1i128, |m, t| m.max(t.n).max(t.d));
                if max.checked_mul(max).is_none() { return Err(uncertain()); }
                b.charge(0, (cuts.len() as u64).saturating_mul(cuts.len().max(1).ilog2() as u64 + 1))?;
                cuts.sort_unstable_by(|a, z| (a.n * z.d).cmp(&(z.n * a.d)));
                cuts.dedup_by(|a, z| a.n * z.d == z.n * a.d);
                for pair in cuts.windows(2) {
                    let t = Fraction { n: add(pair[0].n, pair[1].n)?,
                                       d: add(pair[0].d, pair[1].d)? };
                    for side in [-1, 1] {
                        let s = Sample { edge, t, side };
                        if !box_contains(interest, s)? { continue; }
                        if set_contains(required, s, b)?
                            && !set_contains(candidate, s, b)?
                            && any_box_contains(boxes, s, b)?
                            && !set_contains(neighbour, s, b)?
                            && set_contains(target, s, b)?
                        {
                            return Ok((Some(FaceWitness {
                                edge: [edge.a, edge.z], numerator: t.n,
                                denominator: t.d, side,
                            }), 0));
                        }
                    }
                }
                Ok((None, 0))
            })?;
            if found.is_some() { return Ok((found, 0)); }
        }
        Ok((None, 0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 16 * 1024 * 1024,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1024,
        }).unwrap()
    }
    fn ring(points: &[(i64, i64)]) -> p::Ring {
        p::Ring { points: points.iter().map(|&(x, y)| p::Point { x, y }).collect() }
    }
    fn poly(points: &[(i64, i64)], b: &mut WorkBudget) -> PolygonSet {
        PolygonSet::from_rings(vec![ring(points)], &AccuracyPolicy::default(), b).unwrap()
    }
    fn rect(lo: (i64, i64), hi: (i64, i64), b: &mut WorkBudget) -> PolygonSet {
        poly(&[(lo.0, lo.1), (hi.0, lo.1), (hi.0, hi.1), (lo.0, hi.1)], b)
    }

    #[test]
    fn a_rational_subtick_true_loss_is_not_erased() {
        let mut b = budget();
        let target = rect((-10, -10), (2000, 10), &mut b);
        // Its upper edge is only one tick high over a thousand-tick run;
        // the open tip is still actual old coverage even if a rounded
        // difference cannot represent every rational point of it.
        let old = poly(&[(0, 0), (1000, 0), (1000, 1)], &mut b);
        let none = empty(&AccuracyPolicy::default());
        let boxes = [[[-10, -10], [2000, 10]]];
        let lost = uncovered_face(&target, &old, &none, &none, &boxes, &mut b).unwrap();
        assert!(lost.is_some(), "an open sub-tick triangle must refuse");
        let one_tick_target = rect((0, 0), (1, 1), &mut b);
        assert!(uncovered_face(&one_tick_target, &old, &none, &none,
            &[[[0, 0], [1, 1]]], &mut b).unwrap().is_some(),
            "a rational intersection far thinner than one tick must still refuse");
        assert!(uncovered_face(&target, &old, &none, &old, &boxes, &mut b)
            .unwrap().is_none(), "identical coverage has neither loss nor gain");
    }

    #[test]
    fn changed_top_covers_the_wave109_crossing_without_a_rounded_required_set() {
        let mut b = budget();
        let target = rect((401_000, 185_000), (418_000, 187_000), &mut b);
        let old = rect((402_000, 185_000), (417_000, 185_791), &mut b);
        let new = rect((402_000, 185_000), (417_000, 185_792), &mut b);
        let neighbour = poly(&[
            (401_000, 185_000), (402_815, 185_791),
            (403_116, 186_038), (401_000, 187_000),
        ], &mut b);
        let boxes = [[[401_000, 185_000], [418_000, 187_000]]];
        assert!(uncovered_face(&target, &old, &neighbour, &new, &boxes, &mut b)
            .unwrap().is_none());
        let none = empty(&AccuracyPolicy::default());
        assert!(uncovered_face(&target, &new, &none, &old, &boxes, &mut b)
            .unwrap().is_some(), "the larger actual top has an open gain");
    }

    #[test]
    fn terminal_recession_refuses_but_real_neighbour_coverage_counts() {
        let mut b = budget();
        let target = rect((-10, -10), (110, 20), &mut b);
        let old = rect((0, 0), (100, 10), &mut b);
        let receded = rect((1, 0), (100, 10), &mut b);
        let none = empty(&AccuracyPolicy::default());
        let boxes = [[[-10, -10], [110, 20]]];
        assert!(uncovered_face(&target, &old, &none, &receded, &boxes, &mut b)
            .unwrap().is_some(), "a one-tick old terminal is real loss");
        let neighbour = rect((0, 0), (1, 10), &mut b);
        assert!(uncovered_face(&target, &old, &neighbour, &receded, &boxes, &mut b)
            .unwrap().is_none(), "the unchanged neighbour covers that piece");
    }

    #[test]
    fn touching_neighbour_regions_are_decided_by_open_area() {
        let mut b = budget();
        let target = rect((-10, -10), (30, 20), &mut b);
        let old = rect((8, 2), (12, 8), &mut b);
        let none = empty(&AccuracyPolicy::default());
        let neighbour = PolygonSet {
            regions: vec![
                p::Region { outer: ring(&[(0, 0), (10, 0), (10, 10), (0, 10)]), holes: vec![] },
                p::Region { outer: ring(&[(10, 0), (20, 0), (20, 10), (10, 10)]), holes: vec![] },
            ],
            quantum_mm: AccuracyPolicy::default().quantum_mm,
            boundary_error_bound_mm: 0.,
            generated_hole_contacts: vec![],
        };
        let boxes = [[[-10, -10], [30, 20]]];
        assert!(uncovered_face(&target, &old, &neighbour, &none, &boxes, &mut b)
            .unwrap().is_none(), "a shared zero-area edge creates no open loss");
        let one_side = PolygonSet { regions: neighbour.regions[..1].to_vec(), ..neighbour };
        assert!(uncovered_face(&target, &old, &one_side, &none, &boxes, &mut b)
            .unwrap().is_some(), "removing one side exposes an open strip");
    }

    #[test]
    fn long_edge_is_split_at_the_culled_interest_boundary() {
        let mut b = budget();
        let interest = [[80, 0], [90, 10]];
        let long = Edge {
            a: p::Point { x: -100, y: 5 },
            z: p::Point { x: 100, y: 5 },
        };
        let mut cuts = vec![Fraction { n: 0, d: 1 }, Fraction { n: 1, d: 1 }];
        for side in rectangle_edges(interest) { split_at(long, side, &mut cuts, &mut b).unwrap(); }
        assert!(cuts.iter().any(|t| t.n * 200 == t.d * 180));
        assert!(cuts.iter().any(|t| t.n * 200 == t.d * 190));

        // A neighbour edge crosses long at x=70, outside interest, and is
        // correctly culled. The open old top strip at x=80..90 still refuses.
        let target = rect((-100, -10), (100, 20), &mut b);
        let old = rect((80, 0), (90, 10), &mut b);
        let candidate = rect((-100, -10), (100, 5), &mut b);
        let neighbour = rect((69, -10), (70, 20), &mut b);
        assert!(uncovered_face(&target, &old, &neighbour, &candidate,
            &[[[-100, -10], [100, 20]]], &mut b).unwrap().is_some());
    }

    #[test]
    fn arithmetic_overflow_refuses_instead_of_accepting() {
        let mut b = budget();
        let overflow_edge = Edge {
            a: p::Point { x: i64::MIN, y: i64::MIN },
            z: p::Point { x: i64::MAX, y: i64::MAX },
        };
        assert_eq!(orient(overflow_edge,
            p::Point { x: i64::MAX, y: i64::MIN }).unwrap_err().code,
            "numeric_uncertainty", "the checked cross-product must overflow");
        let giant = PolygonSet {
            regions: vec![p::Region {
                outer: ring(&[
                    (i64::MIN, i64::MIN), (i64::MAX, i64::MIN),
                    (i64::MAX, i64::MAX), (i64::MIN, i64::MAX),
                ]),
                holes: vec![],
            }],
            quantum_mm: AccuracyPolicy::default().quantum_mm,
            boundary_error_bound_mm: 0.,
            generated_hole_contacts: vec![],
        };
        let none = empty(&AccuracyPolicy::default());
        let e = uncovered_face(&giant, &giant, &none, &none,
            &[[[i64::MIN, i64::MIN], [i64::MAX, i64::MAX]]], &mut b).unwrap_err();
        assert_eq!(e.code, "numeric_uncertainty");
    }

    #[test]
    fn admitted_coordinate_extremes_keep_exact_positive_and_adverse_decisions() {
        let mut b = budget();
        for base in [-999_999_000i64, 999_998_000] {
            let target = rect((base, base), (base + 1000, base + 1000), &mut b);
            let old = rect((base + 100, base + 100),
                (base + 900, base + 900), &mut b);
            let receded = rect((base + 101, base + 100),
                (base + 900, base + 900), &mut b);
            let neighbour = rect((base + 100, base + 100),
                (base + 101, base + 900), &mut b);
            let none = empty(&AccuracyPolicy::default());
            let boxes = [[[base, base], [base + 1000, base + 1000]]];
            assert!(uncovered_face(&target, &old, &none, &receded, &boxes, &mut b)
                .unwrap().is_some(), "one-tick recession at {base} must refuse");
            assert!(uncovered_face(&target, &old, &neighbour, &receded, &boxes, &mut b)
                .unwrap().is_none(), "the same recession covered at {base} must pass");
        }
    }
}
