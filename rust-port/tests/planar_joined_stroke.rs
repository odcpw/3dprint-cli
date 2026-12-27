//! Software geometry checks for bounded nominal round strokes. These certify
//! neither physical material delivery nor source/whole-print qualification.
use clipper2_rust::{
    EndType, ExecutionError, ExecutionMeter, FillRule, JoinType, Path64, Paths64, Point64,
};
use std::f64::consts::PI;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::{Duration, Instant};
use threedp_rs::manufacturing::ResourceBudget;
use threedp_rs::planar::{AccuracyPolicy, PolygonSet, WorkBudget};

fn path(points: &[(i64, i64)]) -> Path64 {
    points.iter().map(|&(x, y)| Point64::new(x, y)).collect()
}
fn rectangle(x: i64, y: i64, w: i64, h: i64) -> Path64 {
    path(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)])
}
fn concave() -> Path64 {
    path(&[
        (0, 0),
        (8000, 0),
        (8000, 3000),
        (3000, 3000),
        (3000, 8000),
        (0, 8000),
    ])
}
fn policy() -> AccuracyPolicy {
    AccuracyPolicy {
        quantum_mm: 0.001,
        max_coordinate_ticks: 1_000_000,
        max_boundary_error_mm: 0.01,
    }
}
fn resources(bytes: u64) -> ResourceBudget {
    ResourceBudget {
        memory_bytes: bytes,
        max_input_bytes: bytes,
        wall_time_seconds: 30,
        max_candidates: 16,
    }
}
fn budget() -> WorkBudget {
    WorkBudget::new(&resources(32 * 1024 * 1024)).unwrap()
}
fn meter(work: u64) -> ExecutionMeter {
    ExecutionMeter::new(
        work,
        Instant::now() + Duration::from_secs(30),
        Arc::new(AtomicBool::new(false)),
    )
}
fn twice_area(p: &Path64) -> i128 {
    (0..p.len())
        .map(|i| {
            let (a, b) = (p[i], p[(i + 1) % p.len()]);
            i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y)
        })
        .sum()
}
fn area_mm2(paths: &Paths64) -> f64 {
    paths.iter().map(twice_area).sum::<i128>() as f64 * 0.5e-6
}
// Independent winding at integral points, with no call into the polygon engine.
fn contains(paths: &Paths64, p: (i64, i64)) -> bool {
    let mut winding = 0;
    for ring in paths {
        for i in 0..ring.len() {
            let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
            let cross = i128::from(b.x - a.x) * i128::from(p.1 - a.y)
                - i128::from(p.0 - a.x) * i128::from(b.y - a.y);
            if a.y <= p.1 && b.y > p.1 && cross > 0 {
                winding += 1;
            }
            if a.y > p.1 && b.y <= p.1 && cross < 0 {
                winding -= 1;
            }
        }
    }
    winding != 0
}
fn distance_to_segments(p: (f64, f64), lines: &Paths64) -> f64 {
    lines
        .iter()
        .flat_map(|ring| (0..ring.len()).map(move |i| (ring[i], ring[(i + 1) % ring.len()])))
        .map(|(a, b)| {
            let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
            let t = (((p.0 - a.x as f64) * dx + (p.1 - a.y as f64) * dy) / (dx * dx + dy * dy))
                .clamp(0., 1.);
            (p.0 - (a.x as f64 + t * dx)).hypot(p.1 - (a.y as f64 + t * dy))
        })
        .fold(f64::INFINITY, f64::min)
}
fn assert_round_band(
    lines: &Paths64,
    expected_area: f64,
    perimeter_mm: f64,
    corners: usize,
) -> Paths64 {
    let (output, bound) =
        PolygonSet::stroke_joined_round_paths(lines, 500, 2., &policy(), &mut budget())
            .unwrap()
            .expect("resolved round stroke must have a certified positive path");
    assert!(bound > 0. && bound <= 0.002 + 0.001 / 2f64.sqrt() + 0.002);
    // A boundary displacement e changes area by at most perimeter*e plus
    // disk terms. 2P+2*pi*r per corner bounds both ideal band boundaries.
    let area_bound = (2. * perimeter_mm + corners as f64 * 2. * PI * 0.5) * bound
        + corners as f64 * PI * bound * bound;
    assert!(
        (area_mm2(&output) - expected_area).abs() <= area_bound,
        "area={} expected={expected_area} certified area bound={area_bound}",
        area_mm2(&output)
    );
    for ring in &output {
        for i in 0..ring.len() {
            let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
            for t in [0., 0.25, 0.5, 0.75] {
                let p = (
                    a.x as f64 + t * (b.x - a.x) as f64,
                    a.y as f64 + t * (b.y - a.y) as f64,
                );
                let d = distance_to_segments(p, lines) * 0.001;
                assert!(
                    (d - 0.5).abs() <= bound,
                    "boundary point={p:?} distance={d} bound={bound}"
                );
            }
        }
    }
    output
}

#[test]
fn rectangle_and_rotated_rectangle_keep_analytic_band_and_cavity() {
    // Outer rounded rectangle minus the square-corner inner rectangle:
    // (wh+rP+pi*r²) - (wh-rP+4r²) = 2rP+(pi-4)r².
    let expected = 36. + (PI - 4.) * 0.25;
    let axis = assert_round_band(&vec![rectangle(0, 0, 10000, 8000)], expected, 36., 4);
    assert_eq!(axis.iter().filter(|p| twice_area(p) > 0).count(), 1);
    assert_eq!(axis.iter().filter(|p| twice_area(p) < 0).count(), 1);
    assert!(contains(&axis, (250, 4000)));
    assert!(!contains(&axis, (5000, 4000)));
    assert!(!contains(&axis, (-600, 4000)));
    let mut reversed = rectangle(0, 0, 10000, 8000);
    reversed.reverse();
    assert_round_band(&vec![reversed], expected, 36., 4);
    // Exact 3-4-5 rotation preserves lengths: sides remain 10mm and 8mm.
    assert_round_band(
        &vec![path(&[(0, 0), (8000, 6000), (3200, 12400), (-4800, 6400)])],
        expected,
        36.,
        4,
    );
}

#[test]
fn concavity_and_nested_centerlines_keep_holes_and_winding() {
    // Six right-angle corners, each losing (1-pi/4)*r² from 2rP.
    let output = assert_round_band(&vec![concave()], 32. + (1.5 * PI - 6.) * 0.25, 32., 6);
    assert!(
        contains(&output, (3250, 3250)),
        "round reflex corner belongs to the band"
    );
    assert!(!contains(&output, (4000, 4000)), "the notch remains empty");
    assert!(
        !contains(&output, (1500, 1500)),
        "the interior cavity remains empty"
    );
    let mut inner = rectangle(6000, 6000, 8000, 8000);
    inner.reverse();
    let lines = vec![rectangle(0, 0, 20000, 20000), inner];
    let output = assert_round_band(&lines, 112. + 2. * (PI - 4.) * 0.25, 112., 8);
    assert_eq!(output.iter().filter(|p| twice_area(p) > 0).count(), 2);
    assert_eq!(output.iter().filter(|p| twice_area(p) < 0).count(), 2);
    for (point, filled) in [
        ((250, 10000), true),
        ((3000, 10000), false),
        ((6250, 10000), true),
        ((10000, 10000), false),
    ] {
        assert_eq!(contains(&output, point), filled, "probe={point:?}");
    }
}

#[test]
fn staged_joined_matches_pinned_round_joined_for_both_windings_and_interactions() {
    let mut nested = rectangle(2000, 2000, 2000, 2000);
    nested.reverse();
    for input in [
        vec![rectangle(0, 0, 10000, 8000)],
        vec![concave()],
        vec![rectangle(0, 0, 8000, 8000), nested],
        vec![rectangle(0, 0, 2000, 2000), rectangle(1800, 0, 2000, 2000)],
        vec![],
    ] {
        for reversed in [false, true] {
            let mut lines = input.clone();
            if reversed {
                for p in &mut lines {
                    p.reverse();
                }
            }
            for radius in [100., 500., 5000.] {
                let m = meter(10_000_000);
                let raw = clipper2_rust::generate_raw_joined_round_offset_budgeted(
                    &lines, radius, 2., &m,
                )
                .unwrap();
                if !raw.paths.is_empty() {
                    let options = raw
                        .cleanup
                        .expect("Joined output requires its original cleanup");
                    assert_eq!(options.fill_rule, FillRule::Positive);
                    assert!(!options.reverse_solution);
                    assert!(!options.preserve_collinear);
                }
                let output = clipper2_rust::finish_raw_offset_budgeted(raw, &m).unwrap();
                assert_eq!(
                    output,
                    clipper2_rust::inflate_paths_64(
                        &lines,
                        radius,
                        JoinType::Round,
                        EndType::Joined,
                        2.,
                        2.
                    ),
                    "radius={radius}, reversed={reversed}"
                );
            }
        }
    }
}

#[test]
fn reversal_and_cap_are_numerical_fallbacks_but_bad_inputs_are_errors() {
    let almost_reversed = vec![path(&[(0, 0), (10000, 0), (1, 1), (0, 8000)])];
    for reversed in [false, true] {
        let mut lines = almost_reversed.clone();
        if reversed {
            lines[0].reverse();
        }
        assert!(
            PolygonSet::stroke_joined_round_paths(&lines, 500, 2., &policy(), &mut budget())
                .unwrap()
                .is_none()
        );
    }
    let square = vec![rectangle(0, 0, 10000, 8000)];
    // Radius*pi cap gives a 2-radian step for radius=1: it cannot meet .01 tick.
    assert!(
        PolygonSet::stroke_joined_round_paths(&square, 1, 0.01, &policy(), &mut budget())
            .unwrap()
            .is_none()
    );
    assert!(
        PolygonSet::stroke_joined_round_paths(&square, 500, 1e-13, &policy(), &mut budget())
            .unwrap()
            .is_none()
    );
    let mut tight = policy();
    tight.max_boundary_error_mm = 0.001;
    assert!(
        PolygonSet::stroke_joined_round_paths(&square, 500, 2., &tight, &mut budget())
            .unwrap()
            .is_none()
    );
    for (r, tolerance) in [
        (0, 2.),
        (-1, 2.),
        (500, 0.),
        (500, f64::NAN),
        (500, f64::INFINITY),
    ] {
        assert_eq!(
            PolygonSet::stroke_joined_round_paths(&square, r, tolerance, &policy(), &mut budget())
                .unwrap_err()
                .code,
            "stroke_input"
        );
    }
    for bad in [
        path(&[(0, 0), (1, 0)]),
        path(&[(0, 0), (1, 0), (1, 0)]),
        path(&[(0, 0), (1, 0), (1, 1), (0, 0)]),
    ] {
        assert_eq!(
            PolygonSet::stroke_joined_round_paths(&vec![bad], 500, 2., &policy(), &mut budget())
                .unwrap_err()
                .code,
            "stroke_input"
        );
    }
    let mut lines = almost_reversed;
    lines.push(rectangle(1_000_001, 0, 10, 10));
    assert_eq!(
        PolygonSet::stroke_joined_round_paths(&lines, 500, 2., &policy(), &mut budget())
            .unwrap_err()
            .code,
        "coordinate_range",
        "an earlier unsupported join cannot mask a later invalid input"
    );
    let (empty, error) =
        PolygonSet::stroke_joined_round_paths(&vec![], 500, 2., &policy(), &mut budget())
            .unwrap()
            .unwrap();
    assert!(empty.is_empty());
    assert_eq!(error, 0.);
}

#[test]
fn cancellation_never_becomes_fallback_or_partial_output() {
    let square = vec![rectangle(0, 0, 10000, 8000)];
    let mut cancelled = budget();
    cancelled.cancel();
    assert_eq!(
        PolygonSet::stroke_joined_round_paths(&square, 1, 0.01, &policy(), &mut cancelled)
            .unwrap_err()
            .code,
        "cancelled"
    );
    let run = |m: &ExecutionMeter| {
        let raw = clipper2_rust::generate_raw_joined_round_offset_budgeted(&square, 500., 2., m)?;
        clipper2_rust::finish_raw_offset_budgeted(raw, m)
    };
    let complete = meter(1_000_000);
    let expected = run(&complete).unwrap();
    let required = complete.consumed_work();
    assert!(required > 100);
    // Include the normals/Joined transition and cleanup. catch_unwind detects
    // an early meter return incorrectly reaching an unchecked normals index.
    for limit in (0..128).chain([required / 2, required - 1]) {
        let m = meter(limit);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&m)))
            .expect("meter exhaustion must not panic");
        assert_eq!(
            result.unwrap_err(),
            ExecutionError::WorkLimit,
            "limit={limit}"
        );
        assert!(m.consumed_work() <= limit);
    }
    let m = ExecutionMeter::new(
        1_000_000,
        Instant::now() - Duration::from_secs(1),
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(run(&m).unwrap_err(), ExecutionError::Deadline);
    let m = ExecutionMeter::new(
        1_000_000,
        Instant::now() + Duration::from_secs(30),
        Arc::new(AtomicBool::new(true)),
    );
    assert_eq!(run(&m).unwrap_err(), ExecutionError::Cancelled);
    assert_eq!(
        expected,
        run(&meter(1_000_000)).unwrap(),
        "failed calls do not contaminate a fresh execution"
    );
}

#[test]
fn repeated_strokes_release_scratch_while_retaining_all_results() {
    let square = vec![rectangle(0, 0, 10000, 8000)];
    let mut b = WorkBudget::new(&resources(8 * 1024 * 1024)).unwrap();
    let mut retained = Vec::new();
    for _ in 0..64 {
        retained.push(
            PolygonSet::stroke_joined_round_paths(&square, 500, 2., &policy(), &mut b)
                .unwrap()
                .unwrap(),
        );
    }
    for output in &retained {
        assert_eq!(output, &retained[0]);
        assert!(contains(&output.0, (250, 4000)));
        assert!(!contains(&output.0, (5000, 4000)));
    }
    assert_eq!(retained.len(), 64);
}

#[test]
fn open_round_staging_keeps_exact_pinned_caps_and_does_not_close_chains() {
    let chains = [
        path(&[(0, 0), (10000, 0)]),
        path(&[(0, 0), (6000, 8000)]),
        path(&[(0, 0), (10000, 0), (10000, 8000)]),
        path(&[(0, 0), (8000, 0), (8000, 3000), (3000, 3000), (3000, 8000)]),
        path(&[(0, 0), (10000, 0), (10000, 8000), (0, 8000), (0, 0)]),
    ];
    for chain in chains {
        for reversed in [false, true] {
            let mut input = vec![chain.clone()];
            if reversed {
                input[0].reverse();
            }
            let before = input.clone();
            let m = meter(1_000_000);
            let raw = clipper2_rust::generate_raw_open_round_offset_budgeted(&input, 500., 2., &m)
                .unwrap();
            assert_eq!(raw.cleanup.unwrap().fill_rule, FillRule::Positive);
            let output = clipper2_rust::finish_raw_offset_budgeted(raw, &m).unwrap();
            assert_eq!(
                output,
                clipper2_rust::inflate_paths_64(
                    &input,
                    500.,
                    JoinType::Round,
                    EndType::Round,
                    2.,
                    2.
                )
            );
            assert_eq!(input, before);
            if chain.len() == 3 {
                assert!(
                    !contains(&output, (5000, 4000)),
                    "no artificial endpoint-to-start chord"
                );
            }
            if chain.len() == 2 {
                let length = ((chain[1].x - chain[0].x) as f64)
                    .hypot((chain[1].y - chain[0].y) as f64)
                    * 0.001;
                let exact_capsule_area = length + PI * 0.25;
                let error = 0.002 + 0.001 / 2f64.sqrt() + 0.002;
                assert!(
                    (area_mm2(&output) - exact_capsule_area).abs()
                        <= (2. * length + PI) * error + PI * error * error
                );
            }
        }
    }
}

#[test]
fn open_round_exhaustion_and_cap_stops_return_typed_errors_without_partial_output() {
    for input in [vec![path(&[(0, 0), (10000, 0)])], vec![concave()]] {
        let run = |m: &ExecutionMeter| {
            let raw = clipper2_rust::generate_raw_open_round_offset_budgeted(&input, 500., 2., m)?;
            clipper2_rust::finish_raw_offset_budgeted(raw, m)
        };
        let full = meter(1_000_000);
        let expected = run(&full).unwrap();
        let required = full.consumed_work();
        for limit in (0..128).chain([required / 2, required - 1]) {
            let m = meter(limit);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&m)))
                .expect("open cap interruption must not panic");
            assert_eq!(
                result.unwrap_err(),
                ExecutionError::WorkLimit,
                "limit={limit}"
            );
            assert!(m.consumed_work() <= limit);
        }
        for (cancelled, deadline, expected_failure) in [
            (
                true,
                Instant::now() + Duration::from_secs(30),
                ExecutionError::Cancelled,
            ),
            (
                false,
                Instant::now() - Duration::from_secs(1),
                ExecutionError::Deadline,
            ),
        ] {
            let m = ExecutionMeter::new(1_000_000, deadline, Arc::new(AtomicBool::new(cancelled)));
            assert_eq!(run(&m).unwrap_err(), expected_failure);
        }
        assert_eq!(run(&meter(1_000_000)).unwrap(), expected);
    }
}

#[test]
fn dense_circle_keeps_full_closed_band_with_fixed_128_mib() {
    let accuracy = AccuracyPolicy::default();
    let n = 2048;
    let input: Paths64 = vec![
        (0..n)
            .map(|i| {
                let a = std::f64::consts::TAU * i as f64 / n as f64;
                Point64::new(
                    (1_000_000. * a.cos()).round_ties_even() as i64,
                    (1_000_000. * a.sin()).round_ties_even() as i64,
                )
            })
            .collect(),
    ];
    let before = input.clone();
    let (output, error) = PolygonSet::stroke_joined_round_paths(
        &input,
        21000,
        100.,
        &accuracy,
        &mut WorkBudget::new(&resources(128 * 1024 * 1024)).unwrap(),
    )
    .unwrap()
    .expect("the complete dense ring has a bounded construction");
    assert_eq!(
        input, before,
        "all centerline vertices/segment identity remain untouched"
    );
    assert_eq!(output.iter().filter(|p| twice_area(p) > 0).count(), 1);
    assert_eq!(output.iter().filter(|p| twice_area(p) < 0).count(), 1);
    let bound = error + 10. * (1. - (PI / n as f64).cos()) + accuracy.quantum_mm / 2f64.sqrt();
    assert!(bound < 0.005);
    for ring in &output {
        let radius = if twice_area(ring) > 0 { 10.21 } else { 9.79 };
        for p in ring {
            let actual = (p.x as f64).hypot(p.y as f64) * accuracy.quantum_mm;
            assert!(
                (actual - radius).abs() <= bound,
                "radius={actual}, expected={radius}, bound={bound}"
            );
        }
    }
    assert!(
        !contains(&output, (0, 0)),
        "no chain closing chord fills the aperture"
    );
    for i in 0..1024 {
        let a = std::f64::consts::TAU * i as f64 / 1024.;
        let at = |radius: f64| {
            (
                (radius * a.cos() / accuracy.quantum_mm).round_ties_even() as i64,
                (radius * a.sin() / accuracy.quantum_mm).round_ties_even() as i64,
            )
        };
        assert!(contains(&output, at(10.)));
        assert!(!contains(&output, at(9.79 - 2. * bound)));
        assert!(!contains(&output, at(10.21 + 2. * bound)));
    }
    let area =
        output.iter().map(twice_area).sum::<i128>() as f64 * 0.5 * accuracy.quantum_mm.powi(2);
    let exact_area = 4. * PI * 10. * 0.21;
    let area_bound = 4. * PI * 10. * bound + 2. * PI * bound.powi(2);
    assert!(
        (area - exact_area).abs() <= area_bound,
        "area={area}, expected={exact_area}, bound={area_bound}"
    );
}
