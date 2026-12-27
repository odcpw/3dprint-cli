//! Independent cancellation/exhaustion checks for the local polygon meter patch.
use clipper2_rust::{
    ClipType, ExecutionError, ExecutionMeter, FillRule, JoinType, Paths64, Point64,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
fn rectangle(x: i64, y: i64, width: i64, height: i64) -> Vec<Point64> {
    [
        (x, y),
        (x + width, y),
        (x + width, y + height),
        (x, y + height),
    ]
    .map(|(x, y)| Point64::new(x, y))
    .to_vec()
}
fn meter(work: u64) -> ExecutionMeter {
    ExecutionMeter::new(
        work,
        Instant::now() + Duration::from_secs(10),
        Arc::new(AtomicBool::new(false)),
    )
}
fn subjects() -> Paths64 {
    // Dense crosshatch gives scanline crossings, horizontal joins, output holes
    // and cleanup, rather than testing only entry checks or a disjoint rectangle.
    (0..8)
        .map(|i| rectangle(i * 30, 0, 10, 240))
        .chain((0..8).map(|i| rectangle(0, i * 30, 240, 10)))
        .collect()
}
#[test]
fn successful_budgeted_operations_preserve_existing_integer_outputs() {
    let subject = subjects();
    let clips = vec![rectangle(5, 5, 185, 185), rectangle(210, -10, 15, 280)];
    for kind in [
        ClipType::Union,
        ClipType::Intersection,
        ClipType::Difference,
        ClipType::Xor,
    ] {
        let expected = clipper2_rust::boolean_op_64(kind, FillRule::NonZero, &subject, &clips);
        let m = meter(100_000_000);
        let actual =
            clipper2_rust::boolean_op_64_budgeted(kind, FillRule::NonZero, &subject, &clips, &m)
                .unwrap();
        assert_eq!(actual, expected);
        assert!(m.consumed_work() > 100);
    }
    for delta in [-3., 0., 7.] {
        for join in [JoinType::Miter, JoinType::Square] {
            let expected = clipper2_rust::inflate_paths_64(
                &subject,
                delta,
                join,
                clipper2_rust::EndType::Polygon,
                2.,
                0.,
            );
            let m = meter(100_000_000);
            let actual =
                clipper2_rust::inflate_paths_64_budgeted(&subject, delta, join, 2., 0., &m)
                    .unwrap();
            assert_eq!(actual, expected);
        }
    }
}
#[test]
fn exhaustion_at_internal_cutpoints_never_panics_or_returns_partial_geometry() {
    let subject = subjects();
    for mode in 0..3 {
        let run = |m: &ExecutionMeter| {
            if mode == 1 {
                clipper2_rust::inflate_paths_64_budgeted(&subject, 7., JoinType::Miter, 2., 0., m)
            } else if mode == 2 {
                let raw = clipper2_rust::generate_raw_offset_budgeted(
                    &subject,
                    7.,
                    JoinType::Miter,
                    2.,
                    0.,
                    m,
                )?;
                clipper2_rust::finish_raw_offset_budgeted(raw, m)
            } else {
                clipper2_rust::boolean_op_64_budgeted(
                    ClipType::Union,
                    FillRule::NonZero,
                    &subject,
                    &vec![],
                    m,
                )
            }
        };
        let complete = meter(100_000_000);
        let expected = run(&complete).unwrap();
        let required = complete.consumed_work();
        let mut cuts: Vec<u64> = (0..required.min(2048)).collect();
        cuts.extend((0..required).step_by(137));
        cuts.extend([required.saturating_sub(1), required]);
        cuts.sort_unstable();
        cuts.dedup();
        for limit in cuts {
            let m = meter(limit);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&m)));
            assert!(
                outcome.is_ok(),
                "backend panic with operation_mode={mode}, work={limit}/{required}"
            );
            let result = outcome.unwrap();
            if limit < required {
                assert_eq!(
                    result.unwrap_err(),
                    ExecutionError::WorkLimit,
                    "operation_mode={mode}, work={limit}"
                );
            } else {
                assert_eq!(result.unwrap(), expected);
            }
            assert!(m.consumed_work() <= limit);
        }
    }
}
#[test]
fn cancellation_deadline_and_failed_meter_reuse_are_explicit() {
    let subject = subjects();
    let signal = Arc::new(AtomicBool::new(true));
    let m = ExecutionMeter::new(
        1000,
        Instant::now() + Duration::from_secs(10),
        signal.clone(),
    );
    let run = |m: &ExecutionMeter| {
        clipper2_rust::boolean_op_64_budgeted(
            ClipType::Union,
            FillRule::NonZero,
            &subject,
            &vec![],
            m,
        )
    };
    assert_eq!(run(&m).unwrap_err(), ExecutionError::Cancelled);
    signal.store(false, Ordering::Relaxed);
    assert_eq!(
        run(&m).unwrap_err(),
        ExecutionError::Cancelled,
        "a failed meter cannot be reset implicitly"
    );
    let expired = ExecutionMeter::new(1000, Instant::now() - Duration::from_secs(1), signal);
    assert_eq!(run(&expired).unwrap_err(), ExecutionError::Deadline);
    assert_eq!(expired.consumed_work(), 0);
    let tiny = meter(100);
    assert_eq!(run(&tiny).unwrap_err(), ExecutionError::WorkLimit);
    let consumed = tiny.consumed_work();
    assert!(consumed > 0 && consumed <= 100);
    assert_eq!(run(&tiny).unwrap_err(), ExecutionError::WorkLimit);
    assert_eq!(tiny.consumed_work(), consumed);
}

#[test]
fn staged_offsets_keep_holes_reversal_collapse_and_zero_delta_reference_semantics() {
    let mut hole = rectangle(30, 30, 40, 40);
    hole.reverse();
    let holed = vec![rectangle(0, 0, 100, 100), hole];
    let mut reversed = holed.clone();
    for path in &mut reversed {
        path.reverse();
    }
    let thin = vec![rectangle(0, 0, 4, 100)];
    for paths in [holed, reversed, thin, Vec::new()] {
        for delta in [-1000., -7., -0.1, 0., 0.1, 7.] {
            for join in [JoinType::Miter, JoinType::Square] {
                let expected = clipper2_rust::inflate_paths_64(
                    &paths,
                    delta,
                    join,
                    clipper2_rust::EndType::Polygon,
                    2.,
                    0.,
                );
                let m = meter(100_000_000);
                let raw =
                    clipper2_rust::generate_raw_offset_budgeted(&paths, delta, join, 2., 0., &m)
                        .unwrap();
                assert!(
                    raw.paths.iter().map(Vec::len).sum::<usize>()
                        <= 3 * paths.iter().map(Vec::len).sum::<usize>()
                );
                if delta == 0. {
                    assert!(raw.cleanup.is_none());
                }
                let actual = clipper2_rust::finish_raw_offset_budgeted(raw, &m).unwrap();
                assert_eq!(actual, expected, "delta={delta}, join={join:?}");
            }
        }
    }
}
