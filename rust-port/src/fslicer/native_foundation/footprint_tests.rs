use super::*;

fn resources() -> m::ResourceBudget {
    m::ResourceBudget {
        memory_bytes: 16 * 1024 * 1024,
        wall_time_seconds: 30,
        max_input_bytes: 1024,
        max_candidates: 1,
    }
}
fn work() -> p::WorkBudget {
    p::WorkBudget::new(&resources()).unwrap()
}
fn left_wall() -> Capsule<'static> {
    Capsule {
        a: [112.21, 102.21],
        z: [112.21, 105.79],
        radius: 0.21,
        path: "wall:designed_pins:35:0:0",
        span: 3,
    }
}
fn tangent() -> Capsule<'static> {
    Capsule {
        a: [112.2, 103.],
        z: [112.2, 105.],
        radius: 0.2,
        path: "actual-short-contact",
        span: 0,
    }
}

#[test]
fn actual_axis_body_covers_retained_boundary_cells_and_complete_tangent_capsule() {
    let wall = left_wall();
    let body = axis_body_rectangle(wall).unwrap();
    // Two wave78 located boundary witnesses beside this actual rooted wall.
    // These explicit enclosing cells need no required-boundary sample shortcut.
    for y in [102.27998638797033, 105.71600638797034] {
        assert!(rectangle_contains_cell(
            body,
            [112., y - 0.000004],
            [112.000008, y + 0.000004]
        ));
    }
    let required = tangent();
    assert!(rectangle_contains_cell(
        body,
        capsule_search_bounds(required).unwrap()[0],
        capsule_search_bounds(required).unwrap()[1]
    ));
    let transpose = |c: Capsule<'static>| Capsule {
        a: [c.a[1], c.a[0]],
        z: [c.z[1], c.z[0]],
        ..c
    };
    for (required, support) in [
        (required, wall),
        (
            required,
            Capsule {
                a: wall.z,
                z: wall.a,
                ..wall
            },
        ),
        (transpose(required), transpose(wall)),
    ] {
        let proof = coverage(
            &[required],
            &[support],
            &p::AccuracyPolicy::default(),
            &mut work(),
        )
        .unwrap();
        assert_eq!(proof.status, CoverageStatus::Covered);
        assert_eq!(proof.cells_checked, 1);
        assert_eq!(proof.supporting_paths, vec![wall.path]);
    }
}

#[test]
fn inward_and_outward_binary_limits_never_waive_missing_material() {
    let required = tangent();
    let wall = left_wall();
    // Moving this actual wall by one ULP can put its inward rectangle after
    // the required outward enclosure. Do not convert that gap into equality.
    let shifted = Capsule {
        a: [wall.a[0].next_up(), wall.a[1]],
        z: [wall.z[0].next_up(), wall.z[1]],
        ..wall
    };
    let [lo, hi] = capsule_search_bounds(required).unwrap();
    assert!(!rectangle_contains_cell(
        axis_body_rectangle(shifted).unwrap(),
        lo,
        hi
    ));
    let proof = coverage(
        &[required],
        &[shifted],
        &p::AccuracyPolicy::default(),
        &mut work(),
    )
    .unwrap();
    assert_ne!(proof.status, CoverageStatus::Covered);
    for supports in [
        vec![],
        vec![Capsule {
            a: [112.23, 102.21],
            z: [112.23, 105.79],
            ..wall
        }],
        vec![Capsule {
            a: [112.21, 103.2],
            z: [112.21, 104.8],
            ..wall
        }],
    ] {
        let proof = coverage(
            &[required],
            &supports,
            &p::AccuracyPolicy::default(),
            &mut work(),
        )
        .unwrap();
        assert_ne!(proof.status, CoverageStatus::Covered);
    }
    assert!(
        axis_body_rectangle(Capsule {
            z: [112.22, 105.79],
            ..wall
        })
        .is_none()
    );
    assert!(axis_body_rectangle(Capsule { z: wall.a, ..wall }).is_none());
    assert!(
        axis_body_rectangle(Capsule {
            radius: f64::NAN,
            ..wall
        })
        .is_none()
    );
    assert!(
        capsule_search_bounds(Capsule {
            radius: f64::INFINITY,
            ..required
        })
        .is_err()
    );
}

#[test]
fn retained_inner_contact_still_needs_actual_rooted_contour_and_honours_cancellation() {
    // Exact wave78 first inner fragment and the FIVE actual ROOTED tip spans.
    // The unrooted inner contour is intentionally absent, as in production.
    let required = Capsule {
        a: [112.2233390734641, 102.28198],
        z: [113.7766609265359, 102.28198],
        radius: 0.4466781469282042 / 2.,
        path: "wave78-inner",
        span: 0,
    };
    let points = [
        [112.21, 102.21],
        [113.79, 102.21],
        [113.79, 105.79],
        [112.21, 105.79],
        [112.21, 102.21],
    ];
    let mut supports = points
        .windows(2)
        .enumerate()
        .map(|(span, pair)| Capsule {
            a: pair[0],
            z: pair[1],
            radius: 0.21,
            path: "wall:designed_pins:35:0:0",
            span,
        })
        .collect::<Vec<_>>();
    supports.push(Capsule {
        a: [113., 102.7701],
        z: [113., 105.2299],
        radius: 0.49413629385640834 / 2.,
        path: "fill:designed_pins:35:top:row",
        span: 0,
    });
    let proof = coverage(
        &[required],
        &supports,
        &p::AccuracyPolicy::default(),
        &mut work(),
    )
    .unwrap();
    assert_ne!(proof.status, CoverageStatus::Covered, "{proof:?}");
    let mut cancelled = work();
    cancelled.cancel();
    assert_eq!(
        coverage(
            &[required],
            &supports,
            &p::AccuracyPolicy::default(),
            &mut cancelled
        )
        .unwrap_err()
        .code,
        "cancelled"
    );
}
