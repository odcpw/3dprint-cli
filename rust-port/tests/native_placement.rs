//! Complete-source rigid placement through existing native composition and physics.
//! Controlled software geometry is never measured machine/part qualification.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, lowering as l, manufacturing as m, native_placement as place,
    native_schedule as ns, native_slice as n, planar as p,
};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs13-placement-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "Retained failed native route workspace: {}",
                self.0.display()
            );
            return;
        }
        fs::remove_dir_all(&self.0).unwrap();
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
            copy(&e.path(), &dst.join(e.file_name()))
        } else {
            fs::copy(e.path(), dst.join(e.file_name())).unwrap();
        }
    }
}
fn write(path: &Path, value: &impl serde::Serialize) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}
fn box_stl_height(height: f64) -> String {
    let vertices = [
        [0., 0., 0.],
        [8., 0., 0.],
        [8., 4., 0.],
        [0., 4., 0.],
        [0., 0., height],
        [8., 0., height],
        [8., 4., height],
        [0., 4., height],
    ];
    let faces = [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [1, 2, 6],
        [1, 6, 5],
        [2, 3, 7],
        [2, 7, 6],
        [3, 0, 4],
        [3, 4, 7],
    ];
    let mut text = String::from("solid spacer\n");
    for face in faces {
        text.push_str("facet normal 0 0 0\nouter loop\n");
        for i in face {
            let [x, y, z] = vertices[i];
            writeln!(text, "vertex {x} {y} {z}").unwrap();
        }
        text.push_str("endloop\nendfacet\n");
    }
    text.push_str("endsolid spacer\n");
    text
}
fn source() -> (Temp, m::FrozenPlan) {
    source_height(0.68)
}
fn source_height(height: f64) -> (Temp, m::FrozenPlan) {
    let temp = Temp::new();
    copy(&root().join("src/manufacturing/example"), &temp.0);
    let mut request: m::PlanRequest =
        serde_json::from_slice(&fs::read(temp.0.join("request.json")).unwrap()).unwrap();
    let text = fs::read_to_string(temp.0.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        text.split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    brief["name"] = json!("analytical-spacer");
    brief["intent"] = json!(format!(
        "A complete 8 by 4 by {height} mm solid spacer; software evidence only."
    ));
    brief["requirements"] = json!([{"id":"solid-spacer","text":"Keep the complete rectangular spacer","kind":"functional","verify":"exact nominal native geometry; physical fit unmeasured"}]);
    brief["interfaces"] = json!([]);
    brief["acceptance"] = json!([]);
    brief["tolerances"]["per_interface"] = json!({});
    for (name, value) in [("x_mm", 8.), ("y_mm", 4.), ("z_mm", height)] {
        brief["envelope"][name]["value"] = json!(value);
    }
    fs::write(
        temp.0.join("brief/brief.md"),
        format!(
            "# Analytic spacer\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief = evidence::artifact(&temp.0.join("brief/brief.md")).unwrap();
    fs::write(temp.0.join("cad/spacer.stl"), box_stl_height(height)).unwrap();
    let mesh = evidence::artifact(&temp.0.join("cad/spacer.stl")).unwrap();
    let mut cad: Value =
        serde_json::from_slice(&fs::read(temp.0.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    write(
        &temp.0.join("cad/spacer-source.json"),
        &json!({"kind":"analytical-fixture","dimensions_mm":[8.,4.,height],"physical_evidence":false}),
    );
    cad["brief"] = json!(brief);
    cad["source"] = json!(evidence::artifact(&temp.0.join("cad/spacer-source.json")).unwrap());
    cad["exports"] = json!([{"format":"stl","object_name":"model","file":mesh}]);
    write(&temp.0.join("cad/spacer.cad-part.json"), &cad);
    request.source = m::WorkspaceSource::Engineered {
        brief: brief.clone(),
        cad: evidence::artifact(&temp.0.join("cad/spacer.cad-part.json")).unwrap(),
        export_index: 0,
    };
    request.family_id = "analytical-spacer".into();
    request.finished_target.geometry.artifact = mesh.clone();
    request.objects[0].geometry.artifact = mesh;
    request.finished_target.assembly_datums.clear();
    request.features = vec![m::Feature {
        id: "spacer-volume".into(),
        object_id: "model".into(),
        description: "Complete analytical spacer volume".into(),
        lineage: vec!["analytic-spacer".into()],
        mapping: m::FeatureMapping::Direct {
            geometry: request.objects[0].geometry.clone(),
            selector: m::Selector::Bounds {
                min_mm: [0., 0., 0.],
                max_mm: [8., 4., height],
            },
        },
    }];
    request.design_freedom.clear();
    request.requirements = vec![m::Requirement {
        id: "solid-spacer".into(),
        purpose: "Keep the complete rectangular spacer".into(),
        class: m::RequirementClass::HardGeometry,
        feature_ids: vec!["spacer-volume".into()],
        stage: m::AcceptanceStage::DepositedPath,
        criterion: m::Criterion::Qualitative {
            criterion: "Keep the complete rectangular spacer".into(),
        },
        evidence_method: "native nominal geometry; physical fit unmeasured".into(),
        origin: m::RequirementOrigin {
            document: brief,
            pointer: "/requirements/0".into(),
            conversation: "native-slice-software-case".into(),
        },
        qualification: None,
    }];
    let repo = root().parent().unwrap().to_path_buf();
    fs::create_dir(temp.0.join("profiles")).unwrap();
    for name in [
        "machine-q2-0.4.json",
        "process-0.16-optimal.json",
        "filament-generic-pla.json",
    ] {
        fs::copy(
            repo.join("profiles/qidi-q2").join(name),
            temp.0.join("profiles").join(name),
        )
        .unwrap();
    }
    request.machine.profile =
        evidence::artifact(&temp.0.join("profiles/machine-q2-0.4.json")).unwrap();
    request.process.profile =
        evidence::artifact(&temp.0.join("profiles/process-0.16-optimal.json")).unwrap();
    request.material.profile =
        evidence::artifact(&temp.0.join("profiles/filament-generic-pla.json")).unwrap();
    let lr = |profile, pointer: &str| m::LayerValueRef {
        profile,
        pointer: pointer.into(),
    };
    request.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: lr(m::LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: lr(m::LayerProfile::Process, "/layer_height"),
        minimum_height: lr(m::LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: lr(m::LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: true,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    request.slabs.count = 4;
    request.resources = m::ResourceBudget {
        memory_bytes: 2 * 1024 * 1024 * 1024,
        wall_time_seconds: 120,
        max_candidates: 3,
        max_input_bytes: 16 * 1024 * 1024,
    };
    let mut shift = m::IDENTITY;
    shift[0][3] = 100.;
    shift[1][3] = 100.;
    request.finished_target.geometry.part_to_plate = shift;
    request.objects[0].geometry.part_to_plate = shift;
    if let m::FeatureMapping::Direct { geometry, .. } = &mut request.features[0].mapping {
        geometry.part_to_plate = shift;
    }
    let frozen = m::freeze(&temp.0, request).unwrap();
    (temp, frozen)
}
fn scheduler_profile() -> ns::ScheduleProfile {
    let frame = ns::ComponentFrame {
        rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        translation_mm: [0.; 3],
        follows_nozzle_axis: [true; 3],
    };
    let component = |id: &str, kind, min, max| ns::HeadComponent {
        id: id.into(),
        kind,
        local_bounds: ns::BoxMm { min, max },
        frame: frame.clone(),
        uncertainty_mm: [0.; 3],
        source: "Explicit synthetic software envelope; never Q2 qualification".into(),
    };
    ns::ScheduleProfile {
        bridge_process: None,
        operating_policy: None,
        startup_occupancy: None,
        designed_tip_contact_max_z_mm: 0.,
        nozzle_tip_contact_component: None,
        envelope:ns::Envelope {
            qualification:ns::Qualification::Controlled {description:"Analytical spacer scheduling software experiment; these dimensions are not a measured Q2 envelope".into()},
            machine_profile_sha256:evidence::artifact(&root().join("../profiles/qidi-q2/machine-q2-0.4.json")).unwrap().sha256,
            components:vec![component("nozzle",ns::ComponentKind::Nozzle,[-0.1,-0.1,0.],[0.1,0.1,0.8]),
                component("heater",ns::ComponentKind::Heater,[-0.4,-0.4,1.],[0.4,0.4,2.]),
                component("shroud",ns::ComponentKind::Shroud,[-0.6,-0.6,2.],[0.6,0.6,3.]),
                component("gantry",ns::ComponentKind::Gantry,[-1.,-1.,10.],[1.,1.,11.])],
            static_obstacles:vec![],initial_occupied:vec![],nozzle_reach:ns::BoxMm {min:[0.,0.,0.],max:[270.,270.,270.]},
            raster_cell_mm:1.,max_raster_cells:100000,clearance_margin_mm:0.,deposited_uncertainty_mm:[0.;3],
        },
        motion:ns::MotionPolicy {deposition_feed_mm_s:30.,path_feed_overrides_mm_s:Default::default(),travel_feed_mm_s:100.,minimum_deposition_feed_mm_s:10.,
            max_axis_feed_mm_s:[100.,100.,15.],acceleration_mm_s2:1000.,max_axis_acceleration_mm_s2:[1000.,1000.,500.],
            max_volumetric_mm3_s:14.,square_corner_velocity_mm_s:5.,minimum_cruise_ratio:0.5,minimum_layer_time_s:0.,duration_uncertainty_fraction:0.,
            retraction:ns::Retraction{minimum_xy_travel_mm:1.,on_layer_change:true,length_mm:0.8,retract_feed_mm_s:30.,recover_feed_mm_s:30.},max_width_change_without_stop_mm:0.1},
        initial_position:d::PointMm([158.,2.5,1.]),cooling_park:d::PointMm([150.,50.,2.]),lift_heights_mm:vec![1.,2.],avoidance_xy_mm:vec![],protected_surfaces:vec![],travel_crossing_cost_s:0.,max_attempts:1,
    }
}
fn policy() -> n::NativePolicy {
    n::NativePolicy {
        schema: "3dp/native-slice-policy/1".into(),
        accuracy: p::AccuracyPolicy::default(),
        nozzle_diameter_mm: 0.4,
        wall_width_mm: 0.42,
        wall_count: 1,
        wall_spacing_mm: 0.42,
        outer_first: true,
        miter_limit: 2.,
        arc_tolerance_mm: 0.001,
        max_boundary_deviation_mm: 0.1,
        boundary_sample_step_mm: 0.01,
        fill_width_mm: 0.42,
        wall_overlap_mm: 0.07,
        fill_phase_mm: 0.07,
        overlap_check_step_mm: 0.01,
        solid: true,
        top_thickness_mm: 0.16,
        bottom_thickness_mm: 0.2,
        sparse_fraction: 0.2,
        prior_aligned_sparse: false,
        tool: 0,
        limits: d::Limits::default(),
        scheduler: scheduler_profile(),
        process: l::ProcessOptions::default(),
    }
}
fn machine() -> l::MachineProfile {
    l::MachineProfile::captured_q2(
        &root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap()
}
// Retained FS00 pin import helper, using real bounded native 3MF extraction.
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
fn retained_pins(declared_gap: f64) -> (Temp, m::FrozenPlan) {
    let dir = std::env::temp_dir().join(format!("fs06-foundation-{}", uuid::Uuid::new_v4()));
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
    brief["interfaces"] = json!([]);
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
    fs::copy(
        repo.join("assets/fslicer/pin_fixture.py"),
        dir.join("cad/pin-source.py"),
    )
    .unwrap();
    cad["source"] = json!(evidence::artifact(&dir.join("cad/pin-source.py")).unwrap());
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
    // Exact captured profile extent: 0.20 + 49 * 0.16 = 8.04 mm.
    r.slabs.count = 50;
    // Same 512 MiB envelope as the foundation tests; source-read verification
    // reserves actual worst-case documents before geometric re-derivation.
    r.resources.memory_bytes = 512 * 1024 * 1024;
    let frozen = m::freeze(&dir, r).unwrap();
    (Temp(dir), frozen)
}
fn budget() -> p::WorkBudget {
    p::WorkBudget::new(&m::ResourceBudget {
        memory_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 60,
        max_input_bytes: 8 * 1024 * 1024,
        max_candidates: 1,
    })
    .unwrap()
}

// Predeclared FS03 decimal-output allowances, shared with sim_direct's small
// cases. This full-object check never crops to a layer, feature or path subset.
fn assert_complete_native_simulation_equivalence(prepared: &n::PreparedNative, stages: &Path) {
    use std::collections::BTreeSet;
    use threedp_rs::sim_engine::{direct as x, run::SimOptions};
    const COORD_MM: f64 = 1.1e-6;
    const VOLUME_MM3: f64 = 1e-6;
    const TIME_S: f64 = 1e-5;
    const FIELD_ABS: f64 = 1e-5;
    let opts = SimOptions {
        thermal: "lumped".into(),
        ambient_c: Some(35.),
        element_mm: 0.5,
        raster_mm: 0.1,
        max_elements: 200_000,
        ..Default::default()
    };
    assert!(opts.region.is_none());
    let input = x::DirectOptions::default();
    let before = m::canonical_hash(&prepared.execution).unwrap();
    let direct = x::simulate_execution(&prepared.execution, &opts, &input).unwrap();
    let emitted =
        x::simulate_emitted(&prepared.execution, &prepared.output, &opts, &input).unwrap();
    // Existing test's immutable failure workspace keeps these exact paired
    // diagnostics if any whole-plan invariant below fails.
    write(&stages.join("fs09-direct-report.json"), &direct.report);
    write(&stages.join("fs09-emitted-report.json"), &emitted.report);
    assert_eq!(m::canonical_hash(&prepared.execution).unwrap(), before);
    assert_eq!(
        direct.report["model_input_sha256"],
        emitted.report["model_input_sha256"]
    );
    assert!(!direct.view.is_empty());
    assert_eq!(direct.view.len(), emitted.view.len());
    assert_eq!(direct.view.cls, emitted.view.cls);
    assert_eq!(direct.view.outer, emitted.view.outer);
    assert_eq!(direct.view.tool, emitted.view.tool);
    for (field, a, b, tolerance) in [
        ("x0", &direct.view.x0, &emitted.view.x0, COORD_MM),
        ("y0", &direct.view.y0, &emitted.view.y0, COORD_MM),
        ("x1", &direct.view.x1, &emitted.view.x1, COORD_MM),
        ("y1", &direct.view.y1, &emitted.view.y1, COORD_MM),
        ("z", &direct.view.z, &emitted.view.z, COORD_MM),
        (
            "height",
            &direct.view.height,
            &emitted.view.height,
            COORD_MM,
        ),
        ("width", &direct.view.width, &emitted.view.width, FIELD_ABS),
        ("area", &direct.view.area, &emitted.view.area, FIELD_ABS),
        ("time", &direct.view.t, &emitted.view.t, TIME_S),
        (
            "substrate",
            &direct.view.substrate_c,
            &emitted.view.substrate_c,
            FIELD_ABS,
        ),
        ("weld", &direct.view.weld, &emitted.view.weld, FIELD_ABS),
        (
            "support",
            &direct.view.support,
            &emitted.view.support,
            FIELD_ABS,
        ),
        ("sag", &direct.view.sag, &emitted.view.sag, FIELD_ABS),
        (
            "flow_ratio",
            &direct.view.flow_ratio,
            &emitted.view.flow_ratio,
            FIELD_ABS,
        ),
    ] {
        for (index, (x, y)) in a.iter().zip(b).enumerate() {
            assert!(
                (x - y).abs() <= tolerance,
                "whole native {field}[{index}]: {x} vs {y}, bound {tolerance}; artifacts {}",
                stages.display()
            );
        }
    }
    let expected = prepared
        .execution
        .events
        .iter()
        .zip(&prepared.execution.origins)
        .filter(|(_, o)| o.phase == l::Phase::Deposition)
        .map(|(e, _)| (e.id.clone(), e.layer))
        .collect::<BTreeSet<_>>();
    assert!(!expected.is_empty());
    let expected_layers = expected
        .iter()
        .map(|(_, layer)| *layer)
        .collect::<BTreeSet<_>>();
    assert_eq!(expected_layers.len(), prepared.sections.slabs.len());
    assert!(expected_layers.len() > 1);
    for report in [&direct.report, &emitted.report] {
        let actual = report["deposition_input"]["moves"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| {
                let id = row["origin"]["layer_source_event_id"].as_str()?;
                let layer = usize::try_from(row["origin"]["layer"].as_u64()?).unwrap();
                (row["process"]["extrusion_mm"].as_f64().unwrap_or(0.) > 0.
                    && expected.contains(&(id.to_owned(), layer)))
                .then_some((id.to_owned(), layer))
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(
            actual, expected,
            "Every original deposited event/layer must reach Engine input"
        );
        assert_eq!(report["optimizer_eligibility"]["eligible"], false);
        assert_eq!(report["execution_scope"]["complete"], false);
        assert!(
            !report["execution_scope"]["reasons"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(report["timing"]["total_time_s"].is_null());
        assert!(report["volume_accounting"]["simulated_delivered_mm3"].is_number());
    }
    for field in [
        "desired_known_mm3",
        "commanded_signed_known_mm3",
        "deposited_command_known_mm3",
        "simulated_delivered_mm3",
    ] {
        let a = direct.report["volume_accounting"][field].as_f64().unwrap();
        let b = emitted.report["volume_accounting"][field].as_f64().unwrap();
        assert!(
            (a - b).abs() <= VOLUME_MM3,
            "whole native {field}: {a} vs {b}"
        );
    }
    assert!(
        (direct.report["volume_accounting"]["desired_known_mm3"]
            .as_f64()
            .unwrap()
            - prepared.audit.desired_mm3)
            .abs()
            <= VOLUME_MM3
    );
    // Simulation cannot erase the captured-machine qualification gaps retained
    // by the whole native composition and independent final-output audit.
    assert!(!prepared.audit.complete && !prepared.audit.unresolved.is_empty());
}

fn domain(source: &m::FrozenPlan, allowed: Vec<place::BuildPose>) -> place::PlacementDomain {
    place::PlacementDomain {
        source_request_sha256: source.request_sha256().into(),
        source_plan_sha256: source.plan_sha256().into(),
        source_candidate_sha256: source.candidate_sha256().into(),
        accuracy: p::AccuracyPolicy::default(),
        machine_fixed_protected_surface_ids: Vec::new(),
        allowed,
    }
}
fn pose(turns: u8, xy: [f64; 2]) -> place::BuildPose {
    place::BuildPose {
        quarter_turns_z: turns,
        translation_xy_mm: xy,
    }
}
fn work(source: &m::FrozenPlan) -> p::WorkBudget {
    p::WorkBudget::new(&source.request().declaration().resources).unwrap()
}
// Serialized payload is inspected independently in tests. Production consumers
// use compose_placed, never acquire admission from these private JSON fields.
fn frozen_payload(placed: &place::PlacedPlan) -> m::FrozenPlan {
    serde_json::from_value(serde_json::to_value(placed).unwrap()["frozen"].clone()).unwrap()
}
fn stage_writer<'a>(path: &'a Path) -> impl FnMut(&str, &[u8]) -> n::Result<()> + 'a {
    fs::create_dir_all(path).unwrap();
    move |name, bytes| {
        fs::write(path.join(name), bytes).unwrap();
        Ok(())
    }
}
fn obstacle(id: &str, min: [f64; 3], max: [f64; 3]) -> ns::Obstacle {
    ns::Obstacle {
        id: id.into(),
        bounds: ns::BoxMm { min, max },
        uncertainty_mm: [0.; 3],
    }
}

#[test]
fn whole_spacer_rotation_fits_fixture_and_reaches_audit_and_both_physics_routes() {
    let (temp, source) = source();
    let source_bytes = serde_json::to_vec(&source).unwrap();
    let target_bytes = serde_json::to_vec(&source.request().declaration().finished_target).unwrap();
    let domain = domain(&source, vec![pose(0, [0., 0.]), pose(1, [204., 0.])]);
    let mut budget = work(&source);
    let identity = place::derive_placement(&temp.0, &source, &domain, 0, &mut budget).unwrap();
    assert_eq!(
        serde_json::to_vec(&frozen_payload(&identity)).unwrap(),
        source_bytes
    );
    let moved = place::derive_placement(&temp.0, &source, &domain, 1, &mut budget).unwrap();
    let frozen = frozen_payload(&moved);
    assert_eq!(
        serde_json::to_vec(&frozen.request().declaration().finished_target).unwrap(),
        target_bytes
    );
    assert_eq!(frozen.plan().target_sha256(), source.plan().target_sha256());
    assert_eq!(
        frozen.request().source_binding(),
        source.request().source_binding()
    );
    assert_ne!(frozen.candidate_sha256(), source.candidate_sha256());
    assert_eq!(
        frozen.request().declaration().objects[0]
            .geometry
            .part_to_plate,
        [
            [0., -1., 0., 104.],
            [1., 0., 0., 100.],
            [0., 0., 1., 0.],
            [0., 0., 0., 1.]
        ]
    );
    // Old complete spacer spans X100..108; the rotated complete spacer spans
    // X100..104. The actual fixed fixture occupies X105..109, unchanged in frame.
    let mut configured = policy();
    configured
        .scheduler
        .envelope
        .static_obstacles
        .push(obstacle("fixed-fixture", [105., 99., 0.], [109., 110., 4.]));
    let old_failure = place::compose_placed(
        &temp.0,
        &source,
        &domain,
        &identity,
        &configured,
        &machine(),
        &mut budget,
        stage_writer(&temp.0.join("identity-blocked")),
    )
    .err()
    .expect("Actual original whole route must collide");
    assert_eq!(
        old_failure.code, "native_schedule_incomplete",
        "{old_failure}"
    );
    let stages = temp.0.join("placed-complete");
    let prepared = place::compose_placed(
        &temp.0,
        &source,
        &domain,
        &moved,
        &configured,
        &machine(),
        &mut budget,
        stage_writer(&stages),
    )
    .unwrap();
    assert_eq!(prepared.sections.slabs.len(), 4);
    assert_eq!(prepared.sections.source_extents[0].top_mm, 0.68);
    assert_eq!(prepared.sections.objects.len(), 1);
    assert_eq!(prepared.sections.objects[0].len(), 4);
    assert_eq!(prepared.intent.manufacturing, frozen);
    assert!(prepared.audit.nominal_geometry_verified);
    assert_eq!(prepared.quality.len(), 4);
    assert!(prepared.quality.iter().all(|row| row.accepted));
    assert!(
        prepared
            .quality
            .iter()
            .flat_map(|row| &row.strict_fills)
            .any(|fill| !fill.complete_nominal_solid
                && fill.unfilled_regions > 0
                && fill.nominal_residual_within_frozen_bounds)
    );
    let retained_quality: serde_json::Value =
        serde_json::from_slice(&std::fs::read(stages.join("quality.json")).unwrap()).unwrap();
    assert_eq!(
        retained_quality,
        serde_json::to_value(&prepared.quality).unwrap()
    );
    assert!(!prepared.gates.iter().any(|g| matches!(
        g.code.as_str(),
        "foundation_unclassified" | "incomplete_solid" | "final_layer_adjusted"
    )));
    let best = prepared.scheduled.best.as_ref().unwrap();
    assert_eq!(best.candidate_sha256, frozen.candidate_sha256());
    assert!(best.nominal_duration_s > 0.);
    assert_eq!(
        best.profile.envelope.static_obstacles,
        configured.scheduler.envelope.static_obstacles
    );
    assert_eq!(
        best.profile.initial_position,
        configured.scheduler.initial_position
    );
    assert_eq!(best.profile.cooling_park, configured.scheduler.cooling_park);
    assert_eq!(
        best.profile.avoidance_xy_mm,
        configured.scheduler.avoidance_xy_mm
    );
    assert!(!best.unresolved.is_empty());
    assert_eq!(
        prepared.audit.gcode_sha256,
        evidence::digest_bytes(prepared.output.gcode.as_bytes())
    );
    assert_complete_native_simulation_equivalence(&prepared, &stages);
    assert_eq!(serde_json::to_vec(&source).unwrap(), source_bytes);
    // Regenerate another complete source pose; no old native products or old
    // process state are reused. Stale emitted attribution must be refused.
    let stages = temp.0.join("identity-clear-complete");
    let original = place::compose_placed(
        &temp.0,
        &source,
        &domain,
        &identity,
        &policy(),
        &machine(),
        &mut budget,
        stage_writer(&stages),
    )
    .unwrap();
    assert_complete_native_simulation_equivalence(&original, &stages);
    assert_ne!(original.intent.sha256, prepared.intent.sha256);
    assert_ne!(
        original.scheduled.best.as_ref().unwrap().sha256,
        best.sha256
    );
    assert!(
        threedp_rs::sim_engine::direct::prepare_emitted(
            &prepared.execution,
            &original.output,
            &Default::default()
        )
        .is_err()
    );
}

#[test]
fn whole_retained_model_and_pin_move_together_without_changing_source_or_contacts() {
    let (temp, source) = retained_pins(0.24);
    let before = serde_json::to_vec(&source).unwrap();
    let mesh_bytes: Vec<_> = source
        .candidate()
        .objects()
        .iter()
        .map(|o| fs::read(&o.geometry.artifact.path).unwrap())
        .collect();
    let domain = domain(&source, vec![pose(1, [216., 0.])]);
    let mut budget = work(&source);
    let placed = place::derive_placement(&temp.0, &source, &domain, 0, &mut budget).unwrap();
    place::verify_placement(&temp.0, &source, &domain, &placed, &mut budget).unwrap();
    let frozen = frozen_payload(&placed);
    assert_eq!(frozen.request().declaration().objects.len(), 2);
    assert_eq!(
        frozen.request().declaration().finished_target,
        source.request().declaration().finished_target
    );
    assert_eq!(
        frozen.request().source_binding(),
        source.request().source_binding()
    );
    assert_eq!(frozen.request().unresolved(), source.request().unresolved());
    let mut restored = frozen.request().declaration().clone();
    for (old, new) in source
        .candidate()
        .objects()
        .iter()
        .zip(&mut restored.objects)
    {
        assert_eq!(
            new.geometry.part_to_plate,
            [
                [0., -1., 0., 216.],
                [1., 0., 0., 0.],
                [0., 0., 1., 0.],
                [0., 0., 0., 1.]
            ]
        );
        new.geometry.part_to_plate = old.geometry.part_to_plate;
    }
    for (old, new) in source
        .request()
        .declaration()
        .features
        .iter()
        .zip(&mut restored.features)
    {
        if let (
            m::FeatureMapping::Direct { geometry: a, .. },
            m::FeatureMapping::Direct { geometry: b, .. },
        ) = (&old.mapping, &mut new.mapping)
        {
            b.part_to_plate = a.part_to_plate;
        }
    }
    assert_eq!(&restored, source.request().declaration());
    let sections = p::section_plan_with_policy(
        &frozen,
        &domain.accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        &mut budget,
    )
    .unwrap();
    let original = p::section_plan_with_policy(
        &source,
        &domain.accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        &mut budget,
    )
    .unwrap();
    assert_eq!(sections.slabs, original.slabs);
    assert_eq!(sections.slabs.len(), 51);
    assert_eq!(sections.source_extents, original.source_extents);
    let old = original.contact_layer_recipe.as_ref().unwrap();
    let new = sections.contact_layer_recipe.as_ref().unwrap();
    assert_eq!(old.base_count, new.base_count);
    assert_eq!(old.derived_count, new.derived_count);
    assert_eq!(old.inserted_planes, new.inserted_planes);
    assert_eq!(old.contacts.len(), new.contacts.len());
    for (old, new) in old.contacts.iter().zip(&new.contacts) {
        assert_eq!(old.contact, new.contact);
        assert_eq!(old.pin_faces, new.pin_faces);
        assert_eq!(old.model_faces, new.model_faces);
        assert_eq!(old.pin_top_mm.to_bits(), new.pin_top_mm.to_bits());
        assert_eq!(old.model_bottom_mm.to_bits(), new.model_bottom_mm.to_bits());
        assert_eq!(old.gap_ticks, new.gap_ticks);
    }
    for (o, bytes) in source.candidate().objects().iter().zip(mesh_bytes) {
        assert_eq!(fs::read(&o.geometry.artifact.path).unwrap(), bytes);
    }
    assert_eq!(serde_json::to_vec(&source).unwrap(), before);
    // Independently construct the real invalid declaration: moving just the
    // object without its Direct feature frame must fail normal FS01 validation.
    let mut invalid = source.request().declaration().clone();
    invalid.objects[1].geometry.part_to_plate[0][3] = 1.;
    assert_eq!(
        m::freeze(&temp.0, invalid).unwrap_err().code,
        "transform_mismatch"
    );
    let mut planted = serde_json::to_value(&placed).unwrap();
    planted["frozen"]["request"]["declaration"]["objects"][1]["geometry"]["part_to_plate"][0][3] =
        json!(215.);
    let planted: place::PlacedPlan = serde_json::from_value(planted).unwrap();
    assert_eq!(
        place::verify_placement(&temp.0, &source, &domain, &planted, &mut budget)
            .unwrap_err()
            .code,
        "stale_hash"
    );
}

#[test]
fn rejects_unlisted_offgrid_stale_target_and_unframed_placement() {
    let (temp, source) = source();
    let good = domain(&source, vec![pose(1, [204., 0.])]);
    let placed = place::derive_placement(&temp.0, &source, &good, 0, &mut work(&source)).unwrap();
    for changed in [
        domain(&source, vec![]),
        domain(&source, vec![pose(0, [0., 0.]), pose(0, [-0., 0.])]),
        domain(&source, vec![pose(0, [0.; 2]); 4]),
        domain(&source, vec![pose(4, [0., 0.])]),
        domain(&source, vec![pose(0, [0.000005, 0.])]),
        domain(&source, vec![pose(0, [f64::NAN, 0.])]),
    ] {
        assert_eq!(
            place::derive_placement(&temp.0, &source, &changed, 0, &mut work(&source))
                .unwrap_err()
                .code,
            "placement_domain"
        );
    }
    assert_eq!(
        place::derive_placement(&temp.0, &source, &good, 1, &mut work(&source))
            .unwrap_err()
            .code,
        "placement_domain"
    );
    for field in [
        "source_request_sha256",
        "source_plan_sha256",
        "source_candidate_sha256",
    ] {
        let mut changed = serde_json::to_value(&good).unwrap();
        changed[field] = json!("0".repeat(64));
        let changed = serde_json::from_value(changed).unwrap();
        assert_eq!(
            place::derive_placement(&temp.0, &source, &changed, 0, &mut work(&source))
                .unwrap_err()
                .code,
            "stale_hash"
        );
    }
    let mut planted = serde_json::to_value(&placed).unwrap();
    planted["frozen"]["request"]["declaration"]["finished_target"]["geometry"]["part_to_plate"]
        [0][3] = json!(104.);
    let planted = serde_json::from_value(planted).unwrap();
    assert_eq!(
        place::verify_placement(&temp.0, &source, &good, &planted, &mut work(&source))
            .unwrap_err()
            .code,
        "stale_hash"
    );
    let mut configured = policy();
    configured.scheduler.protected_surfaces.push(obstacle(
        "unframed",
        [200., 200., 0.],
        [201., 201., 1.],
    ));
    let mut wrote = false;
    assert_eq!(
        place::compose_placed(
            &temp.0,
            &source,
            &good,
            &placed,
            &configured,
            &machine(),
            &mut work(&source),
            |_, _| {
                wrote = true;
                Ok(())
            }
        )
        .err()
        .unwrap()
        .code,
        "placement_domain"
    );
    assert!(!wrote);
    let mut acknowledged = good.clone();
    acknowledged
        .machine_fixed_protected_surface_ids
        .push("unframed".into());
    let placed =
        place::derive_placement(&temp.0, &source, &acknowledged, 0, &mut work(&source)).unwrap();
    let result = place::compose_placed(
        &temp.0,
        &source,
        &acknowledged,
        &placed,
        &configured,
        &machine(),
        &mut work(&source),
        stage_writer(&temp.0.join("fixed-protection")),
    )
    .unwrap();
    assert_eq!(
        result.scheduled.best.unwrap().profile.protected_surfaces,
        configured.scheduler.protected_surfaces
    );
    let mut cancelled = work(&source);
    cancelled.cancel();
    assert_eq!(
        place::derive_placement(&temp.0, &source, &good, 0, &mut cancelled)
            .unwrap_err()
            .code,
        "cancelled"
    );
}

#[test]
fn exact_placed_routes_refuse_shroud_gantry_bed_and_reach_adverses() {
    let (temp, source) = source();
    let allowed = domain(&source, vec![pose(1, [204., 0.]), pose(0, [168., 0.])]);
    let placed =
        place::derive_placement(&temp.0, &source, &allowed, 0, &mut work(&source)).unwrap();
    for (id, min_z, max_z) in [("shroud-only", 2.2, 3.), ("gantry-only", 10.2, 11.)] {
        let mut configured = policy();
        let barrier = obstacle(id, [104.3, 99., min_z], [104.5, 110., max_z]);
        configured
            .scheduler
            .envelope
            .static_obstacles
            .push(barrier.clone());
        let start = d::PointMm([103.79, 100.21, 0.2]);
        let end = d::PointMm([103.79, 107.79, 0.2]);
        let witnesses = ns::check_motion(
            &configured.scheduler.envelope,
            &[],
            &[],
            start,
            end,
            false,
            &mut work(&source),
        )
        .unwrap();
        assert!(witnesses.iter().any(|w| w.component == "nozzle" && w.clear));
        assert!(
            witnesses
                .iter()
                .any(|w| w.component == id.split('-').next().unwrap() && !w.clear)
        );
        let failure = place::compose_placed(
            &temp.0,
            &source,
            &allowed,
            &placed,
            &configured,
            &machine(),
            &mut work(&source),
            stage_writer(&temp.0.join(id)),
        )
        .err()
        .unwrap();
        assert_eq!(failure.code, "native_schedule_incomplete", "{failure}");
    }
    let outside =
        place::derive_placement(&temp.0, &source, &allowed, 1, &mut work(&source)).unwrap();
    let failure = place::compose_placed(
        &temp.0,
        &source,
        &allowed,
        &outside,
        &policy(),
        &machine(),
        &mut work(&source),
        stage_writer(&temp.0.join("bed-outside")),
    )
    .err()
    .unwrap();
    assert_eq!(failure.code, "unsupported_foundation", "{failure}");
    let mut narrow = policy();
    narrow.scheduler.envelope.nozzle_reach.max[1] = 106.;
    let failure = place::compose_placed(
        &temp.0,
        &source,
        &allowed,
        &placed,
        &narrow,
        &machine(),
        &mut work(&source),
        stage_writer(&temp.0.join("reach")),
    )
    .err()
    .unwrap();
    assert_eq!(failure.code, "native_schedule_incomplete", "{failure}");
}
