//! Geometry oracles for the real integer polygon backend, kept from the
//! retired allocation-budget suite (I4a deleted tests/planar_polygon_budget.rs:
//! byte and work allowances no longer refuse). What remains is what the route
//! still relies on: metered and unmetered backend calls agree exactly, the
//! deadline and cancellation reach the backend, and Boolean/offset geometry
//! matches analytic areas. Geometry below is analytic software input; the
//! retained knob is a development STL, not a simulated or physically qualified
//! print. No output is used as its own oracle.
use std::f64::consts::PI;
use std::path::Path;
use threedp_rs::evidence;
use threedp_rs::manufacturing::{
    FixedSlabs, Geometry, IDENTITY, ManufacturingObject, ObjectRole, ResourceBudget,
};
use threedp_rs::planar::*;

const MIB: u64 = 1024 * 1024;

fn execution_meter(limit: u64) -> clipper2_rust::ExecutionMeter {
    clipper2_rust::ExecutionMeter::new(
        limit,
        std::time::Instant::now() + std::time::Duration::from_secs(30),
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
}

fn integer_box(x: i64, y: i64, width: i64, height: i64) -> clipper2_rust::Path64 {
    [
        (x, y),
        (x + width, y),
        (x + width, y + height),
        (x, y + height),
    ]
    .map(|(x, y)| clipper2_rust::Point64::new(x, y))
    .to_vec()
}

fn integer_twice_area(paths: &clipper2_rust::Paths64) -> i128 {
    paths
        .iter()
        .map(|p| {
            (0..p.len())
                .map(|i| {
                    let a = p[i];
                    let b = p[(i + 1) % p.len()];
                    i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y)
                })
                .sum::<i128>()
        })
        .sum()
}

#[test]
fn metered_boolean_and_offset_keep_pinned_output_and_analytic_hole_areas() {
    use clipper2_rust::{ClipType, EndType, FillRule, JoinType};
    let mut hole = integer_box(2, 2, 4, 4);
    hole.reverse();
    let subjects = vec![integer_box(0, 0, 20, 20), hole];
    let clips = vec![integer_box(10, -5, 20, 20)];
    for (operation, expected_area) in [
        (ClipType::Union, 634),
        (ClipType::Intersection, 150),
        (ClipType::Difference, 234),
    ] {
        let meter = execution_meter(1_000_000);
        let actual = clipper2_rust::boolean_op_64_budgeted(
            operation,
            FillRule::NonZero,
            &subjects,
            &clips,
            &meter,
        )
        .unwrap();
        assert_eq!(integer_twice_area(&actual), 2 * expected_area);
        assert_eq!(
            actual,
            clipper2_rust::boolean_op_64(operation, FillRule::NonZero, &subjects, &clips)
        );
        assert!(meter.consumed_work() > 0);
    }
    // Move the cavity clear of the contracting outer boundary for both signs.
    let mut hole = integer_box(6, 6, 4, 4);
    hole.reverse();
    let subjects = vec![integer_box(0, 0, 20, 20), hole];
    for (delta, expected_area) in [(1.0, 480), (-1.0, 288)] {
        let meter = execution_meter(1_000_000);
        let actual = clipper2_rust::inflate_paths_64_budgeted(
            &subjects,
            delta,
            JoinType::Miter,
            2.0,
            0.0,
            &meter,
        )
        .unwrap();
        assert_eq!(actual.len(), 2, "the cavity must remain present");
        assert_eq!(integer_twice_area(&actual), 2 * expected_area);
        assert_eq!(
            actual,
            clipper2_rust::inflate_paths_64(
                &subjects,
                delta,
                JoinType::Miter,
                EndType::Polygon,
                2.0,
                0.0
            )
        );
        assert!(meter.consumed_work() > 0);
    }
}

#[test]
fn metered_deadline_and_cancellation_are_errors_without_consuming_rejected_work() {
    use clipper2_rust::{ClipType, ExecutionError, ExecutionMeter, FillRule};
    use std::sync::{Arc, atomic::AtomicBool};
    use std::time::{Duration, Instant};
    let input = vec![integer_box(0, 0, 100, 100)];
    let expired = ExecutionMeter::new(
        1_000_000,
        Instant::now() - Duration::from_secs(1),
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(
        clipper2_rust::boolean_op_64_budgeted(
            ClipType::Union,
            FillRule::NonZero,
            &input,
            &vec![],
            &expired
        )
        .unwrap_err(),
        ExecutionError::Deadline
    );
    assert_eq!(expired.consumed_work(), 0);
    let cancelled = ExecutionMeter::new(
        1_000_000,
        Instant::now() + Duration::from_secs(30),
        Arc::new(AtomicBool::new(true)),
    );
    assert_eq!(
        clipper2_rust::boolean_op_64_budgeted(
            ClipType::Union,
            FillRule::NonZero,
            &input,
            &vec![],
            &cancelled
        )
        .unwrap_err(),
        ExecutionError::Cancelled
    );
    assert_eq!(cancelled.consumed_work(), 0);
}

#[test]
fn metered_dense_call_observes_cancellation_after_execution_starts() {
    use clipper2_rust::{ClipType, ExecutionError, ExecutionMeter, FillRule};
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::{Duration, Instant};
    let n = 128_i64;
    let vertical = (0..n)
        .map(|i| integer_box(i * 30, 0, 10, n * 30))
        .collect::<Vec<_>>();
    let horizontal = (0..n)
        .map(|i| integer_box(0, i * 30, n * 30, 10))
        .collect::<Vec<_>>();
    let cancelled = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(Barrier::new(2));
    let meter = ExecutionMeter::new(
        100_000_000,
        Instant::now() + Duration::from_secs(10),
        cancelled.clone(),
    );
    let observer = meter.clone();
    let ended = finished.clone();
    let started = ready.clone();
    let canceller = std::thread::spawn(move || {
        started.wait();
        while observer.consumed_work() < 10_000 && !ended.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        cancelled.store(true, Ordering::Release);
    });
    ready.wait();
    let result = clipper2_rust::boolean_op_64_budgeted(
        ClipType::Intersection,
        FillRule::NonZero,
        &vertical,
        &horizontal,
        &meter,
    );
    finished.store(true, Ordering::Release);
    canceller.join().unwrap();
    assert_eq!(result.unwrap_err(), ExecutionError::Cancelled);
    assert!(meter.consumed_work() >= 10_000);
    assert!(meter.consumed_work() < 100_000_000);
}

fn budget(memory_bytes: u64) -> WorkBudget {
    WorkBudget::new(&ResourceBudget {
        memory_bytes,
        wall_time_seconds: 60,
        max_candidates: 1,
        max_input_bytes: MIB,
    })
    .unwrap()
}

fn ring(points: &[[f64; 2]]) -> Ring {
    let q = Quantizer::new(&AccuracyPolicy::default()).unwrap();
    Ring {
        points: points.iter().map(|&p| q.point(p).unwrap()).collect(),
    }
}

fn rectangle(x: f64, y: f64, width: f64, height: f64) -> Ring {
    ring(&[
        [x, y],
        [x + width, y],
        [x + width, y + height],
        [x, y + height],
    ])
}

fn polygon(rings: Vec<Ring>) -> PolygonSet {
    PolygonSet::from_rings(rings, &AccuracyPolicy::default(), &mut budget(512 * MIB)).unwrap()
}

fn area(polygons: &PolygonSet) -> f64 {
    // Independent integer shoelace, rather than PolygonSet's reported area.
    let mut sum = 0_i128;
    for ring in polygons.rings() {
        for i in 0..ring.points.len() {
            let a = ring.points[i];
            let b = ring.points[(i + 1) % ring.points.len()];
            sum += i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y);
        }
    }
    sum as f64 * polygons.quantum_mm.powi(2) / 2.
}

fn assert_area(polygons: &PolygonSet, expected: f64, error: f64) {
    let actual = area(polygons);
    assert!(
        (actual - expected).abs() <= error,
        "independent area {actual}, expected {expected} +/- {error}"
    );
}

#[test]
fn five_square_ring_layers_keep_holes_and_exact_offset_areas() {
    let policy = AccuracyPolicy::default();
    let mut hole = rectangle(3., 3., 4., 4.);
    hole.points.reverse();
    let domain = polygon(vec![rectangle(0., 0., 10., 10.), hole]);
    let mut work = budget(512 * MIB);
    for _layer in 0..5 {
        let core = domain
            .offset(-0.4, OffsetJoin::Miter { limit: 2. }, &policy, &mut work)
            .unwrap();
        assert_eq!(core.output_components, 1);
        assert_eq!(core.output_holes, 1);
        assert!(core.filled_input_holes.is_empty());
        assert_area(&core.polygons, 9.2_f64.powi(2) - 4.8_f64.powi(2), 1e-8);
        let boundary = domain
            .boolean(&core.polygons, BooleanOp::Difference, &policy, &mut work)
            .unwrap();
        assert_eq!(boundary.output_components, 2);
        assert_eq!(boundary.output_holes, 2);
        assert_area(&boundary.polygons, 22.4, 1e-8);
        let restored = boundary
            .polygons
            .boolean(&core.polygons, BooleanOp::Union, &policy, &mut work)
            .unwrap();
        assert_eq!(restored.output_components, 1);
        assert_eq!(restored.output_holes, 1);
        assert_eq!(restored.polygons.regions, domain.regions);
    }
}

#[test]
fn detailed_nested_curves_keep_every_hole_vertex_and_the_analytic_area() {
    let sides = 1536;
    let circle = |radius: f64| {
        ring(
            &(0..sides)
                .map(|i| {
                    let angle = 2. * PI * i as f64 / sides as f64;
                    [radius * angle.cos(), radius * angle.sin()]
                })
                .collect::<Vec<_>>(),
        )
    };
    let outer = polygon(vec![circle(10.)]);
    let inner = polygon(vec![circle(5.)]);
    // Both boundaries have 1536 edges; only local adjacent edge boxes meet.
    let result = outer
        .boolean(
            &inner,
            BooleanOp::Difference,
            &AccuracyPolicy::default(),
            &mut budget(512 * MIB),
        )
        .unwrap();
    let expected = sides as f64 / 2. * (100. - 25.) * (2. * PI / sides as f64).sin();
    // Quantizing vertices moves each by <=q/sqrt(2); perimeter*movement plus
    // the quadratic term bounds area drift, independently of backend output.
    let movement = AccuracyPolicy::default().quantum_mm / 2_f64.sqrt();
    let error = 2. * PI * 15. * movement + 2. * PI * movement.powi(2);
    assert_area(&result.polygons, expected, error);
    assert_eq!(result.output_components, 1);
    assert_eq!(result.output_holes, 1);
    assert!(result.vanished_input_components.is_empty());
    assert_eq!(result.polygons.regions[0].outer, outer.regions[0].outer);
    assert_eq!(result.polygons.regions[0].holes[0].points.len(), sides);
}

#[test]
fn dense_crossings_produce_every_cell() {
    let policy = AccuracyPolicy::default();
    let count = 12;
    let extent = 2. * count as f64;
    let vertical = polygon(
        (0..count)
            .map(|i| rectangle(2. * i as f64, -1., 1., extent + 2.))
            .collect(),
    );
    let horizontal = polygon(
        (0..count)
            .map(|i| rectangle(-1., 2. * i as f64, extent + 2., 1.))
            .collect(),
    );
    let result = vertical
        .boolean(
            &horizontal,
            BooleanOp::Intersection,
            &policy,
            &mut budget(512 * MIB),
        )
        .unwrap();
    assert_eq!(result.output_components, count * count);
    assert_eq!(result.output_holes, 0);
    assert_area(&result.polygons, (count * count) as f64, 1e-9);
    assert_eq!(
        result.split_input_components,
        (0..count).collect::<Vec<_>>()
    );
    let q = Quantizer::new(&policy).unwrap();
    for row in 0..count {
        for col in 0..count {
            assert!(
                result.polygons.contains_point(
                    q.point([2. * col as f64 + 0.5, 2. * row as f64 + 0.5])
                        .unwrap()
                )
            );
            assert!(
                !result.polygons.contains_point(
                    q.point([2. * col as f64 + 1.5, 2. * row as f64 + 0.5])
                        .unwrap()
                )
            );
        }
    }
}

#[test]
fn separated_offsets_merge_in_the_cleanup_union_for_either_miter_limit() {
    let policy = AccuracyPolicy::default();
    let separated = polygon(
        (0..16)
            .map(|i| rectangle(3. * i as f64, 0., 1., 1.))
            .collect(),
    );
    // Original rings are separate; their 20 mm offsets all overlap, so the
    // offset's internal cleanup union must merge them into one region.
    for join in [
        OffsetJoin::Miter { limit: 2. },
        OffsetJoin::Miter { limit: 100. },
    ] {
        // Staged cleanup uses actual generated edges for either miter limit.
        let result = separated
            .offset(20., join, &policy, &mut budget(8 * MIB))
            .unwrap();
        assert_eq!(result.output_components, 1);
        assert_eq!(result.output_holes, 0);
        assert!(result.vanished_input_components.is_empty());
        assert_area(&result.polygons, 86. * 41., 1e-8);
        assert_eq!(
            result.polygons.regions[0].outer,
            rectangle(-20., -20., 86., 41.)
        );
    }
}

#[test]
fn rotated_right_angle_joins_keep_miter_square_and_cavity_geometry() {
    let policy = AccuracyPolicy::default();
    let mut work = budget(128 * MIB);
    for angle in [0_f64, 0.371, 1.16] {
        let rotated_square = |half_side: f64| {
            ring(&[[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]].map(|[x, y]| {
                [
                    half_side * (x * angle.cos() - y * angle.sin()),
                    half_side * (x * angle.sin() + y * angle.cos()),
                ]
            }))
        };
        let mut hole = rotated_square(2.);
        hole.points.reverse();
        let domain = polygon(vec![rotated_square(5.), hole]);
        for delta in [-0.25_f64, 0.25] {
            for join in [OffsetJoin::Miter { limit: 2. }, OffsetJoin::Square] {
                let result = domain.offset(delta, join, &policy, &mut work).unwrap();
                let mut expected = (10. + 2. * delta).powi(2) - (4. - 2. * delta).powi(2);
                if matches!(join, OffsetJoin::Square) {
                    // A square join clips four right triangles from an expanded
                    // square. Each triangle's leg is (2-sqrt(2))*|delta|. For
                    // negative delta this clips the expanded *hole* instead.
                    let clipped = 2. * ((2. - 2_f64.sqrt()) * delta).powi(2);
                    expected -= delta.signum() * clipped;
                }
                let movement = policy.quantum_mm / 2_f64.sqrt() + 2. * policy.quantum_mm;
                let area_bound = 2. * (4. * 10.5 + 4. * 4.5) * movement;
                assert_area(&result.polygons, expected, area_bound);
                assert_eq!(result.output_components, 1);
                assert_eq!(result.output_holes, 1);
                assert!(result.vanished_input_components.is_empty());
                assert!(result.filled_input_holes.is_empty());
                assert!(!result.polygons.contains_point(Point { x: 0, y: 0 }));
            }
        }
    }
}

#[cfg(threedp_private_regressions)]
include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/planar_polygon_geometry-regressions.rs"));

#[test]
fn cancellation_still_refuses() {
    let policy = AccuracyPolicy::default();
    let square = polygon(vec![rectangle(0., 0., 10., 10.)]);
    let mut cancelled = budget(512 * MIB);
    cancelled.cancel();
    assert_eq!(
        square
            .offset(0.1, OffsetJoin::Square, &policy, &mut cancelled)
            .unwrap_err()
            .code,
        "cancelled"
    );
}
