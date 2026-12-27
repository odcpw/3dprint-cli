//! Retained-source first-slab auxiliaries; nominal software geometry only.
//! No physical adhesion, priming, removal or source tessellation qualification.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{deposition as d, evidence, fill, manufacturing as m, planar as p, walls};

struct Case {
    dir: PathBuf,
    frozen: m::FrozenPlan,
}
impl Drop for Case {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn copy(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &dst.join(e.file_name()));
        } else {
            fs::copy(e.path(), dst.join(e.file_name())).unwrap();
        }
    }
}
fn write(path: &Path, v: &Value) {
    fs::write(path, serde_json::to_vec_pretty(v).unwrap()).unwrap();
}
fn bind_separate_pin_mesh(pin: &mut m::ManufacturingObject, dir: &Path) {
    // Select the actual retained named object, preserving its triangles. The
    // shared source container is not a distinct sacrificial geometry artifact.
    let source_hash = pin.geometry.artifact.sha256.clone();
    let mesh = p::load_object(pin, &[], &p::AccuracyPolicy::default(), &mut budget()).unwrap();
    assert_eq!(mesh.bounds_mm, [[112., 102., 0.], [114., 106., 5.8]]);
    assert_eq!(mesh.triangles().len(), 12);
    let mut stl = String::from("solid designed_pins\n");
    for face in mesh.triangles() {
        stl.push_str("facet normal 0 0 0\nouter loop\n");
        for &i in face {
            let [x, y, z] = mesh.vertices()[i];
            writeln!(stl, "vertex {x} {y} {z}").unwrap();
        }
        stl.push_str("endloop\nendfacet\n");
    }
    stl.push_str("endsolid designed_pins\n");
    let file = dir.join("cad/designed-pins-only.stl");
    fs::write(&file, stl).unwrap();
    pin.geometry.artifact = evidence::artifact(&file).unwrap();
    assert_ne!(pin.geometry.artifact.sha256, source_hash);
    let reopened = p::load_object(pin, &[], &p::AccuracyPolicy::default(), &mut budget()).unwrap();
    let triangles = |m: &p::SurfaceMesh| {
        m.triangles()
            .iter()
            .map(|f| f.map(|i| m.vertices()[i]))
            .collect::<Vec<_>>()
    };
    assert_eq!(triangles(&reopened), triangles(&mesh));
}
fn fixture(shift: [f64; 2], protected: bool) -> Case {
    let declared_gap = 0.32;
    let dir = std::env::temp_dir().join(format!("fs06-auxiliary-{}", uuid::Uuid::new_v4()));
    copy(&root().join("src/manufacturing/example"), &dir);
    let repo = root().parent().unwrap().to_path_buf();
    // Preserve the existing, portable retained source bytes. No coverage is
    // inferred from this 3MF or its contact-box declaration.
    let source = evidence::artifact(&root().join("src/fslicer/planar/fixtures/designed-pins.3mf")).unwrap();
    assert_eq!(
        source.sha256,
        "b9aba20b6524d8af676b43633f9c78b01b1c3678814f76710337f216140dbdf0"
    );
    let original: Value = serde_json::from_slice(
        &fs::read(repo.join("assets/fslicer/fixtures/designed-pins.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(original["input"]["sha256"], source.sha256);
    assert_eq!(original["contact"]["source_air_gap_mm"], 0.24);
    fs::copy(&source.path, dir.join("cad/designed-pins.3mf")).unwrap();
    let geometry = m::Geometry {
        artifact: evidence::artifact(&dir.join("cad/designed-pins.3mf")).unwrap(),
        units: "mm".into(),
        source_to_part: m::IDENTITY,
        part_to_plate: m::IDENTITY,
    };
    let raw = fs::read_to_string(dir.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        raw.split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    let text = "Preserve authored designed-pin contact geometry.";
    brief["name"] = json!("designed-pin-foundation");
    brief["intent"] = json!(
        "Analytic nominal deposition on the retained FS00 designed-pin geometry; no physical qualification."
    );
    let mut opening = brief["interfaces"][0].clone();
    opening["id"] = json!("auxiliary-access");
    opening["dims"] = json!({"clearance":{"value":0.3,"unit":"mm","confidence":"assumed","tolerance_mm":0.01,"derivation":"Declared software access corridor; no measured fit claim."}});
    brief["interfaces"] = if protected {
        json!([opening])
    } else {
        json!([])
    };
    brief["acceptance"] = json!([]);
    brief["tolerances"]["per_interface"] = json!({});
    brief["requirements"] = json!([{"id":"contact-intent","text":text,"kind":"functional","verify":"nominal geometry only; process and physical outcome unresolved"}]);
    for (field, value) in [("x_mm", 16.), ("y_mm", 8.), ("z_mm", 8.04)] {
        brief["envelope"][field]["value"] = json!(value);
        brief["envelope"][field]["derivation"] = json!(
            "FS00 explicit model envelope; analytic software fixture, not a physical measurement."
        );
    }
    fs::write(
        dir.join("brief/brief.md"),
        format!(
            "# FS00 contact fixture\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief = evidence::artifact(&dir.join("brief/brief.md")).unwrap();
    let mut cad: Value =
        serde_json::from_slice(&fs::read(dir.join("cad/opening.cad-part.json")).unwrap()).unwrap();
    cad["brief"] = json!(brief);
    cad["source"] =
        json!(evidence::artifact(&repo.join("assets/fslicer/pin_fixture.py")).unwrap());
    cad["exports"] = json!([{"format":"3mf","object_name":"model","file":geometry.artifact}]);
    write(&dir.join("cad/opening.cad-part.json"), &cad);
    let mut r: m::PlanRequest =
        serde_json::from_slice(&fs::read(dir.join("request.json")).unwrap()).unwrap();
    r.source = m::WorkspaceSource::Engineered {
        brief: brief.clone(),
        cad: evidence::artifact(&dir.join("cad/opening.cad-part.json")).unwrap(),
        export_index: 0,
    };
    r.finished_target.geometry = geometry.clone();
    r.finished_target.assembly_datums.clear();
    r.objects[0].geometry = geometry.clone();
    let mut pin = m::ManufacturingObject {
        id: "designed_pins".into(),
        instance_id: "pins-1".into(),
        role: m::ObjectRole::SacrificialPin,
        geometry: geometry.clone(),
        material_id: r.material.id.clone(),
        pin_contacts: vec![m::PinContact {
            model_feature: "contact-bottom".into(),
            pin_feature: "pin-tip".into(),
            gap_mm: declared_gap,
            removal_stage: m::AcceptanceStage::AfterRemoval,
        }],
    };
    bind_separate_pin_mesh(&mut pin, &dir);
    let pin_geometry = pin.geometry.clone();
    r.objects.push(pin);
    let feature = |id: &str, object: &str, geometry: &m::Geometry, min, max| m::Feature {
        id: id.into(),
        object_id: object.into(),
        description: "FS00 explicit contact region; no inferred bead coverage".into(),
        lineage: vec![original["input"]["sha256"].as_str().unwrap().into()],
        mapping: m::FeatureMapping::Direct {
            geometry: geometry.clone(),
            selector: m::Selector::Bounds {
                min_mm: min,
                max_mm: max,
            },
        },
    };
    r.features = vec![
        feature(
            "contact-bottom",
            "model",
            &geometry,
            [112., 102., 5.9],
            [114., 106., 6.8],
        ),
        feature(
            "pin-tip",
            "designed_pins",
            &pin_geometry,
            [112., 102., 5.79],
            [114., 106., 5.81],
        ),
    ];
    r.requirements = vec![m::Requirement {
        id: "contact-intent".into(),
        purpose: text.into(),
        class: m::RequirementClass::HardGeometry,
        feature_ids: vec!["contact-bottom".into()],
        stage: m::AcceptanceStage::AfterRemoval,
        criterion: m::Criterion::Qualitative {
            criterion: text.into(),
        },
        evidence_method: "nominal geometry only; process and physical outcome unresolved".into(),
        origin: m::RequirementOrigin {
            document: brief,
            pointer: "/requirements/0".into(),
            conversation: "analytic-software-case".into(),
        },
        qualification: None,
    }];
    if protected {
        r.features.push(feature(
            "auxiliary-access",
            "model",
            &geometry,
            [106.1, 101., 0.],
            [106.4, 102., 0.2],
        ));
        let mut requirement = r.requirements[0].clone();
        requirement.id = "access-dimension".into();
        requirement.purpose =
            "Keep the declared access corridor clear of auxiliary material".into();
        requirement.feature_ids = vec!["auxiliary-access".into()];
        requirement.origin.pointer = "/interfaces/0/dims/clearance".into();
        requirement.criterion = m::Criterion::Dimension {
            nominal_mm: 0.3,
            minimum_mm: 0.29,
            maximum_mm: 0.31,
        };
        r.requirements.push(requirement.clone());
        requirement.id = "access-opening".into();
        requirement.criterion = m::Criterion::PreserveOpening {
            minimum_clearance_mm: 0.29,
        };
        r.requirements.push(requirement);
    }
    // Explicit candidate placement; source mesh bytes and finished dimensions
    // remain unchanged. Feature mappings carry the same authored transform.
    r.finished_target.geometry.part_to_plate[0][3] = shift[0];
    r.finished_target.geometry.part_to_plate[1][3] = shift[1];
    for object in &mut r.objects {
        object.geometry.part_to_plate[0][3] = shift[0];
        object.geometry.part_to_plate[1][3] = shift[1];
    }
    for f in &mut r.features {
        if let m::FeatureMapping::Direct { geometry, .. } = &mut f.mapping {
            geometry.part_to_plate[0][3] = shift[0];
            geometry.part_to_plate[1][3] = shift[1];
        }
    }
    r.design_freedom.clear();
    r.machine.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/machine-q2-0.4.json")).unwrap();
    r.process.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/process-0.16-optimal.json")).unwrap();
    r.material.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/filament-generic-pla.json")).unwrap();
    let lr = |profile, pointer: &str| m::LayerValueRef {
        profile,
        pointer: pointer.into(),
    };
    r.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: lr(m::LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: lr(m::LayerProfile::Process, "/layer_height"),
        minimum_height: lr(m::LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: lr(m::LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: true,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    // Retained 8.04 mm source: .20 first + 49 * .16 regular layers.
    // The copied 2 mm example's count=10 is not this source's schedule.
    r.slabs.count = 50;
    // Same 512 MiB envelope as the foundation tests; source-read verification
    // reserves actual worst-case documents before geometric re-derivation.
    r.resources.memory_bytes = 512 * 1024 * 1024;
    Case {
        frozen: m::freeze(&dir, r).unwrap(),
        dir,
    }
}
fn budget() -> p::WorkBudget {
    p::WorkBudget::new(&m::ResourceBudget {
        memory_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 60,
        max_input_bytes: 1024 * 1024,
        max_candidates: 1,
    })
    .unwrap()
}

fn policy(kind: fill::AuxiliaryKind) -> fill::AuxiliaryPolicy {
    fill::AuxiliaryPolicy {
        kind,
        source_object_ids: vec!["model".into(), "designed_pins".into()],
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        separation_mm: if kind == fill::AuxiliaryKind::Skirt {
            2.
        } else {
            0.1
        },
        loops: 1,
        spacing_mm: 0.42,
        bed_clearance_mm: 0.2,
        arc_tolerance_mm: 0.001,
        tool: 0,
        accuracy: p::AccuracyPolicy::default(),
    }
}
fn consumers(c: &Case) -> d::DepositionPlan {
    let limits = d::Limits::default();
    let a = p::AccuracyPolicy::default();
    let mut b = budget();
    let sections = p::section_plan(&c.frozen, &a, &mut b).unwrap();
    assert_eq!(sections.slabs.len(), 50);
    assert!(sections.layer_policy.is_some());
    let (_, features) = d::manufacturing_bindings(&c.frozen, &limits).unwrap();
    let wall = walls::WallPolicy {
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        count: 1,
        spacing_mm: 0.42,
        order: walls::WallOrder::OuterFirst,
        join: p::OffsetJoin::Miter { limit: 2. },
        arc_tolerance_mm: 0.001,
        max_boundary_deviation_mm: 0.1,
        boundary_sample_step_mm: 0.01,
        tool: 0,
        accuracy: a,
    };
    let mut paths = std::collections::BTreeMap::new();
    let mut dependencies = Vec::new();
    for layers in sections.objects {
        let first = layers.iter().find(|s| s.slab.index == 0).unwrap();
        let walls = walls::generate_layer_walls(first, &features, &wall, &mut b).unwrap();
        assert!(!walls.paths.is_empty());
        paths.extend(walls.paths);
        dependencies.extend(walls.dependencies);
        if first.object.role == m::ObjectRole::SacrificialPin {
            // FS02 requires the source-declared tip feature to retain genuine
            // path coverage. Include its actual final nonempty section wall;
            // this fixture does not claim an intervening rooted pin stack.
            let tip = layers
                .iter()
                .rev()
                .find(|s| !s.polygons.regions.is_empty())
                .unwrap();
            assert_ne!(tip.slab.index, first.slab.index);
            let tip_wall = walls::generate_layer_walls(tip, &features, &wall, &mut b).unwrap();
            paths.extend(tip_wall.paths);
            dependencies.extend(tip_wall.dependencies);
        }
    }
    d::DepositionPlan::new(&c.frozen, paths, dependencies, &limits).unwrap()
}
fn produce(c: &Case, p: &fill::AuxiliaryPolicy) -> fill::AuxiliaryResult {
    let intent = consumers(c);
    let before = m::canonical_hash(&intent).unwrap();
    let result =
        fill::generate_auxiliary(&c.frozen, &intent, p, &d::Limits::default(), &mut budget())
            .unwrap();
    assert_eq!(m::canonical_hash(&intent).unwrap(), before);
    assert_eq!(result.consumers_sha256, intent.sha256);
    assert_eq!(
        result.frozen_plan_sha256,
        m::canonical_hash(&c.frozen).unwrap()
    );
    for object in &result.objects {
        assert_eq!(object.object.role, d::ObjectRole::Auxiliary);
        assert_eq!(object.source_object_ids.len(), 1);
        for path in result
            .paths
            .iter()
            .filter(|p| p.object_id == object.object.id)
        {
            assert_eq!(path.role, d::ExtrusionRole::Auxiliary);
            assert_eq!(path.points.first(), path.points.last());
            assert_eq!(path.stratum.top_z_mm, 0.2);
            assert_eq!(path.bead.height_mm, 0.2);
            assert!(path.memberships.iter().all(|m| m.is_empty()));
            for consumer in intent
                .paths
                .values()
                .filter(|p| p.object_id == object.source_object_ids[0])
            {
                assert!(
                    result
                        .dependencies
                        .iter()
                        .any(|d| d.before == path.id && d.after == consumer.id)
                );
            }
        }
    }
    result
}
fn verify_line_volume(result: &fill::AuxiliaryResult, p: &fill::AuxiliaryPolicy) {
    let q = p::Quantizer::new(&p.accuracy).unwrap();
    let guard = 2. * p.accuracy.max_boundary_error_mm + q.rounding_bound_mm();
    let area = 0.42 * 0.2 - (1. - std::f64::consts::PI / 4.) * 0.2 * 0.2;
    let mut total = 0.;
    for object in &result.objects {
        let (w, h) = match object.source_object_ids[0].as_str() {
            "model" => (4., 8.),
            "designed_pins" => (2., 4.),
            _ => panic!("unexpected source"),
        };
        let (x, y) = if object.source_object_ids[0] == "model" {
            (100., 100.)
        } else {
            (112., 102.)
        };
        let actual = result
            .paths
            .iter()
            .filter(|path| path.object_id == object.object.id)
            .collect::<Vec<_>>();
        assert_eq!(actual.len(), p.loops as usize);
        for (i, path) in actual.iter().enumerate() {
            let offset = p.separation_mm + p.width_mm / 2. + guard + i as f64 * p.spacing_mm;
            for axis in 0..2 {
                let lo = path
                    .points
                    .iter()
                    .map(|v| v.0[axis])
                    .fold(f64::INFINITY, f64::min);
                let hi = path
                    .points
                    .iter()
                    .map(|v| v.0[axis])
                    .fold(f64::NEG_INFINITY, f64::max);
                let (origin, size) = if axis == 0 { (x, w) } else { (y, h) };
                assert!((lo - (origin - offset)).abs() <= p.accuracy.quantum_mm);
                assert!((hi - (origin + size + offset)).abs() <= p.accuracy.quantum_mm);
            }
        }
        let mut expected = 0.;
        for i in 0..p.loops {
            let offset = p.separation_mm + p.width_mm / 2. + guard + f64::from(i) * p.spacing_mm;
            expected += (2. * (w + h) + 8. * offset) * area;
        }
        // Exact rectangles have perimeter 2(w+h)+8d. Integer offset rounding
        // moves each side by <=q/2, giving <=4q perimeter error per loop.
        let allowance = f64::from(p.loops) * 4. * p.accuracy.quantum_mm * area + 1e-10;
        assert!((object.volumes.desired_mm3.unwrap() - expected).abs() <= allowance);
        assert_eq!(object.volumes.commanded_mm3, None);
        assert_eq!(object.volumes.deposited_command_mm3, None);
        assert_eq!(object.volumes.simulated_delivered_mm3, None);
        let sum = result
            .paths
            .iter()
            .filter(|v| v.object_id == object.object.id)
            .map(|v| v.desired_volume_mm3)
            .sum::<f64>();
        assert_eq!(sum, object.volumes.desired_mm3.unwrap());
        total += sum;
    }
    assert!((result.volumes.desired_mm3.unwrap() - total).abs() < 1e-12);
}
#[test]
fn actual_model_and_separate_pin_get_closed_skirts_with_analytic_area_volume_and_dependencies() {
    let c = fixture([0., 0.], false);
    let p = policy(fill::AuxiliaryKind::Skirt);
    let result = produce(&c, &p);
    assert_eq!(result.objects.len(), 2);
    assert_eq!(result.paths.len(), 2);
    verify_line_volume(&result, &p);
    for object in &result.objects {
        let path = result
            .paths
            .iter()
            .find(|p| p.object_id == object.object.id)
            .unwrap();
        let perimeter = path
            .points
            .windows(2)
            .map(|p| (p[1].0[0] - p[0].0[0]).hypot(p[1].0[1] - p[0].0[1]))
            .sum::<f64>();
        // Independent round-ended stroke of a rectangle: outer rounded
        // dilation minus the inset rectangle, not area*height material volume.
        let radius = p.width_mm / 2.;
        let expected = 2. * radius * perimeter + (std::f64::consts::PI - 4.) * radius * radius;
        assert!(object.coverage.boundary_error_bound_mm <= p.accuracy.max_boundary_error_mm);
        let e = p.accuracy.max_boundary_error_mm;
        // The two exact stroke boundaries have total length <=2*perimeter.
        // Their two-sided e-neighborhoods bound area error by <=4*P*e
        // plus two endpoint/cycle caps, conservatively 4*pi*e^2.
        let bound = 4. * perimeter * e + 4. * std::f64::consts::PI * e * e;
        assert!((object.nominal_swept_area_mm2 - expected).abs() <= bound);
        assert_eq!(object.coverage.regions.len(), 1);
        assert_eq!(object.coverage.regions[0].holes.len(), 1);
        assert_ne!(
            object.nominal_area_height_proxy_mm3,
            object.volumes.desired_mm3.unwrap()
        );
    }
    assert!(
        result
            .clearances
            .iter()
            .all(|c| c.minimum_mm >= c.required_mm)
    );
    assert!(
        result
            .clearances
            .iter()
            .any(|c| c.kind == "separate_auxiliary")
    );
}
#[test]
fn outer_brims_keep_model_and_pin_removable_and_count_every_loop_volume() {
    let c = fixture([0., 0.], false);
    let mut p = policy(fill::AuxiliaryKind::Brim);
    p.loops = 2;
    p.spacing_mm = 0.42 - 0.2 * (1. - std::f64::consts::PI / 4.);
    let result = produce(&c, &p);
    assert_eq!(result.paths.len(), 4);
    assert_eq!(result.objects.len(), 2);
    verify_line_volume(&result, &p);
    for c in &result.clearances {
        assert!(c.minimum_mm >= c.required_mm);
    }
    assert!(
        result
            .clearances
            .iter()
            .filter(|c| c.kind == "source_model_or_pin")
            .count()
            >= 4
    );
}
#[test]
fn bed_edges_and_the_bound_exclusion_remain_refused() {
    for shift in [[-99., 0.], [-87.8, -96.]] {
        let c = fixture(shift, false);
        let i = consumers(&c);
        let error = fill::generate_auxiliary(
            &c.frozen,
            &i,
            &policy(fill::AuxiliaryKind::Skirt),
            &d::Limits::default(),
            &mut budget(),
        )
        .unwrap_err();
        assert_eq!(error.code, "auxiliary_bed_clearance");
    }
}
#[test]
fn a_skirt_that_intersects_the_other_real_part_is_not_silently_joined() {
    let c = fixture([0., 0.], false);
    let i = consumers(&c);
    let mut p = policy(fill::AuxiliaryKind::Skirt);
    p.source_object_ids = vec!["model".into()];
    p.separation_mm = 7.6;
    assert_eq!(
        fill::generate_auxiliary(&c.frozen, &i, &p, &d::Limits::default(), &mut budget())
            .unwrap_err()
            .code,
        "auxiliary_overlap"
    );
}
#[test]
fn source_declared_required_opening_cannot_be_filled_by_auxiliary_beads() {
    let c = fixture([0., 0.], true);
    let i = consumers(&c);
    let p = policy(fill::AuxiliaryKind::Skirt);
    assert!(
        i.features
            .features
            .iter()
            .any(|f| f.id == "auxiliary-access" && matches!(f.rule, d::CoverageRule::Empty { .. }))
    );
    assert_eq!(
        fill::generate_auxiliary(&c.frozen, &i, &p, &d::Limits::default(), &mut budget())
            .unwrap_err()
            .code,
        "auxiliary_required_opening"
    );
}
#[test]
fn cancellation_stops_return_no_partial_auxiliary_success() {
    let c = fixture([0., 0.], false);
    let i = consumers(&c);
    let p = policy(fill::AuxiliaryKind::Skirt);
    let mut cancelled = budget();
    cancelled.cancel();
    assert_eq!(
        fill::generate_auxiliary(&c.frozen, &i, &p, &d::Limits::default(), &mut cancelled)
            .unwrap_err()
            .code,
        "cancelled"
    );
}
