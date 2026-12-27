//! Exact retained QIDI outputs for the four FS05 planar edge cases. These are
//! constructed software fixtures; no physical or timing qualification is implied.
use serde_json::Value;
use std::{collections::BTreeSet, fs, path::PathBuf};
use threedp_rs::{deposition as d, evidence, manufacturing as m, planar as p, walls::*};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fslicer_walls_reference")
}
fn manifest() -> Value {
    serde_json::from_slice(&fs::read(root().join("manifest.json")).unwrap()).unwrap()
}
fn budget() -> p::WorkBudget {
    p::WorkBudget::new(&m::ResourceBudget {
        memory_bytes: 256 * 1024 * 1024,
        wall_time_seconds: 30,
        max_candidates: 4,
        max_input_bytes: 16 * 1024 * 1024,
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
fn section(case: &str, first_only: bool) -> p::LayerSection {
    let m = manifest();
    let c = &m["cases"][case];
    let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
    let objects = c["declared_objects"].as_array().unwrap();
    let rings = objects
        .iter()
        .take(if first_only { 1 } else { objects.len() })
        .map(|o| p::Ring {
            points: o["polygon_xy_mm"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| {
                    q.point([v[0].as_f64().unwrap(), v[1].as_f64().unwrap()])
                        .unwrap()
                })
                .collect(),
        })
        .collect();
    let geometry =
        evidence::artifact(&root().join(c["artifacts"]["model"]["file"].as_str().unwrap()))
            .unwrap();
    assert_eq!(
        geometry.sha256,
        c["artifacts"]["model"]["sha256"].as_str().unwrap()
    );
    p::LayerSection {
        implementation: p::implementation_identity(),
        object: m::ManufacturingObject {
            id: case.into(),
            instance_id: format!("{case}-1"),
            role: m::ObjectRole::FinishedModel,
            geometry: m::Geometry {
                artifact: geometry,
                units: "mm".into(),
                source_to_part: m::IDENTITY,
                part_to_plate: m::IDENTITY,
            },
            material_id: "pla".into(),
            pin_contacts: vec![],
        },
        slab: p::LayerSlab {
            index: 1,
            bottom: q.tick(0.2).unwrap(),
            section: q.tick(0.28).unwrap(),
            top: q.tick(0.36).unwrap(),
            requested_bottom_mm: 0.2,
            requested_top_mm: 0.36,
            final_sliver: false,
            source_top_mm: None,
            top_quantization_delta_mm: 0.,
        },
        polygons: p::PolygonSet::from_rings(rings, &p::AccuracyPolicy::default(), &mut budget())
            .unwrap(),
        segments: vec![],
        inherited_features: vec![],
        numerical_error_bound_mm: 1e-5,
        source_tessellation_error_mm: Some(0.),
        half_open_rule: "declared extruded software fixture",
    }
}
fn native(s: &p::LayerSection) -> LayerWalls {
    generate_layer_walls(s, &d::FeatureSet::default(), &policy(), &mut budget()).unwrap()
}
fn observation(case: &str) -> d::ObservedCommandPlan {
    let m = manifest();
    let artifact = &m["cases"][case]["artifacts"]["gcode"];
    let file = root().join(artifact["file"].as_str().unwrap());
    assert_eq!(
        evidence::artifact(&file).unwrap().sha256,
        artifact["sha256"].as_str().unwrap()
    );
    let mut options = d::ImportOptions::default();
    options.dialect = d::Dialect::Qidi;
    options.filament_diameter_mm.insert(0, 1.75);
    d::import_gcode(&file, &options).unwrap()
}
fn selected<'a>(o: &'a d::ObservedCommandPlan, role: Option<&str>) -> Vec<&'a d::Event> {
    o.events
        .iter()
        .filter(|e| {
            role.is_none_or(|r| e.donor_role.as_deref() == Some(r))
                && !e.spans.is_empty()
                && e.spans.iter().all(|s| {
                    (s.start.0[2] - 0.36).abs() < 1e-9
                        && (s.end.0[2] - 0.36).abs() < 1e-9
                        && s.volumes.deposited_command_mm3.is_some_and(|v| v > 0.)
                })
        })
        .collect()
}
fn distance(point: [f64; 2], a: [f64; 3], b: [f64; 3]) -> f64 {
    let v = [b[0] - a[0], b[1] - a[1]];
    let length2 = v[0] * v[0] + v[1] * v[1];
    let t = if length2 == 0. {
        0.
    } else {
        ((point[0] - a[0]) * v[0] + (point[1] - a[1]) * v[1]) / length2
    }
    .clamp(0., 1.);
    (point[0] - a[0] - t * v[0]).hypot(point[1] - a[1] - t * v[1])
}
fn donor_clearance(point: [f64; 2], events: &[&d::Event]) -> f64 {
    assert!(!events.is_empty());
    events
        .iter()
        .flat_map(|e| {
            e.spans.iter().map(move |s| {
                distance(point, s.start.0, s.end.0)
                    - e.profile.width.as_ref().unwrap().value_mm / 2.
            })
        })
        .fold(f64::INFINITY, f64::min)
}
fn tick(point: [f64; 2]) -> p::Point {
    p::Quantizer::new(&p::AccuracyPolicy::default())
        .unwrap()
        .point(point)
        .unwrap()
}

#[test]
fn exact_donor_inputs_outputs_and_failed_attempt_are_bound() {
    let m = manifest();
    assert_eq!(m["physical_evidence"], false);
    for c in m["cases"].as_object().unwrap().values() {
        for artifact in c["artifacts"].as_object().unwrap().values() {
            let path = root().join(artifact["file"].as_str().unwrap());
            assert_eq!(
                evidence::artifact(&path).unwrap().sha256,
                artifact["sha256"].as_str().unwrap()
            );
        }
    }
    let profile = fs::read(root().join("process.json")).unwrap();
    assert_eq!(
        evidence::digest_bytes(&profile),
        m["process"]["sha256"].as_str().unwrap()
    );
    let v: Value = serde_json::from_slice(&profile).unwrap();
    for key in [
        "line_width",
        "outer_wall_line_width",
        "inner_wall_line_width",
    ] {
        assert_eq!(v[key], "0.42");
    }
    assert_eq!(v["wall_generator"], "classic");
    assert_eq!(v["detect_thin_wall"], "0");
    assert_eq!(m["cases"]["collapse"]["capture_exit"], 4);
    assert!(m["cases"]["collapse"]["artifacts"].get("gcode").is_none());
    for case in ["concave", "narrow-neck", "touching", "collapse-control"] {
        assert_eq!(m["cases"][case]["capture_exit"], 0);
        let result: Value =
            serde_json::from_slice(&fs::read(root().join(format!("{case}-result.json"))).unwrap())
                .unwrap();
        assert_eq!(result["return_code"], 0);
    }
}

#[test]
fn concave_native_and_reference_walls_preserve_the_notch_and_boundary() {
    let s = section("concave", false);
    let n = native(&s);
    let o = observation("concave");
    let outer = selected(&o, Some("Outer wall"));
    let ids: Vec<_> = outer.iter().map(|e| e.id.clone()).collect();
    assert!(ids.len() >= 6);
    let measured =
        measure_observed_boundary(&s.polygons, &o, &ids, 0.01, 0.001, &mut budget()).unwrap();
    let native_boundary = n.boundary.as_ref().unwrap();
    assert!(measured.maximum_deficit_upper_bound_mm < 0.12);
    assert!(native_boundary.maximum_deficit_upper_bound_mm < 0.12);
    assert!(
        (measured.maximum_observed_deficit_mm - native_boundary.maximum_observed_deficit_mm).abs()
            < 0.02
    );
    assert!(donor_clearance([103., 103.], &selected(&o, None)) > 0.5);
    assert!(!n.coverage.contains_point(tick([103., 103.])));
    assert!(n.coverage.contains_point(tick([100.21, 104.])));
}

#[test]
fn narrow_neck_is_located_as_missing_by_native_and_reference_coverage() {
    let s = section("narrow-neck", false);
    let before = serde_json::to_value(&s.polygons).unwrap();
    let n = native(&s);
    let o = observation("narrow-neck");
    let events = selected(&o, None);
    assert!(events.len() >= 8); // Both broad lobes have real donor deposition.
    assert!(
        n.unresolved
            .iter()
            .any(|i| i.code == "boundary_undercoverage")
    );
    for point in [[104.5, 102.], [106., 102.], [107.5, 102.]] {
        assert!(s.polygons.contains_point(tick(point)));
        assert!(n.unresolved_geometry.contains_point(tick(point)));
        assert!(!n.coverage.contains_point(tick(point)));
        assert!(donor_clearance(point, &events) > 0.2);
    }
    for point in [[100.21, 102.], [111.79, 102.]] {
        assert!(n.coverage.contains_point(tick(point)));
        assert!(donor_clearance(point, &events) <= 0.001);
    }
    assert_eq!(before, serde_json::to_value(&s.polygons).unwrap());
}

#[test]
fn tangent_objects_stay_separate_in_the_native_and_reference_sweeps() {
    let s = section("touching", false);
    let n = native(&s);
    let o = observation("touching");
    let events = selected(&o, Some("Outer wall"));
    let objects: BTreeSet<_> = events
        .iter()
        .map(|e| e.donor_object.as_deref().unwrap())
        .collect();
    assert_eq!(
        objects,
        BTreeSet::from(["touch-a_id_0_copy_0", "touch-b_id_1_copy_0"])
    );
    assert_eq!(s.polygons.regions.len(), 2);
    assert_eq!(n.paths.len(), 4);
    assert!(!n.coverage.contains_point(tick([104., 104.])));
    assert!(donor_clearance([104., 104.], &events) > 0.08);
    for point in [[100.21, 102.], [107.79, 106.]] {
        assert!(n.coverage.contains_point(tick(point)));
        assert!(donor_clearance(point, &events) <= 0.001);
    }
}

#[test]
fn collapsed_strip_has_a_retained_reference_refusal_and_positive_wider_control() {
    let s = section("collapse", true);
    let n = native(&s);
    assert!(n.paths.is_empty());
    assert!(n.unresolved.iter().any(|i| i.code == "width_does_not_fit"));
    assert!((n.unresolved_geometry.area_mm2(&policy().accuracy).unwrap() - 0.9).abs() < 1e-8);
    let failed: Value =
        serde_json::from_slice(&fs::read(root().join("collapse-result.json")).unwrap()).unwrap();
    assert_eq!(failed["return_code"], -100); // Generic donor refusal, not an invented error diagnosis.
    let control = section("collapse-control", true);
    let wider = native(&control);
    assert!(!wider.paths.is_empty());
    let o = observation("collapse-control");
    let events: Vec<_> = selected(&o, None)
        .into_iter()
        .filter(|e| e.donor_object.as_deref() == Some("collapse-control_id_0_copy_0"))
        .collect();
    assert!(!events.is_empty());
    assert!(donor_clearance([100.25, 101.5], &events) <= 0.001);
    assert!(wider.coverage.contains_point(tick([100.25, 101.5])));
    assert!(o.events.iter().all(|e|e.volumes.desired_mm3.is_none() && e.volumes.simulated_delivered_mm3.is_none()));
}
