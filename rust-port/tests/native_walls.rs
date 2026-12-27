//! Native software geometry evidence. Analytic fixtures are labelled; real mesh
//! cases reopen complete retained FS00 development assets and never call a slicer.
use std::{
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{deposition as d, evidence, manufacturing as m, planar as p, walls::*};

fn budget() -> p::WorkBudget {
    p::WorkBudget::new(&m::ResourceBudget {
        memory_bytes: 4 * 1024 * 1024 * 1024,
        wall_time_seconds: 240,
        max_candidates: 4,
        max_input_bytes: 128 * 1024 * 1024,
    })
    .unwrap()
}
fn policy() -> WallPolicy {
    WallPolicy {
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        count: 2,
        spacing_mm: 0.42,
        order: WallOrder::OuterFirst,
        join: p::OffsetJoin::Miter { limit: 2. },
        arc_tolerance_mm: 0.001,
        max_boundary_deviation_mm: 0.10,
        boundary_sample_step_mm: 0.01,
        tool: 0,
        accuracy: p::AccuracyPolicy::default(),
    }
}
fn ring(points: &[[f64; 2]]) -> p::Ring {
    let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
    p::Ring {
        points: points.iter().map(|p| q.point(*p).unwrap()).collect(),
    }
}
fn rect(x: f64, y: f64, w: f64, h: f64) -> p::Ring {
    ring(&[[x, y], [x + w, y], [x + w, y + h], [x, y + h]])
}
fn object(artifact: evidence::Artifact) -> m::ManufacturingObject {
    m::ManufacturingObject {
        id: "model".into(),
        instance_id: "model-1".into(),
        role: m::ObjectRole::FinishedModel,
        geometry: m::Geometry {
            artifact,
            units: "mm".into(),
            source_to_part: m::IDENTITY,
            part_to_plate: m::IDENTITY,
        },
        material_id: "pla".into(),
        pin_contacts: vec![],
    }
}
fn section(rings: Vec<p::Ring>) -> p::LayerSection {
    let geometry = evidence::Artifact {
        path: PathBuf::from("analytic-wall-fixture"),
        sha256: evidence::digest_bytes(b"explicit software polygon fixture"),
    };
    p::LayerSection {
        implementation: p::implementation_identity(),
        object: object(geometry),
        slab: slab(0.1),
        polygons: p::PolygonSet::from_rings(rings, &p::AccuracyPolicy::default(), &mut budget())
            .unwrap(),
        segments: vec![],
        inherited_features: vec![],
        numerical_error_bound_mm: 1e-5,
        source_tessellation_error_mm: Some(0.),
        half_open_rule: "analytic software fixture",
    }
}
fn slab(z: f64) -> p::LayerSlab {
    let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
    p::LayerSlab {
        index: 0,
        bottom: q.tick(z - 0.1).unwrap(),
        section: q.tick(z).unwrap(),
        top: q.tick(z + 0.1).unwrap(),
        requested_bottom_mm: z - 0.1,
        requested_top_mm: z + 0.1,
        final_sliver: false,
        source_top_mm: None,
        top_quantization_delta_mm: 0.,
    }
}
fn walls(s: &p::LayerSection, policy: &WallPolicy) -> LayerWalls {
    generate_layer_walls(s, &d::FeatureSet::default(), policy, &mut budget()).unwrap()
}
fn point(x: f64, y: f64) -> p::Point {
    p::Quantizer::new(&p::AccuracyPolicy::default())
        .unwrap()
        .point([x, y])
        .unwrap()
}

#[test]
fn box_walls_have_round_sweeps_true_residual_volume_and_order() {
    let s = section(vec![rect(0., 0., 10., 10.)]);
    let p = policy();
    let result = walls(&s, &p);
    assert_eq!(
        result.opening_clearance_guard_mm, 0.,
        "a source without holes or empty features keeps its original centers"
    );
    assert_eq!(result.paths.len(), 2);
    assert_eq!(result.dependencies.len(), 1);
    assert_eq!(
        result
            .generated_topology
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec![
            "centerline_offset:0",
            "centerline_offset:1",
            "excess_difference",
            "residual_core_offset",
            "residual_difference",
            "wall_gap_difference"
        ]
    );
    for record in result
        .generated_topology
        .values()
        .chain(std::iter::once(&result.sweep_topology))
    {
        assert!(record.added_error_bound_mm.is_finite());
        assert!(record.added_error_bound_mm >= 0.);
        assert!(record.added_error_bound_mm <= result.numerical_error_bound_mm);
        for contact in &record.snapped_contacts {
            let [a, b] = contact.edge;
            let p = contact.endpoint;
            let vx = b.x as i128 - a.x as i128;
            let vy = b.y as i128 - a.y as i128;
            let px = p.x as i128 - a.x as i128;
            let py = p.y as i128 - a.y as i128;
            let length2 = vx * vx + vy * vy;
            let projection = px * vx + py * vy;
            assert!(projection > 0 && projection < length2);
            assert!((vx * py - vy * px).pow(2) <= 4 * length2);
        }
    }
    assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
    assert!(result.coverage.contains_point(point(0.21, 5.)));
    assert!(!result.coverage.contains_point(point(5., 5.)));
    assert!(result.residual_interior.contains_point(point(5., 5.)));
    assert!(!result.residual_interior.contains_point(point(0.21, 5.)));
    // Disk-swept inset of a square necessarily rounds the four original corners.
    let expected_corner = (2f64.sqrt() - 1.) * p.width_mm / 2.;
    let measured = result.boundary.as_ref().unwrap();
    assert!((measured.maximum_observed_deficit_mm - expected_corner).abs() < 1e-8);
    assert!(measured.maximum_deficit_upper_bound_mm >= expected_corner);
    assert!(measured.maximum_deficit_upper_bound_mm < 0.10);
    let length = 4. * (10. - p.width_mm) + 4. * (10. - 3. * p.width_mm);
    let area = 0.2 * (p.width_mm - 0.2) + std::f64::consts::PI * 0.2f64.powi(2) / 4.;
    assert!((result.desired_volume_mm3 - length * area).abs() < 1e-10);
    let covered = result.coverage.area_mm2(&p.accuracy).unwrap();
    let residual = result.residual_interior.area_mm2(&p.accuracy).unwrap();
    assert!((covered + residual - 100.).abs() < 0.002);
    assert!(result.excess.area_mm2(&p.accuracy).unwrap() < 0.002);
    let mut reverse = p.clone();
    reverse.order = WallOrder::InnerFirst;
    let reversed = walls(&s, &reverse);
    assert_eq!(
        result.path_order.iter().rev().collect::<Vec<_>>(),
        reversed.path_order.iter().collect::<Vec<_>>()
    );
}

#[test]
fn hole_and_concavity_preserve_voids_with_measured_boundary_distance() {
    let mut hole = rect(3., 3., 4., 4.);
    hole.points.reverse();
    let s = section(vec![rect(0., 0., 10., 10.), hole]);
    let result = walls(&s, &policy());
    assert!(result.opening_clearance_guard_mm > 0.);
    let mut void_ring = s.polygons.regions[0].holes[0].clone();
    void_ring.points.reverse();
    let void =
        p::PolygonSet::from_rings(vec![void_ring], &policy().accuracy, &mut budget()).unwrap();
    assert!(
        result
            .coverage
            .boolean(
                &void,
                p::BooleanOp::Intersection,
                &policy().accuracy,
                &mut budget()
            )
            .unwrap()
            .polygons
            .regions
            .is_empty(),
        "the whole authored opening, including its boundary scallops, stays empty"
    );
    assert_eq!(result.paths.len(), 4);
    assert!(!result.coverage.contains_point(point(5., 5.)));
    assert!(result.coverage.contains_point(point(2.79, 5.)));
    assert!(
        result
            .boundary
            .as_ref()
            .unwrap()
            .maximum_deficit_upper_bound_mm
            < 0.12
    );
    let l = section(vec![ring(&[
        [0., 0.],
        [8., 0.],
        [8., 2.],
        [2., 2.],
        [2., 8.],
        [0., 8.],
    ])]);
    let l = walls(&l, &policy());
    assert!(!l.coverage.contains_point(point(3., 3.)));
    assert!(l.coverage.contains_point(point(1.79, 5.)));
    assert!(l.boundary.as_ref().unwrap().maximum_deficit_upper_bound_mm < 0.10);
}

#[test]
fn narrow_neck_and_vanishing_island_remain_located_not_repaired() {
    let neck = section(vec![ring(&[
        [0., 0.],
        [4., 0.],
        [4., 1.85],
        [8., 1.85],
        [8., 0.],
        [12., 0.],
        [12., 4.],
        [8., 4.],
        [8., 2.15],
        [4., 2.15],
        [4., 4.],
        [0., 4.],
    ])]);
    let result = walls(&neck, &policy());
    assert!(
        result
            .unresolved
            .iter()
            .any(|i| i.code == "boundary_undercoverage")
    );
    assert!(result.residual_interior.contains_point(point(6., 2.)));
    assert!(result.unresolved_geometry.contains_point(point(6., 2.)));
    assert!(!result.coverage.contains_point(point(6., 2.)));
    let tiny = section(vec![rect(0., 0., 0.3, 3.)]);
    let result = walls(&tiny, &policy());
    assert!(result.paths.is_empty());
    assert!(result.boundary.is_none());
    assert!(
        result
            .unresolved
            .iter()
            .any(|i| i.code == "width_does_not_fit")
    );
    assert!(
        (result
            .unresolved_geometry
            .area_mm2(&policy().accuracy)
            .unwrap()
            - 0.9)
            .abs()
            < 1e-9
    );
}

#[test]
fn touching_loops_remain_separate_and_curved_outline_has_small_error() {
    let s = section(vec![rect(0., 0., 4., 4.), rect(4., 4., 4., 4.)]);
    let mut p = policy();
    p.count = 1;
    let r = walls(&s, &p);
    assert_eq!(r.paths.len(), 2);
    assert!(!r.coverage.contains_point(point(4., 4.)));
    assert!(r.boundary.as_ref().unwrap().maximum_deficit_upper_bound_mm < 0.10);
    let points = (0..96)
        .map(|i| {
            let t = i as f64 * std::f64::consts::TAU / 96.;
            [8. * t.cos(), 8. * t.sin()]
        })
        .collect::<Vec<_>>();
    let circle = walls(&section(vec![ring(&points)]), &p);
    assert!(
        circle.residual_core_margin_mm > 0.
            && circle.residual_core_margin_mm <= p.accuracy.max_boundary_error_mm
    );
    assert!(
        (circle.residual_interior.area_mm2(&p.accuracy).unwrap()
            + circle.coverage.area_mm2(&p.accuracy).unwrap()
            - section(vec![ring(&points)])
                .polygons
                .area_mm2(&p.accuracy)
                .unwrap()
            - circle.excess.area_mm2(&p.accuracy).unwrap())
        .abs()
            < 1e-7
    );
    assert!(
        circle
            .boundary
            .as_ref()
            .unwrap()
            .maximum_deficit_upper_bound_mm
            < 0.01
    );
    // Independent polar points check the swept band's actual extent.
    for i in 0..96 {
        let t = (i as f64 + 0.5) * std::f64::consts::TAU / 96.;
        assert!(
            circle
                .coverage
                .contains_point(point(7.8 * t.cos(), 7.8 * t.sin()))
        );
        assert!(
            !circle
                .coverage
                .contains_point(point(8.02 * t.cos(), 8.02 * t.sin()))
        );
    }
}

#[test]
fn width_changes_recompute_length_area_and_volume_without_delivered_claim() {
    let s = section(vec![rect(0., 0., 10., 10.)]);
    let mut p = policy();
    p.count = 1;
    let a = walls(&s, &p);
    p.width_mm = 0.5;
    p.spacing_mm = 0.5;
    p.max_boundary_deviation_mm = 0.14;
    let b = walls(&s, &p);
    assert!(b.desired_volume_mm3 > a.desired_volume_mm3);
    let expected = 4. * 9.5 * (0.2 * 0.3 + std::f64::consts::PI * 0.04 / 4.);
    assert!((b.desired_volume_mm3 - expected).abs() < 1e-10);
    assert!(b.coverage.area_mm2(&p.accuracy).unwrap() > a.coverage.area_mm2(&p.accuracy).unwrap());
    assert!(b.paths.values().all(|p| p.bead.width_mm == 0.5));
}

#[test]
fn bad_numeric_profiles_stale_selectors_and_cancelled_budgets_fail() {
    let s = section(vec![rect(0., 0., 10., 10.)]);
    for value in [f64::NAN, f64::INFINITY, 0., -0.2] {
        let mut p = policy();
        p.width_mm = value;
        assert!(generate_layer_walls(&s, &d::FeatureSet::default(), &p, &mut budget()).is_err());
    }
    let mut b = budget();
    b.cancel();
    assert_eq!(
        generate_layer_walls(&s, &d::FeatureSet::default(), &policy(), &mut b)
            .unwrap_err()
            .code,
        "cancelled"
    );
    let features = d::FeatureSet {
        features: vec![d::FeatureSelector {
            id: "stale".into(),
            object_id: "model".into(),
            geometry_sha256: "0".repeat(64),
            bounds: d::BoundsMm {
                min: d::PointMm([0.; 3]),
                max: d::PointMm([1.; 3]),
            },
            rule: d::CoverageRule::Region,
        }],
    };
    assert_eq!(
        generate_layer_walls(&s, &features, &policy(), &mut budget())
            .unwrap_err()
            .code,
        "feature_identity"
    );
    let mut p = policy();
    p.accuracy.max_boundary_error_mm = 0.0001;
    assert_eq!(
        generate_layer_walls(&s, &d::FeatureSet::default(), &p, &mut budget())
            .unwrap_err()
            .code,
        "numeric_uncertainty"
    );
}

#[test]
fn protected_opening_uses_swept_bead_not_only_centerline_membership() {
    let s = section(vec![rect(0., 0., 10., 10.)]);
    let features = d::FeatureSet {
        features: vec![d::FeatureSelector {
            id: "required-empty".into(),
            object_id: "model".into(),
            geometry_sha256: s.object.geometry.artifact.sha256.clone(),
            bounds: d::BoundsMm {
                min: d::PointMm([0., 4., 0.]),
                max: d::PointMm([0.1, 6., 0.2]),
            },
            rule: d::CoverageRule::Empty {
                forbidden_roles: vec![d::ObjectRole::FinishedModel],
            },
        }],
    };
    let result = generate_layer_walls(&s, &features, &policy(), &mut budget()).unwrap();
    assert!(
        result
            .paths
            .values()
            .all(|p| p.memberships.iter().all(|m| m.is_empty()))
    );
    assert!(
        result.unresolved.iter().any(
            |i| i.code == "protected_opening_obstructed" && i.feature_ids == ["required-empty"]
        )
    );
}

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fs05-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for item in fs::read_dir(source).unwrap() {
        let item = item.unwrap();
        if item.path().is_dir() {
            copy_tree(&item.path(), &target.join(item.file_name()));
        } else {
            fs::copy(item.path(), target.join(item.file_name())).unwrap();
        }
    }
}
fn fixture_plan() -> (Temp, m::FrozenPlan) {
    fixture_plan_with(false)
}
fn fixture_plan_with(tapered_top: bool) -> (Temp, m::FrozenPlan) {
    let temp = Temp::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    copy_tree(&root.join("src/manufacturing/example"), &temp.0);
    let mut r: m::PlanRequest =
        serde_json::from_slice(&fs::read(temp.0.join("request.json")).unwrap()).unwrap();
    if tapered_top {
        // Explicit software fixture: taper only the exterior from ±5 at Z=0
        // to ±2.15 at Z=2, preserving the ±2 through opening. The upper slabs
        // cannot hold a .42 mm bead while the lower slabs have usable walls.
        let mesh_path = temp.0.join("cad/opening.stl");
        let source = fs::read_to_string(&mesh_path).unwrap();
        let mut changed = String::new();
        for line in source.lines() {
            if let Some(coords) = line.strip_prefix("vertex ") {
                let mut v: Vec<f64> = coords
                    .split_whitespace()
                    .map(|v| v.parse().unwrap())
                    .collect();
                if v[2] == 2. {
                    for k in 0..2 {
                        if v[k].abs() == 5. {
                            v[k] = v[k].signum() * 2.15;
                        }
                    }
                }
                changed.push_str(&format!("vertex {} {} {}\n", v[0], v[1], v[2]));
            } else {
                changed.push_str(line);
                changed.push('\n');
            }
        }
        fs::write(&mesh_path, changed).unwrap();
        let mesh = evidence::artifact(&mesh_path).unwrap();
        r.finished_target.geometry.artifact = mesh.clone();
        r.objects[0].geometry.artifact = mesh.clone();
        // Rebind the software fixture's CAD export and exact inherited selector;
        // this is an explicit new source, never a rehashed original oracle.
        let mut value = serde_json::to_value(&r).unwrap();
        value["features"][0]["mapping"]["geometry"]["artifact"] =
            serde_json::to_value(&mesh).unwrap();
        r = serde_json::from_value(value).unwrap();
        let spec_path = temp.0.join("cad/taper-fixture.json");
        fs::write(&spec_path, br#"{"kind":"software_fixture","consumer":"native_walls::blocking_partial_layers_never_become_ordinary_intent","construction":"opening ring; exterior top vertices (+/-5,+/-5,2) become (+/-2.15,+/-2.15,2); all other vertices unchanged","physical_evidence":false}"#).unwrap();
        let cad_path = temp.0.join("cad/opening.cad-part.json");
        let mut cad: serde_json::Value =
            serde_json::from_slice(&fs::read(&cad_path).unwrap()).unwrap();
        cad["source"] = serde_json::to_value(evidence::artifact(&spec_path).unwrap()).unwrap();
        cad["exports"][0]["file"] = serde_json::to_value(mesh).unwrap();
        fs::write(&cad_path, serde_json::to_vec(&cad).unwrap()).unwrap();
        match &mut r.source {
            m::WorkspaceSource::Engineered { cad, .. } => {
                *cad = evidence::artifact(&cad_path).unwrap()
            }
            _ => panic!("Expected explicit engineered software fixture"),
        }
    }
    r.machine = m::ProfileIdentity {
        id: "q2".into(),
        profile: evidence::artifact(&root.join("../profiles/qidi-q2/machine-q2-0.4.json")).unwrap(),
    };
    r.process = m::ProfileIdentity {
        id: "q2-optimal".into(),
        profile: evidence::artifact(&root.join("../profiles/qidi-q2/process-0.16-optimal.json"))
            .unwrap(),
    };
    r.slabs.count = 20;
    r.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: m::LayerValueRef {
            profile: m::LayerProfile::Process,
            pointer: "/initial_layer_print_height".into(),
        },
        regular_height: m::LayerValueRef {
            profile: m::LayerProfile::Process,
            pointer: "/layer_height".into(),
        },
        minimum_height: m::LayerValueRef {
            profile: m::LayerProfile::Machine,
            pointer: "/min_layer_height/0".into(),
        },
        maximum_height: m::LayerValueRef {
            profile: m::LayerProfile::Machine,
            pointer: "/max_layer_height/0".into(),
        },
        snap_within_accuracy: true,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    let frozen = m::freeze(&temp.0, r).unwrap();
    (temp, frozen)
}

#[test]
fn blocking_partial_layers_never_become_ordinary_intent() {
    let (_temp, frozen) = fixture_plan_with(true);
    let p = policy();
    let sections = p::section_plan(&frozen, &p.accuracy, &mut budget()).unwrap();
    let result =
        generate_walls(&frozen, &sections, &p, &d::Limits::default(), &mut budget()).unwrap();
    assert!(result.deposition.is_none());
    assert!(
        result
            .layers
            .iter()
            .any(|l| !l.paths.is_empty() && l.desired_volume_mm3 > 0.)
    );
    let missing = result
        .layers
        .iter()
        .find(|l| l.unresolved.iter().any(|i| i.code == "width_does_not_fit"))
        .expect("Upper tapered slabs must retain a located no-width failure");
    assert!(missing.paths.is_empty());
    assert!(missing.unresolved_geometry.area_mm2(&p.accuracy).unwrap() > 0.);
    assert!(
        result
            .unresolved
            .iter()
            .any(|i| i.layer == missing.slab.index && i.code == "width_does_not_fit")
    );
}

#[test]
fn blocked_boundary_square_opening_and_overlap_keep_geometry_without_intent() {
    let (_temp, frozen) = fixture_plan();
    let p = policy();
    let sections = p::section_plan(&frozen, &p.accuracy, &mut budget()).unwrap();
    for (mut choice, code) in [
        (p.clone(), "boundary_undercoverage"),
        (p.clone(), "unsupported_square_opening"),
        (p.clone(), "overlapping_bead_pitch"),
    ] {
        match code {
            "boundary_undercoverage" => choice.max_boundary_deviation_mm = 0.02,
            "unsupported_square_opening" => choice.join = p::OffsetJoin::Square,
            "overlapping_bead_pitch" => choice.spacing_mm = 0.2,
            _ => unreachable!(),
        }
        let result = generate_walls(
            &frozen,
            &sections,
            &choice,
            &d::Limits::default(),
            &mut budget(),
        )
        .unwrap();
        assert!(
            result.deposition.is_none(),
            "{code} must block ordinary intent"
        );
        assert!(
            result.unresolved.iter().any(|i| i.code == code),
            "{:?}",
            result.unresolved
        );
        assert!(
            result
                .layers
                .iter()
                .all(|l| !l.paths.is_empty() && l.desired_volume_mm3 > 0.)
        );
    }
    // The supported join and pitch still produce actual verified FS02 intent.
    let positive =
        generate_walls(&frozen, &sections, &p, &d::Limits::default(), &mut budget()).unwrap();
    positive
        .deposition
        .expect("Supported miter positive")
        .validate(&d::Limits::default())
        .unwrap();
}

#[test]
fn sub_tiling_pitch_preserves_summed_bead_volume_and_marks_overlap() {
    let s = section(vec![rect(0., 0., 10., 10.)]);
    let mut p = policy();
    p.width_mm = 0.45;
    p.spacing_mm = 0.20;
    let result = walls(&s, &p);
    let area = 0.2 * (0.45 - 0.2) + std::f64::consts::PI * 0.2_f64.powi(2) / 4.;
    assert!((result.nominal_tiling_pitch_mm - area / 0.2).abs() < 1e-12);
    let length: f64 = result
        .paths
        .values()
        .flat_map(|p| p.points.windows(2))
        .map(|e| (e[1].0[0] - e[0].0[0]).hypot(e[1].0[1] - e[0].0[1]))
        .sum();
    assert!((result.desired_volume_mm3 - length * area).abs() < 1e-10);
    assert!(result.desired_volume_mm3 > result.coverage.area_mm2(&p.accuracy).unwrap() * 0.2);
    assert!(
        result
            .unresolved
            .iter()
            .any(|i| i.code == "overlapping_bead_pitch")
    );
    p.spacing_mm = result.nominal_tiling_pitch_mm;
    let tiled = walls(&s, &p);
    assert!(
        !tiled
            .unresolved
            .iter()
            .any(|i| i.code == "overlapping_bead_pitch")
    );
}

#[test]
fn full_profile_bound_plan_emits_fs02() {
    let (_temp, frozen) = fixture_plan();
    let p = policy();
    let sections = p::section_plan(&frozen, &p.accuracy, &mut budget()).unwrap();
    let result =
        generate_walls(&frozen, &sections, &p, &d::Limits::default(), &mut budget()).unwrap();
    let intent = result.deposition.as_ref().unwrap_or_else(|| {
        panic!(
            "positive FS02 deposition intent required: {:?}",
            result.unresolved
        )
    });
    intent.validate(&d::Limits::default()).unwrap();
    assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
    assert!(
        result
            .layers
            .iter()
            .all(|l| l.opening_clearance_guard_mm > 0.
                && l.opening_clearance_guard_mm + l.numerical_error_bound_mm
                    <= p.accuracy.max_boundary_error_mm)
    );
    assert!(intent.paths.values().any(|p| p.stratum.height_mm == 0.2));
    assert!(
        intent
            .paths
            .values()
            .any(|p| (p.stratum.height_mm - 0.16).abs() < 1e-10)
    );
    let order = result
        .layers
        .iter()
        .flat_map(|l| l.path_order.clone())
        .collect::<Vec<_>>();
    let schedule = d::ScheduledPlan::from_native(intent, &order, &d::Limits::default()).unwrap();
    assert!(
        schedule
            .events
            .iter()
            .all(|e| e.volumes.simulated_delivered_mm3.is_none()
                && e.volumes.commanded_mm3.is_none())
    );
    let mut geometry_only = sections;
    geometry_only.layer_policy = None;
    assert_eq!(
        generate_walls(
            &frozen,
            &geometry_only,
            &p,
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "unqualified_layers"
    );
}

#[cfg(threedp_private_regressions)]
include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/native-walls-regressions.rs"));

#[test]
fn source_hole_refuses_clearance_that_exceeds_the_original_accuracy_budget() {
    let mut hole = rect(3., 3., 4., 4.);
    hole.points.reverse();
    let mut s = section(vec![rect(0., 0., 10., 10.), hole]);
    s.numerical_error_bound_mm = 0.004;
    let error =
        generate_layer_walls(&s, &d::FeatureSet::default(), &policy(), &mut budget()).unwrap_err();
    assert_eq!(error.code, "numeric_uncertainty");
}

#[test]
fn explicit_smaller_nozzle_alternative_preserves_thin_rib_without_source_edit() {
    let s = section(vec![rect(0., 0., 0.3, 3.)]);
    let before = serde_json::to_vec(&s).unwrap();
    let a = policy();
    let mut b = a.clone();
    b.width_mm = 0.2;
    b.nozzle_diameter_mm = 0.2;
    b.spacing_mm = 0.2;
    b.count = 1;
    let choices = generate_layer_alternatives(
        &s,
        &d::FeatureSet::default(),
        &[a.clone(), b.clone()],
        &mut budget(),
    )
    .unwrap();
    assert_eq!(choices.len(), 2);
    assert!(choices[0].outcome.as_ref().unwrap().paths.is_empty());
    let smaller = choices[1].outcome.as_ref().unwrap();
    assert_eq!(smaller.paths.len(), 1);
    assert!(smaller.unresolved.is_empty(), "{:?}", smaller.unresolved);
    assert!(smaller.coverage.contains_point(point(0.15, 1.5)));
    assert_eq!(before, serde_json::to_vec(&s).unwrap());
    assert!(
        generate_layer_alternatives(
            &s,
            &d::FeatureSet::default(),
            &[a.clone(), a],
            &mut budget()
        )
        .is_err()
    );
    assert!(
        generate_layer_alternatives(&s, &d::FeatureSet::default(), &[], &mut budget()).is_err()
    );
    let mut tiny = s.clone();
    tiny.slab.top = 8000;
    tiny.slab.section = 4000;
    tiny.slab.requested_top_mm = 0.08;
    b.width_mm = 0.1;
    b.spacing_mm = 0.1;
    b.nozzle_diameter_mm = 0.4;
    let skinny = walls(&tiny, &b);
    assert!(!skinny.paths.is_empty());
    assert!(
        skinny
            .unresolved
            .iter()
            .any(|i| i.code == "width_below_nozzle_unqualified")
    );
}

#[test]
fn mismatched_bound_nozzle_or_width_keeps_geometry_without_accepted_intent() {
    let (_temp, frozen) = fixture_plan();
    let mut p = policy();
    let sections = p::section_plan(&frozen, &p.accuracy, &mut budget()).unwrap();
    p.nozzle_diameter_mm = 0.6;
    let result =
        generate_walls(&frozen, &sections, &p, &d::Limits::default(), &mut budget()).unwrap();
    assert!(result.deposition.is_none());
    assert!(!result.layers[0].paths.is_empty());
    assert!(
        result
            .unresolved
            .iter()
            .any(|i| i.code == "width_profile_mismatch")
    );
    p.nozzle_diameter_mm = 0.4;
    p.width_mm = 0.5;
    p.spacing_mm = 0.5;
    let result =
        generate_walls(&frozen, &sections, &p, &d::Limits::default(), &mut budget()).unwrap();
    assert!(result.deposition.is_none());
    assert!(
        result
            .unresolved
            .iter()
            .any(|i| i.code == "width_profile_mismatch")
    );
}

#[test]
fn retained_qidi_prusa_outer_wall_sweeps_match_analytic_boundary_with_declared_error() {
    // Both exact donor object declarations place the 10 x 8 prism at
    // [130,131]..[140,139]. These are retained metadata, not a fitted alignment.
    let domain = section(vec![rect(130., 131., 10., 8.)]);
    let mut p = policy();
    p.count = 1;
    let native = walls(&domain, &p);
    let expected = native
        .boundary
        .as_ref()
        .unwrap()
        .maximum_observed_deficit_mm;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fslicer_walls");
    for (name, sha, dialect, role) in [
        (
            "qidi-prism.gcode",
            "0ec0405840689271b2a1b28fcf2b94bc5bfe7d5fcf55f8741a8455d0065dfe32",
            d::Dialect::Qidi,
            "Outer wall",
        ),
        (
            "prusa-prism.gcode",
            "4cf9161fdee5c970405fd7fca6cc5945c642f73e960bf55a7adbf2504e9a848c",
            d::Dialect::Prusa,
            "External perimeter",
        ),
    ] {
        let path = root.join(name);
        assert_eq!(evidence::artifact(&path).unwrap().sha256, sha);
        let mut options = d::ImportOptions::default();
        options.dialect = dialect;
        options.filament_diameter_mm.insert(0, 1.75);
        let observed = d::import_gcode(&path, &options).unwrap();
        let ids = observed
            .events
            .iter()
            .filter(|e| {
                e.donor_role.as_deref() == Some(role)
                    && e.profile
                        .width
                        .as_ref()
                        .is_some_and(|w| (w.value_mm - 0.42).abs() < 1e-12)
                    && !e.spans.is_empty()
                    && e.spans.iter().all(|s| {
                        (s.end.0[2] - 0.36).abs() < 1e-9
                            && s.volumes.deposited_command_mm3.is_some_and(|v| v > 0.)
                    })
            })
            .map(|e| e.id.clone())
            .collect::<Vec<_>>();
        assert!(
            ids.len() >= 4,
            "complete second-layer outer perimeter selected for {name}"
        );
        let measured = measure_observed_boundary(
            &domain.polygons,
            &observed,
            &ids,
            0.01,
            0.001,
            &mut budget(),
        )
        .unwrap();
        assert!(
            (measured.maximum_observed_deficit_mm - expected).abs() < 0.015,
            "{name}: {:?} versus {expected}",
            measured
        );
        assert!(measured.maximum_deficit_upper_bound_mm < 0.10);
        assert!(observed.events.iter().all(
            |e| e.volumes.desired_mm3.is_none() && e.volumes.simulated_delivered_mm3.is_none()
        ));
        assert!(
            measure_observed_boundary(&domain.polygons, &observed, &[], 0.01, 0.001, &mut budget())
                .is_err()
        );
        assert!(
            measure_observed_boundary(
                &domain.polygons,
                &observed,
                &[ids[0].clone(), ids[0].clone()],
                0.01,
                0.001,
                &mut budget()
            )
            .is_err()
        );
    }
}

#[test]
fn wall_intake_rejects_generated_contacts_smuggled_into_source_section() {
    let mut s = section(vec![rect(0., 0., 10., 10.)]);
    let mut a = rect(2., 2., 2., 2.);
    a.points.reverse();
    let mut b = rect(4., 4., 2., 2.);
    b.points.reverse();
    s.polygons.regions[0].holes = vec![a, b];
    s.polygons.generated_hole_contacts = vec![point(4., 4.)];
    // Geometrically valid as a generated forest, but not as accepted source.
    s.polygons
        .validate(&policy().accuracy, &mut budget())
        .unwrap();
    assert_eq!(
        s.validate_source_geometry(&policy().accuracy, &mut budget())
            .unwrap_err()
            .code,
        "source_generated_contacts"
    );
    let failure =
        generate_layer_walls(&s, &d::FeatureSet::default(), &policy(), &mut budget()).unwrap_err();
    assert_eq!(failure.code, "source_generated_contacts");
    assert!(failure.message.contains("source validation"));
    assert_eq!(s.polygons.generated_hole_contacts, vec![point(4., 4.)]);
}
