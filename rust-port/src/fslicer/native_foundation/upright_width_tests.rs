//! Exact failed native-route geometry. This exercises the continuous proof
//! seam, not source validation, fabricated roots, or physical qualification.
use super::*;
use crate::manufacturing as m;

#[derive(Deserialize)]
struct CapturedPath {
    path: d::NativePath,
    path_sha256: String,
    reported_root_kind: String,
    reported_code: Option<String>,
}
#[derive(Deserialize)]
struct Captured {
    current: Vec<CapturedPath>,
    prior: Vec<CapturedPath>,
    resources: m::ResourceBudget,
    accuracy: p::AccuracyPolicy,
    required_fraction: f64,
    source_sha256: String,
}

#[test]
fn retained_three_upright_paths_use_actual_bodies_and_refuse_one_missing_oblique_span() {
    // Copied from the retained whole wave80 intent and foundation reports.
    // Saved prior roots are checked as evidence only: width_overlap consumes
    // actual capsule geometry and cannot accept a caller's rooted flag.
    let input = include_str!("fixtures/upright-width-wave80.json");
    let captured: Captured = serde_json::from_str(input).unwrap();
    assert_eq!(captured.current.len(), 3);
    assert_eq!(captured.prior.len(), 8);
    assert_eq!(captured.required_fraction, 0.5);
    assert_eq!(captured.resources.memory_bytes, 512 * 1024 * 1024);
    assert_eq!(captured.resources.wall_time_seconds, 60);
    assert_eq!(captured.resources.max_input_bytes, 1024 * 1024);
    assert_eq!(
        captured.source_sha256,
        "b9aba20b6524d8af676b43633f9c78b01b1c3678814f76710337f216140dbdf0"
    );
    let original = serde_json::to_vec(
        &captured
            .current
            .iter()
            .chain(&captured.prior)
            .map(|r| &r.path)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    for rec in captured.current.iter().chain(&captured.prior) {
        assert_eq!(rec.path.object_id, "model");
        assert_eq!(rec.path.role, d::ExtrusionRole::Model);
        assert_eq!(rec.path_sha256, m::canonical_hash(&rec.path).unwrap());
    }
    for rec in &captured.prior {
        assert_eq!(rec.path.stratum.top_z_mm, 6.04);
        assert_eq!(rec.reported_root_kind, "prior_model_deposition");
    }
    let q = p::Quantizer::new(&captured.accuracy).unwrap();
    let mut budget = p::WorkBudget::new(&captured.resources).unwrap();
    let prior: Vec<_> = captured
        .prior
        .iter()
        .flat_map(|r| capsules(&r.path, None, &mut budget).unwrap())
        .collect();
    // Every captured axis body must retain the exact old binary bounds.
    for &s in &prior {
        let axis = if s.a[1] == s.z[1] && s.a[0] != s.z[0] {
            0
        } else if s.a[0] == s.z[0] && s.a[1] != s.z[1] {
            1
        } else {
            continue;
        };
        let cross = 1 - axis;
        let mut old = [[0.; 2]; 2];
        old[0][axis] = s.a[axis].min(s.z[axis]);
        old[1][axis] = s.a[axis].max(s.z[axis]);
        old[0][cross] = support_sum(s.a[cross], -s.radius)[1];
        old[1][cross] = support_sum(s.a[cross], s.radius)[0];
        assert_eq!(
            diameter_support_body(s)
                .unwrap()
                .map(|p| p.map(f64::to_bits)),
            old.map(|p| p.map(f64::to_bits))
        );
    }
    let contour = captured
        .prior
        .iter()
        .find(|r| r.path.points.len() == 13)
        .expect("actual 12-span prior contour");
    assert!(prior.iter().any(|s| s.a[0] != s.z[0] && s.a[1] != s.z[1]));
    for rec in &captured.current {
        assert_eq!(rec.path.stratum.top_z_mm, 6.12);
        assert_eq!(rec.path.bead.height_mm, 0.08);
        assert_eq!(
            q.tick(rec.path.stratum.top_z_mm).unwrap() - q.tick(rec.path.bead.height_mm).unwrap(),
            604_000
        );
        assert_eq!(rec.reported_root_kind, "unsupported");
        assert_eq!(
            rec.reported_code.as_deref(),
            Some("insufficient_proved_local_width_overlap")
        );
        let proof = width_overlap(
            &rec.path,
            &prior,
            captured.required_fraction,
            &q,
            &mut budget,
        )
        .unwrap();
        assert!(proof.proved, "{}: {proof:?}", rec.path.id);
        assert_eq!(proof.spans.len(), rec.path.points.len() - 1);
        assert!(proof.unresolved_span.is_none());
        assert!(proof.unresolved_point_mm.is_none());
        assert_eq!(
            proof.spans[0].method,
            WidthProofMethod::ContinuousDiameterUnion
        );
        assert!(proof.spans.iter().all(|s| s.minimum_width_fraction >= 0.5));
        assert!(proof.supporting_paths.contains(&contour.path.id));
        assert!(
            proof
                .supporting_paths
                .iter()
                .all(|id| { captured.prior.iter().any(|r| &r.path.id == id) })
        );
    }
    // Remove precisely the diagnosed oblique body for each original path.
    // Both neighbouring spans, including the disks at BOTH removed endpoints,
    // remain actual support. No shortened requirement or point-only waiver.
    for (rec, missing_span) in captured.current.iter().zip([0, 3, 5]) {
        let removed = prior
            .iter()
            .find(|s| s.path == contour.path.id.as_str() && s.span == missing_span)
            .unwrap();
        assert!(removed.a[0] != removed.z[0] && removed.a[1] != removed.z[1]);
        let missing: Vec<_> = prior
            .iter()
            .copied()
            .filter(|s| s.path != contour.path.id.as_str() || s.span != missing_span)
            .collect();
        assert_eq!(missing.len() + 1, prior.len());
        for endpoint in [removed.a, removed.z] {
            assert!(
                missing.iter().any(|s| {
                    s.path == contour.path.id.as_str()
                        && (s.a == endpoint || s.z == endpoint)
                        && s.radius == removed.radius
                }),
                "original neighbouring endpoint cap must remain"
            );
        }
        let proof = width_overlap(
            &rec.path,
            &missing,
            captured.required_fraction,
            &q,
            &mut budget,
        )
        .unwrap();
        assert!(
            !proof.proved,
            "missing oblique span {missing_span}: {}",
            rec.path.id
        );
    }
    assert_eq!(
        serde_json::to_vec(
            &captured
                .current
                .iter()
                .chain(&captured.prior)
                .map(|r| &r.path)
                .collect::<Vec<_>>()
        )
        .unwrap(),
        original
    );
}

#[test]
fn oblique_body_intersection_is_inward_and_empty_ranges_stay_unproved() {
    let actual = Capsule {
        a: [0., 0.],
        z: [4., 0.25],
        radius: 0.5,
        path: "actual-oblique-span",
        span: 0,
    };
    let expected = [[0., -0.25], [4., 0.5]];
    assert_eq!(diameter_support_body(actual), Some(expected));
    assert_eq!(
        diameter_support_body(Capsule {
            a: actual.z,
            z: actual.a,
            ..actual
        }),
        Some(expected)
    );
    assert_eq!(
        diameter_support_body(Capsule {
            a: [0., 0.],
            z: [0.25, 4.],
            ..actual
        }),
        Some([[-0.25, 0.], [0.5, 4.]])
    );
    // These extrema are exact binary numbers. Moving the endpoint up by one
    // ULP must move the lower inward bound, never forgive the old corner.
    let shifted = diameter_support_body(Capsule {
        z: [4., 0.25_f64.next_up()],
        ..actual
    })
    .unwrap();
    assert!(shifted[0][1] > expected[0][1]);
    for invalid in [
        Capsule {
            z: [4., 1.],
            ..actual
        },
        Capsule {
            z: [4., 1_f64.next_up()],
            ..actual
        },
        Capsule {
            z: actual.a,
            ..actual
        },
        Capsule {
            radius: f64::NAN,
            ..actual
        },
        Capsule {
            z: [f64::INFINITY, 0.],
            ..actual
        },
    ] {
        assert!(diameter_support_body(invalid).is_none());
    }
}

#[test]
fn retained_wave116_roof_shoulders_require_the_actual_prior_contour_and_row_union() {
    // Exact XY, width/2 and path identities from wave116 bridge-stages/intent.json.
    // foundation.json marked left span 3 and mirrored right span 9 unsupported
    // solely because the current centreline was oblique. Both named supporters
    // are prior slab-2 rooted model beads; no source mesh or same-layer J0 is
    // supplied to this width proof. The original 60 s / 512 MiB budget stays.
    let resources = m::ResourceBudget {
        memory_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 60,
        max_candidates: 1,
        max_input_bytes: 1024 * 1024,
    };
    let cases = [
        (
            Capsule {
                a: [102.85506, 100.56494],
                z: [102.84269, 101.14365],
                radius: 0.21,
                path: "fill:model:3:top:ed4670e7071075e47c5d42bd15e30d0cd2930415a7893e699914fe1d8d627f21:0",
                span: 3,
            },
            Capsule {
                a: [102.71135, 100.57731],
                z: [103.43506, 100.56494],
                radius: 0.21,
                path: "fill:model:2:internal_solid:233094f15491d21483ff22f19fca2c4011d571bdfa8f1103253c140222a4e248:0",
                span: 2,
            },
            Capsule {
                a: [100.77014, 100.97285],
                z: [103.22986, 100.97285],
                radius: 0.43975629385640835 / 2.,
                path: "fill:model:2:internal_solid:233094f15491d21483ff22f19fca2c4011d571bdfa8f1103253c140222a4e248:2",
                span: 0,
            },
            0.04,
        ),
        (
            Capsule {
                a: [113.14494, 105.43506],
                z: [113.15731, 104.85635],
                radius: 0.21,
                path: "fill:model:3:top:2d4beb27078d015ce5562ba7a03693b21b34b7c1d19cb6f96211d813f09cd03f:0",
                span: 9,
            },
            Capsule {
                a: [113.28865, 105.42269],
                z: [112.56494, 105.43506],
                radius: 0.21,
                path: "fill:model:2:internal_solid:233094f15491d21483ff22f19fca2c4011d571bdfa8f1103253c140222a4e248:1",
                span: 8,
            },
            Capsule {
                a: [112.77014, 105.02714],
                z: [115.22986, 105.02714],
                radius: 0.4397662938564083 / 2.,
                path: "fill:model:2:internal_solid:233094f15491d21483ff22f19fca2c4011d571bdfa8f1103253c140222a4e248:23",
                span: 0,
            },
            -0.04,
        ),
    ];
    for (current, contour, row, gap_shift) in cases {
        let actual = [contour, row];
        let paths = diameter_union(
            current,
            &actual,
            0.5,
            &mut p::WorkBudget::new(&resources).unwrap(),
        )
        .unwrap()
        .expect("actual prior contour and row must prove every centered diameter");
        assert!(paths.contains(&contour.path));
        assert!(paths.contains(&row.path));
        assert!(paths.iter().all(|id| actual.iter().any(|s| s.path == *id)));
        assert!(
            diameter_union(
                current,
                &[contour],
                0.5,
                &mut p::WorkBudget::new(&resources).unwrap()
            )
            .unwrap()
            .is_none(),
            "removing the actual local prior row must refuse"
        );

        // A small shifted prior row opens a narrow real Y gap between the
        // contour and row capsules while preserving endpoint-centre support.
        // The gap lies away from the midpoint of either current span, so
        // endpoint/midpoint sampling would be unsound authority.
        let mut shifted = row;
        shifted.a[1] += gap_shift;
        shifted.z[1] += gap_shift;
        assert!(
            diameter_union(
                current,
                &[contour, shifted],
                0.5,
                &mut p::WorkBudget::new(&resources).unwrap()
            )
            .unwrap()
            .is_none(),
            "a true local prior-support gap cannot seed a roof contour"
        );
    }
}
