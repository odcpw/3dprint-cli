use threedp_rs::{manufacturing::ResourceBudget, planar::*};

fn budget(work: u64) -> WorkBudget {
    WorkBudget::with_work_limit(
        &ResourceBudget {
            memory_bytes: 32 * 1024 * 1024,
            max_input_bytes: 1024 * 1024,
            max_candidates: 1,
            wall_time_seconds: 10,
        },
        work,
    )
    .unwrap()
}
fn point(x: f64, y: f64) -> Point {
    Quantizer::new(&AccuracyPolicy::default())
        .unwrap()
        .point([x, y])
        .unwrap()
}
fn square(x: f64, y: f64, size: f64, hole: bool) -> Ring {
    let mut points = vec![
        point(x, y),
        point(x + size, y),
        point(x + size, y + size),
        point(x, y + size),
    ];
    if hole {
        points.reverse();
    }
    Ring { points }
}

#[test]
fn four_hundred_apertures_preserve_all_voids_under_bounded_validation_work() {
    let mut rings = vec![square(0., 0., 42., false)];
    for y in 0..20 {
        for x in 0..20 {
            let (cx, cy) = (2. + 2. * x as f64, 2. + 2. * y as f64);
            rings.push(Ring {
                points: (0..32)
                    .rev()
                    .map(|i| {
                        let angle = i as f64 * std::f64::consts::TAU / 32.;
                        point(cx + 0.6 * angle.cos(), cy + 0.6 * angle.sin())
                    })
                    .collect(),
            });
        }
    }
    let before = rings.clone();
    let result =
        PolygonSet::from_rings(rings, &AccuracyPolicy::default(), &mut budget(1_000_000)).unwrap();
    assert_eq!(result.regions.len(), 1);
    assert_eq!(result.regions[0].holes.len(), 400);
    for y in 0..20 {
        for x in 0..20 {
            assert!(!result.contains_point(point(2. + 2. * x as f64, 2. + 2. * y as f64)));
            assert!(result.contains_point(point(1. + 2. * x as f64, 1. + 2. * y as f64)));
        }
    }
    // Same source rings, reordered and rotated; no source vertex is rewritten.
    let mut permuted = before;
    permuted.reverse();
    for r in &mut permuted {
        r.points.rotate_left(3);
    }
    let reordered =
        PolygonSet::from_rings(permuted, &AccuracyPolicy::default(), &mut budget(1_000_000))
            .unwrap();
    assert_eq!(result, reordered);
}

#[test]
fn bounds_pruning_keeps_nested_islands_and_closed_boundary_contact_rules() {
    let policy = AccuracyPolicy::default();
    let nested = PolygonSet::from_rings(
        vec![
            square(-5., -5., 10., false),
            square(-4., -4., 8., true),
            square(-1., -1., 2., false),
        ],
        &policy,
        &mut budget(10000),
    )
    .unwrap();
    assert_eq!(nested.regions.len(), 2);
    assert!(nested.contains_point(point(0., 0.)));
    assert!(!nested.contains_point(point(2., 2.)));
    let vertices_touch = PolygonSet::from_rings(
        vec![square(0., 0., 1., false), square(1., 1., 1., false)],
        &policy,
        &mut budget(10000),
    )
    .unwrap();
    assert_eq!(vertices_touch.regions.len(), 2);
    for rings in [
        vec![square(0., 0., 2., false), square(1., 0., 2., false)],
        vec![square(0., 0., 4., false), square(0., 1., 1., true)],
        vec![
            square(0., 0., 6., false),
            square(1., 1., 2., true),
            square(3., 3., 1., true),
        ],
    ] {
        let error = PolygonSet::from_rings(rings, &policy, &mut budget(10000)).unwrap_err();
        assert_eq!(error.code, "touching_contours");
    }
}

#[test]
fn thin_one_tick_separation_and_cancellation_remain_exact() {
    let policy = AccuracyPolicy::default();
    let first = square(-1., -1., 1., false);
    let second = square(0.00001, -1., 1., false);
    let result = PolygonSet::from_rings(
        vec![first.clone(), second.clone()],
        &policy,
        &mut budget(10000),
    )
    .unwrap();
    assert_eq!(result.regions.len(), 2);
    let mut cancelled = budget(10000);
    cancelled.cancel();
    assert_eq!(
        PolygonSet::from_rings(vec![first, second], &policy, &mut cancelled)
            .unwrap_err()
            .code,
        "cancelled"
    );
}

#[test]
fn public_validation_rejects_a_nested_hole_assigned_to_its_outer_ancestor() {
    let policy = AccuracyPolicy::default();
    let mut polygons = PolygonSet::from_rings(
        vec![
            square(-5., -5., 10., false),
            square(-4., -4., 8., true),
            square(-2., -2., 4., false),
            square(-1., -1., 2., true),
        ],
        &policy,
        &mut budget(10000),
    )
    .unwrap();
    polygons.validate(&policy, &mut budget(10000)).unwrap();
    assert!(!polygons.contains_point(point(0., 0.)));
    let hole = polygons.regions[1].holes.remove(0);
    polygons.regions[0].holes.push(hole);
    // Ring count, total hole count and containment in the named ancestor are
    // unchanged, yet this ownership would fill the inner void when queried.
    assert!(polygons.contains_point(point(0., 0.)));
    assert_eq!(
        polygons
            .validate(&policy, &mut budget(10000))
            .unwrap_err()
            .code,
        "hole_ownership"
    );
}
