//! Separately owned generated auxiliaries through native intent, foundation,
//! controlled FS07 scheduling and independently reopened FS03 command bytes.
//! No physical adhesion, priming, removal or source tessellation qualification.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, fill, lowering as l, manufacturing as m, native_foundation as f,
    native_schedule as n, planar as p, walls,
};

struct Case {
    dir: PathBuf,
    frozen: m::FrozenPlan,
}
impl Drop for Case {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "Retained failed auxiliary admission fixture: {}",
                self.dir.display()
            );
        } else {
            fs::remove_dir_all(&self.dir).unwrap();
        }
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
    fixture_with_memory(shift, protected, 512 * 1024 * 1024)
}
fn fixture_with_memory(shift: [f64; 2], protected: bool, memory_bytes: u64) -> Case {
    let declared_gap = 0.32;
    let dir =
        std::env::temp_dir().join(format!("fs06-auxiliary-admission-{}", uuid::Uuid::new_v4()));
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
    r.resources.memory_bytes = memory_bytes;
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
    let mut b = budget();
    let sections = p::section_plan(&c.frozen, &p::AccuracyPolicy::default(), &mut b).unwrap();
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
        accuracy: p::AccuracyPolicy::default(),
    };
    let mut paths = BTreeMap::new();
    let mut dependencies = Vec::new();
    for layers in sections.objects {
        for layer in layers.iter().filter(|s| {
            !s.polygons.regions.is_empty()
                && (s.slab.index == 0 || s.object.role == m::ObjectRole::SacrificialPin)
        }) {
            let actual = walls::generate_layer_walls(layer, &features, &wall, &mut b).unwrap();
            assert!(!actual.paths.is_empty());
            paths.extend(actual.paths);
            dependencies.extend(actual.dependencies);
        }
    }
    d::DepositionPlan::new(&c.frozen, paths, dependencies, &limits).unwrap()
}
fn generate(c: &Case, consumers: &d::DepositionPlan) -> fill::AuxiliaryResult {
    fill::generate_auxiliary(
        &c.frozen,
        consumers,
        &policy(fill::AuxiliaryKind::Skirt),
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
}
fn merged(c: &Case) -> (d::DepositionPlan, fill::AuxiliaryResult) {
    let consumers = consumers(c);
    let bytes = serde_json::to_vec(&consumers).unwrap();
    let generated = generate(c, &consumers);
    let result = d::DepositionPlan::new_with_auxiliary(
        &consumers,
        &generated,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&consumers).unwrap(), bytes);
    for path in consumers.paths.values() {
        assert_eq!(result.paths.get(&path.id), Some(path));
    }
    (result, generated)
}
fn bx(min: [f64; 3], max: [f64; 3]) -> n::BoxMm {
    n::BoxMm { min, max }
}
fn component(id: &str, kind: n::ComponentKind, min: [f64; 3], max: [f64; 3]) -> n::HeadComponent {
    n::HeadComponent {
        id: id.into(),
        kind,
        local_bounds: bx(min, max),
        frame: n::ComponentFrame {
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            translation_mm: [0.; 3],
            follows_nozzle_axis: [true; 3],
        },
        uncertainty_mm: [0.; 3],
        source: "Analytic controlled algorithm fixture, not Q2 dimensions".into(),
    }
}
fn profile(machine_hash: &str) -> n::ScheduleProfile {
    n::ScheduleProfile {
        operating_policy: None,
        bridge_process: None,
        startup_occupancy: None,
        designed_tip_contact_max_z_mm: 0.,
        nozzle_tip_contact_component: None,
        envelope: n::Envelope {
            qualification: n::Qualification::Controlled {
                description: "Artificial complete fixed-axis head, no machine qualification".into(),
            },
            machine_profile_sha256: machine_hash.into(),
            components: vec![
                component(
                    "nozzle",
                    n::ComponentKind::Nozzle,
                    [-0.2, -0.2, 0.],
                    [0.2, 0.2, 2.],
                ),
                component(
                    "heater",
                    n::ComponentKind::Heater,
                    [-1., -1., 2.],
                    [1., 1., 4.],
                ),
                component(
                    "shroud",
                    n::ComponentKind::Shroud,
                    [-4., -3., 3.],
                    [4., 3., 8.],
                ),
                component(
                    "gantry",
                    n::ComponentKind::Gantry,
                    [-10., -2., 10.],
                    [10., 2., 12.],
                ),
            ],
            static_obstacles: vec![],
            initial_occupied: vec![],
            nozzle_reach: bx([0., 0., 0.], [200., 200., 100.]),
            raster_cell_mm: 2.,
            max_raster_cells: 100_000,
            clearance_margin_mm: 0.,
            deposited_uncertainty_mm: [0.; 3],
        },
        motion: n::MotionPolicy {
            deposition_feed_mm_s: 30.,
            path_feed_overrides_mm_s: BTreeMap::new(),
            travel_feed_mm_s: 100.,
            minimum_deposition_feed_mm_s: 1.,
            max_axis_feed_mm_s: [100., 100., 10.],
            acceleration_mm_s2: 100.,
            max_axis_acceleration_mm_s2: [100., 100., 100.],
            max_volumetric_mm3_s: 14.,
            square_corner_velocity_mm_s: 5.,
            minimum_cruise_ratio: 0.5,
            minimum_layer_time_s: 0.,
            duration_uncertainty_fraction: 0.1,
            retraction: n::Retraction {
                minimum_xy_travel_mm: 2.,
                on_layer_change: true,
                length_mm: 0.8,
                retract_feed_mm_s: 30.,
                recover_feed_mm_s: 30.,
            },
            max_width_change_without_stop_mm: 0.2,
        },
        initial_position: d::PointMm([158., 2.5, 1.]),
        cooling_park: d::PointMm([150., 90., 15.]),
        lift_heights_mm: vec![1., 5., 12.],
        avoidance_xy_mm: vec![[90., 90.]],
        protected_surfaces: vec![],
        travel_crossing_cost_s: 0.01,
        max_attempts: 3,
    }
}

#[test]
fn admitted_auxiliary_keeps_ownership_through_foundation_schedule_and_reopened_bytes() {
    let c = fixture([0., 0.], false);
    let limits = d::Limits::default();
    let (intent, generated) = merged(&c);
    assert_eq!(
        intent
            .objects
            .iter()
            .filter(|o| o.role == d::ObjectRole::Auxiliary)
            .count(),
        2
    );
    assert!(intent.auxiliary.is_some());
    let file = c.dir.join("merged-intent.json");
    intent.publish(&file, &limits).unwrap();
    let reopened = d::DepositionPlan::read(&file, &limits).unwrap();
    assert_eq!(reopened, intent);
    let ids = intent
        .paths
        .values()
        .filter(|p| p.object_id == "model")
        .map(|p| p.id.clone())
        .collect::<Vec<_>>();
    let foundation = f::classify(
        &intent,
        &ids,
        &p::AccuracyPolicy::default(),
        &limits,
        &mut budget(),
    )
    .unwrap();
    assert!(
        foundation
            .models
            .iter()
            .all(|m| matches!(m.classification, f::FoundationClass::BedFounded))
    );
    assert_eq!(foundation.pins.len(), 36);
    assert!(
        foundation
            .pins
            .iter()
            .all(|p| !matches!(p.root, f::PinRoot::Unsupported { .. }))
    );
    let mut settings = profile(&c.frozen.request().declaration().machine.profile.sha256);
    settings.max_attempts = 1;
    // Explicit controlled flat-nozzle contact on the same object's current
    // stratum; other components and all other objects keep full clearance.
    settings.nozzle_tip_contact_component = Some("nozzle".into());
    let machine = l::MachineProfile::captured_q2(
        &root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &limits,
    )
    .unwrap();
    let (mut options, settings) = l::resolve_schedule_process(
        &intent,
        &foundation,
        &[],
        &[],
        &machine,
        &l::ProcessOptions::default(),
        &settings,
        &limits,
    )
    .unwrap();
    let outcome = n::schedule(&intent, &foundation, &settings, &limits, &mut budget()).unwrap();
    let scheduled = outcome
        .best
        .unwrap_or_else(|| panic!("No complete schedule: {:?}", outcome.diagnostics));
    assert_eq!(scheduled.schedule.events.len(), intent.paths.len());
    for edge in &generated.dependencies {
        let before = scheduled
            .schedule
            .events
            .iter()
            .position(|e| e.id == edge.before)
            .unwrap();
        let after = scheduled
            .schedule
            .events
            .iter()
            .position(|e| e.id == edge.after)
            .unwrap();
        assert!(
            before < after,
            "{} must precede {}",
            edge.before,
            edge.after
        );
    }
    options.native_schedule = Some(Box::new(scheduled.clone()));
    let execution = l::prepare(&scheduled.schedule, &machine, &options, &limits).unwrap();
    fs::write(
        c.dir.join("native-schedule.json"),
        serde_json::to_vec_pretty(&scheduled).unwrap(),
    )
    .unwrap();
    fs::write(
        c.dir.join("execution.json"),
        serde_json::to_vec_pretty(&execution).unwrap(),
    )
    .unwrap();
    let mut same_z_transitions = 0;
    for pair in scheduled.schedule.events.windows(2) {
        if pair[0].object_id == pair[1].object_id
            || pair[0].stratum.as_ref().unwrap().top_z_mm
                != pair[1].stratum.as_ref().unwrap().top_z_mm
        {
            continue;
        }
        let outgoing = execution
            .origins
            .iter()
            .rposition(|o| {
                o.phase == l::Phase::Deposition
                    && o.native_path.as_deref() == Some(pair[0].id.as_str())
            })
            .unwrap();
        let incoming = execution
            .origins
            .iter()
            .position(|o| {
                o.phase == l::Phase::Deposition
                    && o.native_path.as_deref() == Some(pair[1].id.as_str())
            })
            .unwrap();
        for (index, source, command) in [
            (outgoing + 1, &pair[0], "EXCLUDE_OBJECT_END"),
            (outgoing + 2, &pair[1], "EXCLUDE_OBJECT_START"),
        ] {
            assert_eq!(execution.origins[index].phase, l::Phase::ObjectBoundary);
            assert_eq!(
                execution.origins[index].native_path.as_deref(),
                Some(source.id.as_str())
            );
            assert_eq!(execution.events[index].object_id, source.object_id);
            assert!(
                execution.events[index]
                    .raw_command
                    .as_deref()
                    .unwrap()
                    .starts_with(command)
            );
        }
        assert!(
            execution.origins[outgoing + 3..incoming]
                .iter()
                .all(|o| matches!(
                    o.phase,
                    l::Phase::Wipe | l::Phase::Retract | l::Phase::Travel | l::Phase::Recover
                ))
        );
        assert!(
            execution.origins[outgoing + 3..incoming]
                .iter()
                .any(|o| o.phase == l::Phase::Travel)
        );
        same_z_transitions += 1;
    }
    assert!(
        same_z_transitions >= 2,
        "Separate model/pin auxiliaries must exercise actual same-Z object transfers"
    );
    // Every first/later-Z visit starts before its travel/recovery too. Neither
    // a preceding layer control nor outgoing retract may sit inside that range.
    for (start, o) in execution.origins.iter().enumerate().filter(|(i, o)| {
        o.phase == l::Phase::ObjectBoundary
            && execution.events[*i]
                .raw_command
                .as_deref()
                .unwrap()
                .starts_with("EXCLUDE_OBJECT_START")
    }) {
        let deposit = (start + 1..execution.origins.len())
            .find(|&i| execution.origins[i].phase == l::Phase::Deposition)
            .unwrap();
        assert_eq!(execution.origins[deposit].native_path, o.native_path);
        assert!(
            execution.origins[start + 1..deposit]
                .iter()
                .all(|o| matches!(
                    o.phase,
                    l::Phase::Wipe | l::Phase::Retract | l::Phase::Travel | l::Phase::Recover
                ))
        );
    }
    let emitted = l::emit(&execution, &limits).unwrap();
    fs::write(
        c.dir.join("sidecar.json"),
        serde_json::to_vec_pretty(&emitted.sidecar).unwrap(),
    )
    .unwrap();
    let bytes_path = c.dir.join("auxiliary-native.gcode");
    fs::write(&bytes_path, &emitted.gcode).unwrap();
    let bytes = fs::read(&bytes_path).unwrap();
    let audit = l::audit(&execution, &bytes, &emitted.sidecar, &limits).unwrap();
    assert!(audit.nominal_geometry_verified);
    let mut desired = 0.;
    let mut commanded = 0.;
    let mut count = 0;
    for (event, origin) in execution.events.iter().zip(&execution.origins) {
        if origin.phase != l::Phase::Deposition {
            continue;
        }
        let id = origin.native_path.as_ref().unwrap();
        let path = &intent.paths[id];
        if path.role != d::ExtrusionRole::Auxiliary {
            continue;
        }
        count += 1;
        assert_eq!(event.object_id.as_deref(), Some(path.object_id.as_str()));
        assert_eq!(event.extrusion_role, d::ExtrusionRole::Auxiliary);
        assert_eq!(event.material_id, Some(path.material_id.clone()));
        assert!(
            intent
                .objects
                .iter()
                .any(|o| o.id == path.object_id && o.role == d::ObjectRole::Auxiliary)
        );
        desired += event.volumes.desired_mm3.unwrap();
        commanded += event.volumes.commanded_mm3.unwrap();
    }
    assert!(count >= 8);
    assert!((desired - generated.volumes.desired_mm3.unwrap()).abs() < 1e-10);
    assert!((commanded - 0.98 * desired).abs() < 1e-10);
    // The independent reopened byte audit checks every object's emitted ranges;
    // auxiliary identities remain their own exclusion definitions/visits.
    for object in &generated.objects {
        // Name spelling is source-derived below rather than guessed here.
        let binding = execution
            .object_markers
            .bindings
            .iter()
            .find(|b| b.object.id == object.object.id)
            .unwrap();
        assert_eq!(binding.object.role, d::ObjectRole::Auxiliary);
        assert!(emitted.gcode.contains(&format!(
            "EXCLUDE_OBJECT_DEFINE NAME={}",
            binding.firmware_name
        )));
        assert!(emitted.gcode.contains(&format!(
            "EXCLUDE_OBJECT_START NAME={}",
            binding.firmware_name
        )));
    }
    // No complete part, adhesion or real Q2 head-clearance claim: FS07 uses the
    // explicitly controlled artificial head above. Model intent is first-slab.
}

#[test]
fn consistently_rehashed_auxiliary_path_material_and_proof_changes_are_rejected() {
    let c = fixture([0., 0.], false);
    let (intent, generated) = merged(&c);
    let limits = d::Limits::default();
    let id = &generated.paths[0].id;
    for mutation in 0..4 {
        let mut forged = intent.clone();
        match mutation {
            0 => {
                let path = forged.paths.get_mut(id).unwrap();
                path.points[1].0[0] += 0.01;
                let length = path
                    .points
                    .windows(2)
                    .map(|p| (p[1].0[0] - p[0].0[0]).hypot(p[1].0[1] - p[0].0[1]))
                    .sum::<f64>();
                path.desired_volume_mm3 = length * d::bead_area(&path.bead).unwrap();
            }
            1 => forged.paths.get_mut(id).unwrap().material_id = "forged-material".into(),
            2 => forged.auxiliary.as_mut().unwrap().policy.separation_mm += 0.1,
            _ => forged.auxiliary.as_mut().unwrap().generated_result_sha256 = "f".repeat(64),
        }
        forged.sha256 = forged.content_hash().unwrap();
        let e = forged
            .validate_with_budget(&limits, &mut budget())
            .unwrap_err();
        assert_ne!(
            e.code, "stale_hash",
            "Mutation {mutation} must reach semantic replay"
        );
        assert!(e.code.starts_with("auxiliary_"), "{mutation}: {e}");
    }
}

#[test]
fn forging_the_whole_generated_result_cannot_admit_a_changed_path_or_source_role() {
    let c = fixture([0., 0.], false);
    let consumers = consumers(&c);
    let limits = d::Limits::default();
    let mut generated = generate(&c, &consumers);
    generated.paths[0].object_id = "model".into();
    generated.objects[0].object.role = d::ObjectRole::FinishedModel;
    // Constructor computes the supplied whole-result hash itself. Even that
    // consistent hash cannot replace source-bound independent regeneration.
    let error =
        d::DepositionPlan::new_with_auxiliary(&consumers, &generated, &limits, &mut budget())
            .unwrap_err();
    assert!(error.code.starts_with("auxiliary_"), "{error}");
    assert!(consumers.auxiliary.is_none());
}

#[test]
fn removing_a_later_consumer_prerequisite_is_not_hidden_by_stratum_assumptions() {
    let c = fixture([0., 0.], false);
    let (mut intent, generated) = merged(&c);
    let limits = d::Limits::default();
    let edge = generated
        .dependencies
        .iter()
        .find(|e| intent.paths[&e.after].stratum.top_z_mm > 0.2)
        .unwrap();
    intent.dependencies.retain(|e| e != edge);
    intent.sha256 = intent.content_hash().unwrap();
    assert_eq!(
        intent
            .validate_with_budget(&limits, &mut budget())
            .unwrap_err()
            .code,
        "auxiliary_dependencies_changed"
    );
}

#[test]
fn auxiliary_replay_shares_cancellation_without_partial_admission() {
    let c = fixture([0., 0.], false);
    let consumers = consumers(&c);
    let generated = generate(&c, &consumers);
    let original = serde_json::to_vec(&consumers).unwrap();
    let limits = d::Limits::default();
    let mut cancelled = budget();
    cancelled.cancel();
    assert_eq!(
        d::DepositionPlan::new_with_auxiliary(&consumers, &generated, &limits, &mut cancelled)
            .unwrap_err()
            .code,
        "cancelled"
    );
    assert_eq!(serde_json::to_vec(&consumers).unwrap(), original);
}

#[test]
fn sixty_four_mib_auxiliary_admission_generates_and_classifies_under_its_declaration() {
    let c = fixture_with_memory([0., 0.], false, 64 * 1024 * 1024);
    let limits = d::Limits::default();
    let consumers = consumers(&c);
    let bounded = || p::WorkBudget::new(&c.frozen.request().declaration().resources).unwrap();
    let generated = fill::generate_auxiliary(
        &c.frozen,
        &consumers,
        &policy(fill::AuxiliaryKind::Skirt),
        &limits,
        &mut bounded(),
    )
    .unwrap();
    assert_eq!(generated.objects.len(), 2);
    assert!(!generated.paths.is_empty());
    let reference = generate(&c, &consumers);
    assert_eq!(
        serde_json::to_value(&generated).unwrap(),
        serde_json::to_value(&reference).unwrap()
    );
    let intent =
        d::DepositionPlan::new_with_auxiliary(&consumers, &generated, &limits, &mut bounded())
            .unwrap();
    intent.validate(&limits).unwrap(); // Standalone uses the unchanged 64 MiB declaration.
    let before = serde_json::to_vec(&intent).unwrap();
    let ids = intent
        .paths
        .values()
        .filter(|p| p.object_id == "model")
        .map(|p| p.id.clone())
        .collect::<Vec<_>>();
    let report = f::classify(
        &intent,
        &ids,
        &p::AccuracyPolicy::default(),
        &limits,
        &mut bounded(),
    )
    .unwrap();
    assert_eq!(report.models.len(), ids.len());
    assert!(
        report
            .models
            .iter()
            .all(|m| matches!(m.classification, f::FoundationClass::BedFounded))
    );
    assert_eq!(serde_json::to_vec(&intent).unwrap(), before);
}

#[test]
fn extra_rehashed_dependency_and_duplicate_are_not_auxiliary_provenance() {
    let c = fixture([0., 0.], false);
    let limits = d::Limits::default();
    let (intent, _) = merged(&c);
    let models: Vec<_> = intent
        .paths
        .values()
        .filter(|p| p.object_id == "designed_pins")
        .collect();
    let pair = models
        .windows(2)
        .find(|p| {
            !intent
                .dependencies
                .iter()
                .any(|e| e.before == p[0].id && e.after == p[1].id)
        })
        .unwrap();
    let mut extra = intent.clone();
    extra.dependencies.push(d::Dependency {
        before: pair[0].id.clone(),
        after: pair[1].id.clone(),
        reason: "caller-invented ordering".into(),
    });
    extra
        .dependencies
        .sort_by(|a, b| (&a.before, &a.after, &a.reason).cmp(&(&b.before, &b.after, &b.reason)));
    extra.sha256 = extra.content_hash().unwrap();
    assert_eq!(
        extra
            .validate_with_budget(&limits, &mut budget())
            .unwrap_err()
            .code,
        "auxiliary_dependencies_changed"
    );
    let mut duplicate = intent;
    duplicate
        .dependencies
        .push(duplicate.dependencies[0].clone());
    duplicate
        .dependencies
        .sort_by(|a, b| (&a.before, &a.after, &a.reason).cmp(&(&b.before, &b.after, &b.reason)));
    duplicate.sha256 = duplicate.content_hash().unwrap();
    assert_eq!(
        duplicate
            .validate_with_budget(&limits, &mut budget())
            .unwrap_err()
            .code,
        "auxiliary_dependencies_changed"
    );
}
