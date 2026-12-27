//! Axis-aligned clipping by exact rational crossings, with half-open vertex
//! ownership. NonZero winding is evaluated before inward integer quantization.
use super::*;
use std::cmp::Ordering;
#[derive(Clone, Copy, Debug)]
struct Crossing {
    n: i128,
    d: i128,
    delta: i32,
}
impl Crossing {
    fn compare(self, z: Self) -> Ordering {
        // |coordinates|<=1e9: |numerator|<=4e18 and denominator<=2e9;
        // products stay <8e27, well within signed i128. No f64 predicate.
        (self.n * z.d).cmp(&(z.n * self.d))
    }
    fn floor(self) -> i64 {
        self.n.div_euclid(self.d) as i64
    }
    fn ceil(self) -> i64 {
        (-(-self.n).div_euclid(self.d)) as i64
    }
}
#[derive(Debug)]
pub(super) struct Rows {
    pub spans: Vec<[p::Point; 2]>,
    pub collapsed: Vec<[p::Point; 2]>,
}
fn point(axis: Axis, u: i64, v: i64) -> p::Point {
    match axis {
        Axis::X => p::Point { x: u, y: v },
        Axis::Y => p::Point { x: v, y: u },
    }
}
fn axes(axis: Axis, p: p::Point) -> (i64, i64) {
    match axis {
        Axis::X => (p.x, p.y),
        Axis::Y => (p.y, p.x),
    }
}
pub(super) fn rows(
    domain: &PolygonSet,
    axis: Axis,
    pitch: i64,
    phase: i64,
    b: &mut WorkBudget,
) -> p::Result<Rows> {
    if pitch <= 0 {
        return Err(p::error("fill_spacing", "Positive integer pitch required."));
    }
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let mut edges = 0usize;
    for ring in domain.rings() {
        edges = edges
            .checked_add(ring.points.len())
            .ok_or_else(|| p::error("resource_budget", "Fill edge overflow"))?;
        for &p in &ring.points {
            b.charge(0, 1)?;
            let (_, v) = axes(axis, p);
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if edges == 0 {
        return Ok(Rows {
            spans: vec![],
            collapsed: vec![],
        });
    }
    // Validated coordinate range guarantees these signed differences fit i64.
    let first = -(phase - lo).div_euclid(pitch);
    let last = (hi - phase).div_euclid(pitch);
    let count = last
        .checked_sub(first)
        .and_then(|n| n.checked_add(1))
        .unwrap_or(0)
        .max(0) as u64;
    // Charge candidate visits before allocation, then exact per-row work below.
    b.charge(0, count)?;
    let mut out = Rows {
        spans: vec![],
        collapsed: vec![],
    };
    for index in first..=last {
        let row = phase
            .checked_add(
                index
                    .checked_mul(pitch)
                    .ok_or_else(|| p::error("numeric_overflow", "Fill row overflow"))?,
            )
            .ok_or_else(|| p::error("numeric_overflow", "Fill row overflow"))?;
        let intervals = b.temporary(|b| {
            reserve::<Crossing>(edges, b)?;
            let mut crossings = Vec::with_capacity(edges);
            for ring in domain.rings() {
                for (&a, &z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
                    b.charge(0, 1)?;
                    let (u0, v0) = axes(axis, a);
                    let (u1, v1) = axes(axis, z);
                    if v0 == v1 || row < v0.min(v1) || row >= v0.max(v1) {
                        continue;
                    }
                    let mut d = (v1 - v0) as i128;
                    let mut n = u0 as i128 * d + (row - v0) as i128 * (u1 - u0) as i128;
                    if d < 0 {
                        d = -d;
                        n = -n;
                    }
                    crossings.push(Crossing {
                        n,
                        d,
                        delta: if v1 > v0 { 1 } else { -1 },
                    });
                }
            }
            b.charge(
                0,
                (crossings.len() as u64)
                    .checked_mul(crossings.len().max(1).ilog2() as u64 + 1)
                    .ok_or_else(|| p::error("resource_budget", "Fill sort overflow"))?,
            )?;
            crossings.sort_unstable_by(|a, z| a.compare(*z));
            reserve::<[Crossing; 2]>(crossings.len() / 2, b)?;
            let mut intervals = Vec::with_capacity(crossings.len() / 2);
            let mut winding = 0i64;
            let mut start = None;
            let mut i = 0;
            while i < crossings.len() {
                let at = crossings[i];
                let before = winding;
                while i < crossings.len() && crossings[i].compare(at) == Ordering::Equal {
                    b.charge(0, 1)?;
                    winding = winding
                        .checked_add(crossings[i].delta as i64)
                        .ok_or_else(|| p::error("numeric_overflow", "Fill winding overflow"))?;
                    i += 1;
                }
                if before == 0 && winding != 0 {
                    start = Some(at);
                }
                if before != 0 && winding == 0 {
                    intervals.push([
                        start
                            .take()
                            .ok_or_else(|| p::error("fill_topology", "Unpaired fill crossing"))?,
                        at,
                    ]);
                }
            }
            if winding != 0 || start.is_some() {
                return Err(p::error(
                    "fill_topology",
                    "Open fill winding cannot become a path.",
                ));
            }
            let retained = (intervals.capacity() * std::mem::size_of::<[Crossing; 2]>()) as u64;
            Ok((intervals, retained))
        })?;
        for [a, z] in intervals {
            let left = a.ceil();
            let right = z.floor();
            let dest = if right > left {
                &mut out.spans
            } else {
                &mut out.collapsed
            };
            grow(dest, b)?;
            // For unresolved intervals keep the enclosing endpoint ticks. Never
            // invent a positive extrusion for an interval under one tick.
            dest.push(if right > left {
                [point(axis, left, row), point(axis, right, row)]
            } else {
                [point(axis, a.floor(), row), point(axis, z.ceil(), row)]
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn budget() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 1024 * 1024,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1024,
        })
        .unwrap()
    }
    fn polygon(points: &[(i64, i64)]) -> PolygonSet {
        PolygonSet::from_rings(
            vec![p::Ring {
                points: points.iter().map(|&(x, y)| p::Point { x, y }).collect(),
            }],
            &AccuracyPolicy::default(),
            &mut budget(),
        )
        .unwrap()
    }
    #[test]
    fn exact_rational_inward_clipping_and_half_open_vertex_rows() {
        let domain = polygon(&[(0, 0), (5, 3), (0, 6)]);
        let result = rows(&domain, Axis::X, 1, 0, &mut budget()).unwrap();
        assert_eq!(
            result
                .spans
                .iter()
                .map(|p| (p[0].y, p[0].x, p[1].x))
                .collect::<Vec<_>>(),
            vec![(1, 0, 1), (2, 0, 3), (3, 0, 5), (4, 0, 3), (5, 0, 1)]
        );
        assert!(result.collapsed.is_empty());
        // Every rational x=5*y/3 is clipped inward, not rounded through source.
        for span in &result.spans {
            let y = span[0].y.min(6 - span[0].y);
            assert!(span[1].x * 3 <= 5 * y);
            assert!((span[1].x + 1) * 3 > 5 * y);
        }
    }
    #[test]
    fn sub_tick_positive_intervals_remain_located_and_negative_phase_is_exact() {
        let narrow = polygon(&[(0, 0), (1, 3), (0, 6)]);
        let result = rows(&narrow, Axis::X, 1, 0, &mut budget()).unwrap();
        assert_eq!(result.spans.len(), 1);
        assert_eq!(
            result.spans[0],
            [p::Point { x: 0, y: 3 }, p::Point { x: 1, y: 3 }]
        );
        assert_eq!(result.collapsed.len(), 4);
        let shifted = polygon(&[(-10, -10), (-2, -10), (-2, -2), (-10, -2)]);
        let rows = rows(&shifted, Axis::X, 3, -1, &mut budget()).unwrap();
        assert_eq!(
            rows.spans.iter().map(|p| p[0].y).collect::<Vec<_>>(),
            vec![-10, -7, -4]
        );
        assert!(rows.spans.iter().all(|p| p[0].x == -10 && p[1].x == -2));
    }
    #[test]
    fn cancelled_and_work_limited_clipping_produces_no_partial_rows() {
        let domain = polygon(&[(0, 0), (10, 0), (10, 10), (0, 10)]);
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            rows(&domain, Axis::X, 1, 0, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
}
