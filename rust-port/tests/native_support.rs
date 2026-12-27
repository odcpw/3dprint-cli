//! Whole retained shelf source plus actual native template-generated bed pins.
//! Original full-route acceptance remains independent; no external engines.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, lowering as l, manufacturing as m, native_foundation as f,
    native_schedule as ns, native_slice as n, native_support as s, planar as p,
};
struct Temp(PathBuf);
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
impl Temp {
    fn retain_requested_evidence(&self) {
        let Some(root) = std::env::var_os("FSLICER_SUPPORT_EVIDENCE_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        assert!(
            !root.starts_with(self.0.canonicalize().unwrap()),
            "Evidence directory must be outside the test workspace"
        );
        let destination = root.join(self.0.file_name().unwrap());
        fs::create_dir(&destination).unwrap();
        copy(&self.0, &destination);
        eprintln!(
            "Retained requested support evidence: {}",
            destination.display()
        );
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
        operating_policy: None,
        bridge_process: None,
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
    shelf_fixture(declared_gap, false, false)
}
// A separately authored complete shelf. The retained original source is never
// cropped: it remains a separate over-cap regression and supplies the exact pin.
fn small_shelf() -> (Temp, m::FrozenPlan) {
    shelf_fixture(0.24, true, false)
}
fn small_shelf_with_lower_lip() -> (Temp, m::FrozenPlan) {
    shelf_fixture(0.24, true, true)
}
fn shelf_fixture(declared_gap: f64, small: bool, lower_lip: bool) -> (Temp, m::FrozenPlan) {
    let dir = std::env::temp_dir().join(format!("fs12-native-support-{}", uuid::Uuid::new_v4()));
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
    let template_geometry = geometry.clone();
    let geometry = if small {
        let lo = [109.28, 101.76, 6.04];
        let hi = [116., 106.24, 6.20];
        let mut vertices = vec![
            [lo[0], lo[1], lo[2]],
            [hi[0], lo[1], lo[2]],
            [hi[0], hi[1], lo[2]],
            [lo[0], hi[1], lo[2]],
            [lo[0], lo[1], hi[2]],
            [hi[0], lo[1], hi[2]],
            [hi[0], hi[1], hi[2]],
            [lo[0], hi[1], hi[2]],
        ];
        let mut faces = vec![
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
        if lower_lip {
            // One closed extruded stepped shelf, with a lip outside the pin's
            // body but inside its .24 mm XY margin. The lip's bottom is 5.96,
            // strictly inside the intended [5.8, 6.04) open air-gap column.
            let xz = [
                [109.28, 5.96],
                [109.4, 5.96],
                [109.4, 6.04],
                [116., 6.04],
                [116., 6.20],
                [109.28, 6.20],
            ];
            vertices = [lo[1], hi[1]]
                .into_iter()
                .flat_map(|y| xz.map(|[x, z]| [x, y, z]))
                .collect();
            let front = [[0, 1, 2], [0, 2, 5], [2, 3, 4], [2, 4, 5]];
            faces = front.to_vec();
            faces.extend(front.map(|[a, b, c]| [a + 6, c + 6, b + 6]));
            for i in 0..6 {
                let j = (i + 1) % 6;
                faces.extend([[i, i + 6, j + 6], [i, j + 6, j]]);
            }
        }
        let mut stl = String::from("solid small_shelf\n");
        for face in faces {
            stl.push_str("facet normal 0 0 0\nouter loop\n");
            for i in face {
                let [x, y, z] = vertices[i];
                writeln!(stl, "vertex {x} {y} {z}").unwrap();
            }
            stl.push_str("endloop\nendfacet\n");
        }
        stl.push_str("endsolid small_shelf\n");
        let path = dir.join("cad/small-shelf.stl");
        fs::write(&path, stl).unwrap();
        m::Geometry {
            artifact: evidence::artifact(&path).unwrap(),
            ..geometry
        }
    } else {
        geometry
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
    brief["name"] = json!(if small {
        "small-shelf-native-support"
    } else {
        "designed-pin-foundation"
    });
    brief["intent"] = json!(
        "Analytic nominal deposition on the retained FS00 designed-pin geometry; no physical qualification."
    );
    brief["interfaces"] = json!([]);
    brief["acceptance"] = json!([]);
    brief["tolerances"]["per_interface"] = json!({});
    brief["requirements"] = json!([{"id":"contact-intent","text":text,"kind":"functional","verify":"nominal geometry only; process and physical outcome unresolved"}]);
    let dimensions = if small {
        [
            ("x_mm", 6.72),
            ("y_mm", 4.48),
            ("z_mm", if lower_lip { 0.24 } else { 0.16 }),
        ]
    } else {
        [("x_mm", 16.), ("y_mm", 8.), ("z_mm", 8.04)]
    };
    for (field, value) in dimensions {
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
    if small {
        // Exact test source authored the complete mesh; this is explicitly
        // software fixture provenance, never a fabricated CAD-engine result.
        fs::copy(
            root().join("tests/native_support.rs"),
            dir.join("cad/small-shelf-author.rs"),
        )
        .unwrap();
        cad["source"] = json!(evidence::artifact(&dir.join("cad/small-shelf-author.rs")).unwrap());
        cad["notes"] = json!(
            "Complete independent analytical shelf authored by this Rust test; CAD engine was not executed; no physical qualification."
        );
    }
    cad["exports"] = json!([{"format":if small {"stl"} else {"3mf"},"object_name":"model","file":geometry.artifact}]);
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
        geometry: template_geometry,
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
    r.features.push(feature(
        "keep-off-upright",
        "model",
        &geometry,
        [100., 100., 0.],
        [104., 108., 8.04],
    ));
    r.features.push(feature(
        "keep-off-bed-access",
        "model",
        &geometry,
        [104.5, 100., 0.],
        [106.75, 104.5, 5.8],
    ));
    r.features.push(feature(
        "all-shelf-construction-exclusion",
        "model",
        &geometry,
        [104., 100., 0.],
        [116., 108., 6.04],
    ));
    r.features.push(feature(
        "keep-off-contact-only",
        "model",
        &geometry,
        [109.28, 101.76, 6.04],
        [116., 106.24, 6.05],
    ));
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
    r.slabs.count = if small { 39 } else { 50 };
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
        max_input_bytes: 1024 * 1024,
        max_candidates: 1,
    })
    .unwrap()
}

fn stages(frozen: &m::FrozenPlan, directory: &Path) -> (d::DepositionPlan, f::FoundationReport) {
    fs::create_dir(directory).unwrap();
    let result = n::compose(
        frozen,
        &policy(),
        &machine(),
        &mut budget(),
        |name, bytes| {
            fs::write(directory.join(name), bytes).unwrap();
            Ok(())
        },
    );
    assert!(
        directory.join("foundation.json").is_file(),
        "Whole native stages stopped before actual foundation: {:?}; retained {}",
        result.as_ref().err(),
        directory.display()
    );
    let intent = serde_json::from_slice(&fs::read(directory.join("intent.json")).unwrap()).unwrap();
    let report =
        serde_json::from_slice(&fs::read(directory.join("foundation.json")).unwrap()).unwrap();
    (intent, report)
}
fn generation_policy(intent: &d::DepositionPlan, report: &f::FoundationReport) -> s::BedPinPolicy {
    let ids: Vec<_> = report
        .models
        .iter()
        .filter(|w| matches!(w.classification, f::FoundationClass::Unsupported { .. }))
        .filter(|w| {
            let path = &intent.paths[&w.path_id];
            let q = p::Quantizer::new(&report.policy.accuracy).unwrap();
            q.tick(path.stratum.top_z_mm).unwrap() - q.tick(path.bead.height_mm).unwrap()
                == q.tick(6.04).unwrap()
        })
        .map(|w| w.path_id.clone())
        .collect();
    assert!(
        !ids.is_empty(),
        "Retain actual whole shelf demand; do not substitute fixture strokes"
    );
    s::BedPinPolicy {
        template_object: "designed_pins".into(),
        template_contact_feature: "pin-tip".into(),
        demand_path_ids: ids,
        keep_off_features: vec!["keep-off-upright".into(), "keep-off-bed-access".into()],
        accuracy: report.policy.accuracy.clone(),
        body_separation_mm: 0.24,
        max_positions: 128,
        max_pins: 8,
    }
}
fn reseal(value: &mut Value) {
    let request = m::canonical_hash(&value["request"]).unwrap();
    value["request_sha256"] = json!(request);
    value["plan"]["request_sha256"] = value["request_sha256"].clone();
    value["plan"]["target_sha256"] =
        json!(m::canonical_hash(&value["request"]["declaration"]["finished_target"]).unwrap());
    value["plan_sha256"] = json!(m::canonical_hash(&value["plan"]).unwrap());
    value["candidate"]["plan_sha256"] = value["plan_sha256"].clone();
    value["candidate"]["target_sha256"] = value["plan"]["target_sha256"].clone();
    value["candidate"]["objects"] = value["request"]["declaration"]["objects"].clone();
    value["candidate_sha256"] = json!(m::canonical_hash(&value["candidate"]).unwrap());
}

#[test]
fn complete_retained_shelf_artifacts_refuse_original_one_mib_cap() {
    let (temp, parent) = retained_pins(0.24);
    let original_bytes = serde_json::to_vec(&parent).unwrap();
    let (intent, report) = stages(&parent, &temp.0.join("retained-native-stages"));
    assert!(intent.paths.len() > 1000);
    assert!(
        report
            .models
            .iter()
            .any(|m| matches!(m.classification, f::FoundationClass::Unsupported { .. }))
    );
    let original_intent =
        evidence::artifact(&temp.0.join("retained-native-stages/intent.json")).unwrap();
    let original_foundation =
        evidence::artifact(&temp.0.join("retained-native-stages/foundation.json")).unwrap();
    let sizes = [
        fs::metadata(&original_intent.path).unwrap().len(),
        fs::metadata(&original_foundation.path).unwrap().len(),
    ];
    let bytes = sizes.iter().sum::<u64>();
    let limits = d::Limits::default();
    assert!(
        sizes
            .iter()
            .all(|n| *n < limits.max_document_bytes.min(limits.max_input_bytes)),
        "The document-size ceiling must admit both original artifacts"
    );
    assert!(bytes > parent.request().declaration().resources.max_input_bytes);
    let rejected = s::prepare_bed_pins(
        &original_intent,
        &original_foundation,
        &generation_policy(&intent, &report),
        &limits,
        &mut budget(),
    )
    .unwrap_err();
    assert_eq!(rejected.code, "resource_budget");
    assert_eq!(
        rejected.message, "Geometry input/expanded XML exceeds remaining byte allowance.",
        "Refusal must come from the unchanged aggregate caller input cap"
    );
    assert_eq!(serde_json::to_vec(&parent).unwrap(), original_bytes);
    assert!(!temp.0.join("native-support-candidate").exists());
    // Emit evidence before optional root-owned retention; ordinary passing
    // runs clean up their complete workspace.
    write(
        &temp.0.join("support-budget-refusal.json"),
        &json!({"intent":original_intent,
        "foundation":original_foundation,"artifact_bytes":bytes,"input_cap":1024*1024,
        "error_code":rejected.code,"error_message":rejected.message,
        "scope":"original whole shelf remains unsupported"}),
    );
    temp.retain_requested_evidence();
}

#[test]
fn complete_stepped_source_zero_wall_residual_replays_and_forged_clone_refuses() {
    use threedp_rs::{fill, walls};

    let (temp, parent) = small_shelf_with_lower_lip();
    let original = serde_json::to_vec(&parent).unwrap();
    let policy = policy();
    let mut work = budget();
    let sections = p::section_plan_with_policy(
        &parent,
        &policy.accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        &mut work,
    )
    .unwrap();
    let walls = walls::generate_walls(
        &parent,
        &sections,
        &policy.walls(),
        &policy.limits,
        &mut work,
    )
    .unwrap();
    let evidence_dir = temp.0.join("zero-wall-replay");
    fs::create_dir(&evidence_dir).unwrap();
    write(&evidence_dir.join("sections.json"), &sections);
    write(&evidence_dir.join("walls.json"), &walls);

    let q = p::Quantizer::new(&policy.accuracy).unwrap();
    let model = sections
        .objects
        .iter()
        .find(|stack| stack[0].object.id == "model")
        .unwrap();
    let inputs: Vec<_> = model
        .iter()
        .map(|section| fill::LayerInput {
            section,
            walls: walls
                .layers
                .iter()
                .find(|wall| wall.object_id == "model" && wall.slab == section.slab)
                .unwrap(),
        })
        .collect();
    let lip = inputs
        .iter()
        .find(|input| {
            input.section.slab.bottom == q.tick(5.96).unwrap()
                && input.section.slab.top == q.tick(6.04).unwrap()
        })
        .unwrap();
    assert_eq!(lip.section.polygons.regions.len(), 1);
    assert!(lip.walls.paths.is_empty());
    assert!(lip.walls.coverage.regions.is_empty());
    assert!(walls.deposition.is_none());
    for code in ["first_wall_topology_loss", "width_does_not_fit"] {
        assert!(lip.walls.unresolved.iter().any(|issue| issue.code == code));
    }
    let mut domain = lip.section.polygons.clone();
    domain.boundary_error_bound_mm = domain
        .boundary_error_bound_mm
        .max(lip.section.numerical_error_bound_mm);
    let expected = domain
        .boolean(
            &lip.walls.coverage,
            p::BooleanOp::Difference,
            &policy.accuracy,
            &mut work,
        )
        .unwrap();
    assert_eq!(expected.polygons.regions, domain.regions);
    assert_eq!(lip.walls.unresolved_geometry, domain);
    assert_ne!(expected.polygons, domain);
    assert_eq!(lip.walls.residual_interior, expected.polygons);
    assert_eq!(
        serde_json::to_value(&lip.walls.generated_topology["residual_difference"]).unwrap(),
        serde_json::to_value(&expected.generated_topology).unwrap()
    );
    assert!(
        lip.walls.numerical_error_bound_mm >= lip.walls.residual_interior.boundary_error_bound_mm
    );
    let shell = fill::ShellPolicy {
        top_thickness_mm: policy.top_thickness_mm,
        bottom_thickness_mm: policy.bottom_thickness_mm,
        accuracy: policy.accuracy.clone(),
    };
    let surfaces = fill::classify_surfaces(&inputs, &shell, &mut work).unwrap();
    assert_eq!(surfaces.layers.len(), model.len());
    write(&evidence_dir.join("surfaces.json"), &surfaces);

    // The original 0.07 mm request must still be refused by the unchanged
    // classic-spacing gate for this real zero-wall lip slab. Native composition
    // may use only a stricter, explicit zero-reach slab policy here.
    let domains = surfaces
        .layers
        .iter()
        .find(|domains| domains.slab == lip.section.slab)
        .unwrap();
    assert!(!domains.bottom.regions.is_empty());
    let (_, features) = d::manufacturing_bindings(&parent, &policy.limits).unwrap();
    let overlap = fill::fill_region(
        *lip,
        &domains.bottom,
        fill::FillKind::Bottom,
        &features,
        &policy.fill(lip.section.slab.index),
        &mut work,
    )
    .unwrap_err();
    assert_eq!(overlap.code, "fill_overlap_policy");
    assert!(overlap.message.contains("cap 0 mm"));

    // Reproduce the faulty producer output using a real generated wall product.
    // Identical polygons without the actual difference's error record must
    // still fail FS06's exact check; the wall-fit gate remains separate.
    let mut forged = lip.walls.clone();
    forged.residual_interior = domain;
    let forged_inputs: Vec<_> = inputs
        .iter()
        .map(|input| fill::LayerInput {
            section: input.section,
            walls: if input.section.slab == lip.section.slab {
                &forged
            } else {
                input.walls
            },
        })
        .collect();
    let rejected = fill::classify_surfaces(&forged_inputs, &shell, &mut work).unwrap_err();
    assert_eq!(rejected.code, "fill_residual_changed");
    write(&evidence_dir.join("forged-residual-layer.json"), &forged);
    write(
        &evidence_dir.join("refusal.json"),
        &json!({"code":rejected.code,"message":rejected.message,
            "scope":"Residual replay consistency only; thin-width gate retained"}),
    );
    assert_eq!(serde_json::to_vec(&parent).unwrap(), original);
    temp.retain_requested_evidence();
}

#[test]
fn complete_small_stepped_shelf_refuses_lip_inside_open_air_gap_column() {
    let (temp, parent) = small_shelf_with_lower_lip();
    let original_bytes = serde_json::to_vec(&parent).unwrap();
    let model = p::load_object(
        &parent.request().declaration().objects[0],
        &parent.request().declaration().features,
        &p::AccuracyPolicy::default(),
        &mut budget(),
    )
    .unwrap();
    assert_eq!(
        model.bounds_mm,
        [[109.28, 101.76, 5.96], [116., 106.24, 6.2]]
    );
    assert_eq!(model.triangles().len(), 20);
    let (intent, report) = stages(&parent, &temp.0.join("stepped-native-stages"));
    let a = evidence::artifact(&temp.0.join("stepped-native-stages/intent.json")).unwrap();
    let z = evidence::artifact(&temp.0.join("stepped-native-stages/foundation.json")).unwrap();
    assert!(
        fs::metadata(&a.path).unwrap().len() + fs::metadata(&z.path).unwrap().len() < 1024 * 1024
    );
    let construction = generation_policy(&intent, &report);

    // Paired complete source: the same shelf without its lower lip must admit
    // a real candidate under the same numeric search/body/contact constraints.
    let (control_temp, control) = small_shelf();
    let control_bytes = serde_json::to_vec(&control).unwrap();
    let request = parent.request().declaration();
    let control_request = control.request().declaration();
    assert_eq!(control_request.resources, request.resources);
    assert_eq!(control_request.resources.max_input_bytes, 1024 * 1024);
    assert_eq!(control_request.resources.memory_bytes, 512 * 1024 * 1024);
    assert_eq!(control_request.layer_policy, request.layer_policy);
    assert_eq!(control_request.slabs, request.slabs);
    assert_eq!(
        control.request().mapped_bounds(),
        parent.request().mapped_bounds()
    );
    let pin = &request.objects[1];
    let control_pin = &control_request.objects[1];
    assert_eq!(
        control_pin.geometry.artifact.sha256,
        pin.geometry.artifact.sha256
    );
    assert_eq!(
        control_pin.geometry.source_to_part,
        pin.geometry.source_to_part
    );
    assert_eq!(
        control_pin.geometry.part_to_plate,
        pin.geometry.part_to_plate
    );
    assert_eq!(control_pin.pin_contacts, pin.pin_contacts);
    assert_eq!(control_pin.pin_contacts[0].gap_mm, 0.24);
    let control_mesh = p::load_object(
        &control_request.objects[0],
        &control_request.features,
        &construction.accuracy,
        &mut budget(),
    )
    .unwrap();
    assert_eq!(control_mesh.bounds_mm[0][..2], model.bounds_mm[0][..2]);
    assert_eq!(control_mesh.bounds_mm[1], model.bounds_mm[1]);
    assert_eq!(control_mesh.bounds_mm[0][2], 6.04);
    let directory = control_temp.0.join("no-lip-native-stages");
    let (control_intent, control_report) = stages(&control, &directory);
    let control_a = evidence::artifact(&directory.join("intent.json")).unwrap();
    let control_z = evidence::artifact(&directory.join("foundation.json")).unwrap();
    assert!(
        fs::metadata(&control_a.path).unwrap().len() + fs::metadata(&control_z.path).unwrap().len()
            < 1024 * 1024
    );
    let control_policy = generation_policy(&control_intent, &control_report);
    assert_eq!(control_report.bed, report.bed);
    assert_eq!(control_report.policy, report.policy);
    // Demand IDs belong to each actual source. Compare every other policy
    // field without substituting either source's IDs into the producer call.
    let mut comparable = control_policy.clone();
    comparable
        .demand_path_ids
        .clone_from(&construction.demand_path_ids);
    assert_eq!(comparable, construction);
    let q = p::Quantizer::new(&construction.accuracy).unwrap();
    let demand_region = |plan: &d::DepositionPlan, policy: &s::BedPinPolicy| {
        let mut bounds = [[i64::MAX; 2], [i64::MIN; 2]];
        for id in &policy.demand_path_ids {
            let path = &plan.paths[id];
            assert_eq!(
                q.tick(path.stratum.top_z_mm).unwrap() - q.tick(path.bead.height_mm).unwrap(),
                q.tick(6.04).unwrap()
            );
            for point in &path.points {
                for axis in 0..2 {
                    bounds[0][axis] = bounds[0][axis]
                        .min(q.tick(point.0[axis] - path.bead.width_mm / 2.).unwrap());
                    bounds[1][axis] = bounds[1][axis]
                        .max(q.tick(point.0[axis] + path.bead.width_mm / 2.).unwrap());
                }
            }
        }
        bounds
    };
    let region = demand_region(&intent, &construction);
    assert_eq!(demand_region(&control_intent, &control_policy), region);
    let prepared = s::prepare_bed_pins(
        &control_a,
        &control_z,
        &control_policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(
        !prepared.placements().is_empty(),
        "No-lip source must admit a real pin"
    );
    let candidate = prepared
        .placements()
        .iter()
        .find(|placement| {
            placement.bounds_mm.map(|p| p.map(|v| q.tick(v).unwrap()))
                == [[109.52, 102., 0.], [111.52, 106., 5.8]].map(|p| p.map(|v| q.tick(v).unwrap()))
        })
        .expect("Control candidate must lie under the common underside, beside the lip");
    assert!(
        construction.demand_path_ids.iter().any(|id| {
            let path = &intent.paths[id];
            (0..2).all(|axis| {
                let lo = path
                    .points
                    .iter()
                    .map(|p| p.0[axis])
                    .fold(f64::INFINITY, f64::min)
                    - path.bead.width_mm / 2.;
                let hi = path
                    .points
                    .iter()
                    .map(|p| p.0[axis])
                    .fold(f64::NEG_INFINITY, f64::max)
                    + path.bead.width_mm / 2.;
                candidate.bounds_mm[0][axis] < hi && candidate.bounds_mm[1][axis] > lo
            })
        }),
        "The same control pin must intersect actual selected stepped demand"
    );
    write(
        &temp.0.join("paired-no-lip-control.json"),
        &json!({
            "stepped_intent":a,"stepped_foundation":z,"stepped_policy":construction,
            "no_lip_intent":control_a,"no_lip_foundation":control_z,
            "no_lip_policy":control_policy,"demand_region_ticks":region,
            "no_lip_placements":prepared.placements(),
            "scope":"Paired native pin candidacy only; numeric constraints unchanged"
        }),
    );
    let rejected = s::prepare_bed_pins(&a, &z, &construction, &d::Limits::default(), &mut budget())
        .unwrap_err();
    assert_eq!(rejected.code, "support_no_candidate");
    assert_eq!(serde_json::to_vec(&parent).unwrap(), original_bytes);
    assert!(!temp.0.join("native-support-candidate").exists());
    assert_eq!(serde_json::to_vec(&control).unwrap(), control_bytes);
    control_temp.retain_requested_evidence();
    temp.retain_requested_evidence();
}

#[test]
fn small_full_shelf_adds_real_native_pin_and_keeps_source_gap_replay_and_actual_paths() {
    let (temp, parent) = small_shelf();
    let original_bytes = serde_json::to_vec(&parent).unwrap();
    assert!(
        serde_json::to_value(&parent).unwrap()["request"]
            .get("generated_support")
            .is_none()
    );
    let (original, before) = stages(&parent, &temp.0.join("original-native-stages"));
    assert!(original.paths.values().any(|p| p.object_id == "model"));
    assert!(
        original
            .paths
            .values()
            .any(|p| p.object_id == "designed_pins")
    );
    assert_eq!(
        before.models.len(),
        original
            .paths
            .values()
            .filter(|p| p.object_id == "model")
            .count()
    );
    assert!(
        before
            .pins
            .iter()
            .all(|p| !matches!(p.root, f::PinRoot::Unsupported { .. }))
    );
    let construction = generation_policy(&original, &before);
    let original_intent =
        evidence::artifact(&temp.0.join("original-native-stages/intent.json")).unwrap();
    let original_foundation =
        evidence::artifact(&temp.0.join("original-native-stages/foundation.json")).unwrap();
    assert!(
        fs::metadata(&original_intent.path).unwrap().len()
            + fs::metadata(&original_foundation.path).unwrap().len()
            < 1024 * 1024,
        "The complete positive stage artifacts must fit the unchanged cap"
    );
    let mut wrong_hash = original_intent.clone();
    wrong_hash.sha256 = "0".repeat(64);
    assert_eq!(
        s::prepare_bed_pins(
            &wrong_hash,
            &original_foundation,
            &construction,
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "support_source_changed"
    );
    let mut altered_report = before.clone();
    altered_report.models[0].path_sha256 = "0".repeat(64);
    let path = temp.0.join("altered-foundation.json");
    fs::write(&path, serde_json::to_vec(&altered_report).unwrap()).unwrap();
    assert_eq!(
        s::prepare_bed_pins(
            &original_intent,
            &evidence::artifact(&path).unwrap(),
            &construction,
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "foundation_mismatch"
    );

    let mut remaining = budget();
    let prepared = s::prepare_bed_pins(
        &original_intent,
        &original_foundation,
        &construction,
        &d::Limits::default(),
        &mut remaining,
    )
    .unwrap_or_else(|e| panic!("prepare failed {e:?}; {}", temp.0.display()));
    assert_eq!(prepared.placements().len(), 1);
    assert!(
        prepared
            .placements()
            .iter()
            .all(|p| p.bounds_mm[0][2] == 0. && p.bounds_mm[1][2] == 5.8)
    );
    let child = prepared
        .publish(
            &temp.0,
            &temp.0.join("native-support-candidate"),
            &mut remaining,
        )
        .unwrap_or_else(|e| panic!("publish failed {e:?}; {}", temp.0.display()));
    assert_eq!(serde_json::to_vec(&parent).unwrap(), original_bytes);
    use threedp_rs::native_placement as place;
    for translation_xy_mm in [[0., 0.], [1., 0.]] {
        let domain = place::PlacementDomain {
            source_request_sha256: child.request_sha256().into(),
            source_plan_sha256: child.plan_sha256().into(),
            source_candidate_sha256: child.candidate_sha256().into(),
            accuracy: construction.accuracy.clone(),
            machine_fixed_protected_surface_ids: vec![],
            allowed: vec![place::BuildPose {
                quarter_turns_z: 0,
                translation_xy_mm,
            }],
        };
        assert_eq!(
            place::derive_placement(&temp.0, &child, &domain, 0, &mut budget())
                .unwrap_err()
                .code,
            "unsupported_placement_scope"
        );
    }
    let declaration = child.request().declaration();
    let original_request = parent.request().declaration();
    assert_eq!(
        declaration.finished_target,
        original_request.finished_target
    );
    assert_eq!(declaration.source, original_request.source);
    assert_eq!(declaration.resources, original_request.resources);
    assert_eq!(declaration.resources.memory_bytes, 512 * 1024 * 1024);
    assert_eq!(declaration.resources.max_input_bytes, 1024 * 1024);
    assert_eq!(
        &declaration.objects[..2],
        original_request.objects.as_slice()
    );
    assert_eq!(
        &declaration.features[..original_request.features.len()],
        original_request.features.as_slice()
    );
    assert_eq!(declaration.requirements, original_request.requirements);
    assert_eq!(declaration.layer_policy, original_request.layer_policy);
    assert_eq!(child.plan().target_sha256(), parent.plan().target_sha256());
    let origin = child.request().generated_support().unwrap();
    assert_eq!(origin.original_intent, original_intent);
    assert_eq!(origin.original_foundation, original_foundation);
    assert_eq!(origin.demands.len(), construction.demand_path_ids.len());
    for path in &origin.demands {
        assert_eq!(&path.path, &original.paths[&path.path.id]);
    }
    let original_pin = p::load_object(
        &original_request.objects[1],
        &original_request.features,
        &construction.accuracy,
        &mut budget(),
    )
    .unwrap();
    let q = p::Quantizer::new(&construction.accuracy).unwrap();
    for (o, placement) in origin.generated_objects.iter().zip(&origin.placements) {
        assert_eq!(o.role, m::ObjectRole::SacrificialPin);
        assert_eq!(o.pin_contacts[0].gap_mm, 0.24);
        assert_eq!(
            evidence::artifact(&o.geometry.artifact.path)
                .unwrap()
                .sha256,
            placement.mesh_sha256
        );
        assert!(
            placement.bounds_mm[0][0] >= 106.75,
            "Actual declared bed-access keep-off is preserved"
        );
        let mesh = p::load_object(
            o,
            &declaration.features,
            &construction.accuracy,
            &mut budget(),
        )
        .unwrap();
        assert_eq!(mesh.triangles().len(), 12);
        assert_eq!(mesh.bounds_mm, placement.bounds_mm);
        for (new, old) in mesh.triangles().iter().zip(original_pin.triangles()) {
            for (&new_i, &old_i) in new.iter().zip(old.iter()) {
                let actual = mesh.vertices()[new_i];
                let original = original_pin.vertices()[old_i];
                assert_eq!(
                    q.tick(actual[0]).unwrap(),
                    q.tick(original[0]).unwrap() + placement.translation_ticks[0]
                );
                assert_eq!(
                    q.tick(actual[1]).unwrap(),
                    q.tick(original[1]).unwrap() + placement.translation_ticks[1]
                );
                assert_eq!(actual[2], original[2]);
            }
        }
        assert_eq!(
            q.tick(6.04).unwrap() - q.tick(mesh.bounds_mm[1][2]).unwrap(),
            q.tick(0.24).unwrap()
        );
    }
    let reopened =
        m::FrozenPlan::read(&temp.0.join("native-support-candidate/frozen-plan.json")).unwrap();
    assert_eq!(reopened, child);
    let (complete, after) = stages(&child, &temp.0.join("generated-native-stages"));
    assert_eq!(
        after.models.len(),
        complete
            .paths
            .values()
            .filter(|p| p.object_id == "model")
            .count(),
        "Every actual model path receives a foundation result"
    );
    assert_eq!(
        complete
            .paths
            .values()
            .filter(|p| p.object_id == "designed_pins")
            .count(),
        original
            .paths
            .values()
            .filter(|p| p.object_id == "designed_pins")
            .count(),
        "All original pin deposition survives unchanged"
    );
    assert_eq!(
        complete
            .manufacturing
            .single()
            .unwrap()
            .request()
            .declaration()
            .objects,
        declaration.objects
    );
    for object in &origin.generated_objects {
        let roots: Vec<_> = after
            .pins
            .iter()
            .filter(|p| p.object_id == object.id)
            .collect();
        assert!(!roots.is_empty());
        assert!(roots.iter().any(|p| matches!(p.root, f::PinRoot::BedPlane)));
        assert!(
            roots
                .iter()
                .all(|p| !matches!(p.root, f::PinRoot::Unsupported { .. })),
            "Generated pin must be actually rooted, not just a source box: {roots:?}; {}",
            temp.0.display()
        );
        assert!(
            complete
                .paths
                .values()
                .filter(|p| p.object_id == object.id)
                .all(|p| p.role == d::ExtrusionRole::Support)
        );
    }
    assert!(
        after
            .models
            .iter()
            .any(|p| matches!(p.classification, f::FoundationClass::Unsupported { .. })),
        "Bounded template generation is not full shelf coverage; keep unserved material visible"
    );
    assert!(!after.contact_foundations.is_empty());
    // Nominal geometry candidacy cannot erase the original source or award any
    // process/removal/physical pass. All final route stages run their own gates.

    let mut unauthenticated = serde_json::to_value(&child).unwrap();
    unauthenticated["request"]["generated_support"]["original_intent"]["path"] =
        json!(temp.0.join("missing-unauthenticated-intent.json"));
    let changed: m::FrozenPlan = serde_json::from_value(unauthenticated.clone()).unwrap();
    assert_eq!(
        changed.verify().unwrap_err().code,
        "spec_changed",
        "Hash mismatch must precede the range read from a missing file"
    );
    reseal(&mut unauthenticated);
    let authenticated: m::FrozenPlan = serde_json::from_value(unauthenticated).unwrap();
    assert_eq!(
        authenticated.verify().unwrap_err().code,
        "support_origin",
        "Once the containing identity is valid, the missing source must be checked"
    );

    let mut bad_range = serde_json::to_value(&child).unwrap();
    let offset = bad_range["request"]["generated_support"]["demands"][0]["source_range"][0]
        .as_u64()
        .unwrap();
    bad_range["request"]["generated_support"]["demands"][0]["source_range"][0] = json!(offset + 1);
    reseal(&mut bad_range);
    let changed: m::FrozenPlan = serde_json::from_value(bad_range).unwrap();
    assert_eq!(changed.verify().unwrap_err().code, "support_origin");

    let copied = temp.0.join("corrupted-original-intent.json");
    let mut bytes = fs::read(&original_intent.path).unwrap();
    bytes.push(b' ');
    fs::write(&copied, bytes).unwrap();
    let mut stale = serde_json::to_value(&child).unwrap();
    stale["request"]["generated_support"]["original_intent"]["path"] = json!(copied);
    reseal(&mut stale);
    let changed: m::FrozenPlan = serde_json::from_value(stale).unwrap();
    assert_eq!(changed.verify().unwrap_err().code, "stale_source");

    let mut forged = serde_json::to_value(&child).unwrap();
    let x = forged["request"]["generated_support"]["placements"][0]["translation_ticks"][0]
        .as_i64()
        .unwrap();
    forged["request"]["generated_support"]["placements"][0]["translation_ticks"][0] = json!(x + 1);
    reseal(&mut forged);
    let changed: m::FrozenPlan = serde_json::from_value(forged).unwrap();
    let error = p::section_plan_with_policy(
        &changed,
        &construction.accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        &mut budget(),
    )
    .unwrap_err();
    assert_eq!(
        error.code, "support_generation",
        "Reach actual source-product replay: {error:?}"
    );

    let mut forged = serde_json::to_value(&child).unwrap();
    forged["request"]["declaration"]["objects"][2]["role"] = json!("finished_model");
    reseal(&mut forged);
    let changed: m::FrozenPlan = serde_json::from_value(forged).unwrap();
    assert_eq!(changed.verify().unwrap_err().code, "support_origin");

    let mut forged = serde_json::to_value(&child).unwrap();
    forged["request"]["declaration"]["objects"][2]["pin_contacts"][0]["gap_mm"] = json!(-0.24);
    reseal(&mut forged);
    let changed: m::FrozenPlan = serde_json::from_value(forged).unwrap();
    assert_eq!(changed.verify().unwrap_err().code, "support_origin");

    let mut recursive = serde_json::to_value(&child).unwrap();
    recursive["request"]["generated_support"]["parent"]["request"]["generated_support"] =
        serde_json::to_value(origin).unwrap();
    // Reject the second generation BEFORE walking/checksumming the nested parent.
    let recursive: m::FrozenPlan = serde_json::from_value(recursive).unwrap();
    assert_eq!(recursive.verify().unwrap_err().code, "support_origin");

    let generated_id = &origin.generated_objects[0].id;
    let removed = complete
        .paths
        .values()
        .find(|path| {
            path.object_id == *generated_id
                && (path.stratum.top_z_mm - path.bead.height_mm).abs() < 1e-9
                && path.points.first() == path.points.last()
        })
        .expect("Actual generated bed perimeter")
        .id
        .clone();
    let mut without_root = complete.paths.clone();
    without_root.remove(&removed);
    let deps = complete
        .dependencies
        .iter()
        .filter(|e| e.before != removed && e.after != removed)
        .cloned()
        .collect();
    let disconnected =
        d::DepositionPlan::new(&child, without_root, deps, &d::Limits::default()).unwrap();
    let model_ids = after
        .models
        .iter()
        .map(|m| m.path_id.clone())
        .collect::<Vec<_>>();
    let rejected = f::classify(
        &disconnected,
        &model_ids,
        &construction.accuracy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(
        rejected
            .pins
            .iter()
            .any(|p| p.object_id == *generated_id
                && matches!(p.root, f::PinRoot::Unsupported { .. })),
        "A source box cannot promote upper beads after their actual bed root is removed"
    );

    let mut excluded = construction.clone();
    excluded
        .keep_off_features
        .push("all-shelf-construction-exclusion".into());
    assert_eq!(
        s::prepare_bed_pins(
            &original_intent,
            &original_foundation,
            &excluded,
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "support_no_candidate"
    );

    let mut contact_excluded = construction.clone();
    contact_excluded
        .keep_off_features
        .push("keep-off-contact-only".into());
    assert_eq!(
        s::prepare_bed_pins(
            &original_intent,
            &original_foundation,
            &contact_excluded,
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "support_no_candidate"
    );

    let mut limited = construction.clone();
    limited.max_positions = 1;
    limited.max_pins = 1;
    assert_eq!(
        s::prepare_bed_pins(
            &original_intent,
            &original_foundation,
            &limited,
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "resource_budget"
    );
    let mut cancelled = budget();
    cancelled
        .cancellation_handle()
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        s::prepare_bed_pins(
            &original_intent,
            &original_foundation,
            &construction,
            &d::Limits::default(),
            &mut cancelled
        )
        .unwrap_err()
        .code,
        "cancelled"
    );
    temp.retain_requested_evidence();
}

fn extraction_policy(child: &m::FrozenPlan) -> s::removal::BoxPinExtractionPolicy {
    use s::removal::{BoxPinExtractionPolicy, BoxPinExtractionStep};
    let origin = child.request().generated_support().unwrap();
    assert_eq!(origin.generated_objects.len(), 1);
    assert_eq!(
        origin.placements[0].bounds_mm,
        [[109.52, 102., 0.], [111.52, 106., 5.8]]
    );
    let park = [119., 108., 1.5];
    let route = |pin: String, front: f64, distance: f64| {
        let q = p::Quantizer::new(&origin.policy.accuracy).unwrap();
        let at = q.mm(q.tick(front).unwrap() + q.tick(0.05).unwrap());
        let final_at = q.mm(q.tick(at).unwrap() + q.tick(distance).unwrap());
        BoxPinExtractionStep {
            pin_object: pin,
            approach_mm: vec![[at, 108., 1.5], [at, 104., 1.5]],
            engagement: ns::BoxMm {
                min: [
                    q.mm(q.tick(front).unwrap() - q.tick(0.1).unwrap()),
                    102.,
                    0.9,
                ],
                max: [front, 106., 2.1],
            },
            pull_distance_mm: distance,
            withdrawal_mm: vec![[final_at, 108., 1.5], park],
        }
    };
    BoxPinExtractionPolicy {
        accuracy: origin.policy.accuracy.clone(),
        tool: ns::BoxMm {
            min: [-0.1, -1., -0.5],
            max: [0.1, 1., 0.5],
        },
        park_mm: park,
        workcell: ns::BoxMm {
            min: [100., 98., 0.],
            max: [118., 110., 8.],
        },
        clearance_mm: 0.01,
        protected_features: vec!["keep-off-upright".into(), "keep-off-bed-access".into()],
        steps: vec![
            route("designed_pins".into(), 114., 10.),
            route(origin.generated_objects[0].id.clone(), 111.52, 9.),
        ],
    }
}
fn rehash_extraction(plan: &mut s::removal::BoxPinExtractionPlan) {
    plan.sha256.clear();
    plan.sha256 = m::canonical_hash(plan).unwrap();
}

#[test]
fn complete_generated_shelf_conditional_extraction_replays_all_fragments_and_refuses_false_states()
{
    use s::removal::{
        plan_independent_box_pin_extraction as extract,
        verify_independent_box_pin_extraction as replay,
    };
    let (temp, base) = small_shelf();
    // One extra source-bound empty-region selector for the protected-exit
    // adverse. The entire existing source mesh, pins and all other declarations
    // remain intact. This is not a substitute geometry or trimmed native plan.
    let mut request = base.request().declaration().clone();
    request.features.push(m::Feature {
        id: "extraction-exit-protected".into(),
        object_id: "model".into(),
        description: "Declared forbidden extraction corridor; geometric software case only".into(),
        lineage: vec![base.candidate_sha256().into()],
        mapping: m::FeatureMapping::Direct {
            geometry: request.objects[0].geometry.clone(),
            selector: m::Selector::Bounds {
                min_mm: [118., 101., 0.],
                max_mm: [119., 106.5, 5.8],
            },
        },
    });
    let parent = m::freeze(&temp.0, request).unwrap();
    assert_eq!(
        parent.request().declaration().objects,
        base.request().declaration().objects
    );
    assert_eq!(
        parent.request().declaration().requirements,
        base.request().declaration().requirements
    );
    assert_eq!(
        parent.request().declaration().resources.max_input_bytes,
        1024 * 1024
    );
    assert_eq!(
        parent.request().declaration().resources.memory_bytes,
        512 * 1024 * 1024
    );
    let parent_bytes = serde_json::to_vec(&parent).unwrap();
    let native = temp.0.join("extraction-parent-native");
    let (intent, foundation) = stages(&parent, &native);
    let a = evidence::artifact(&native.join("intent.json")).unwrap();
    let z = evidence::artifact(&native.join("foundation.json")).unwrap();
    let construction = generation_policy(&intent, &foundation);
    let mut production_budget = budget();
    let prepared = s::prepare_bed_pins(
        &a,
        &z,
        &construction,
        &d::Limits::default(),
        &mut production_budget,
    )
    .unwrap();
    assert_eq!(prepared.placements().len(), 1);
    let published = temp.0.join("extraction-published-child");
    let child = prepared
        .publish(&temp.0, &published, &mut production_budget)
        .unwrap();
    assert_eq!(serde_json::to_vec(&parent).unwrap(), parent_bytes);
    let frozen = evidence::artifact(&published.join("frozen-plan.json")).unwrap();
    assert_eq!(m::FrozenPlan::read(&frozen.path).unwrap(), child);
    let origin = child.request().generated_support().unwrap();
    // Generated-child authentication names the support stage identity
    // (crate version), not the extraction consumer and no source text.
    assert_eq!(
        origin.implementation_sha256,
        evidence::implementation_identity("native_support")
    );
    assert_eq!(origin.original_intent, a);
    assert_eq!(origin.original_foundation, z);
    assert_eq!(origin.parent.as_ref(), &parent);
    assert_eq!(
        child.request().declaration().resources,
        parent.request().declaration().resources
    );
    let generated_id = origin.generated_objects[0].id.clone();
    let (complete, after) = stages(&child, &temp.0.join("extraction-child-native"));
    for id in ["model", "designed_pins", generated_id.as_str()] {
        assert!(complete.paths.values().any(|path| path.object_id == id));
    }
    assert_eq!(complete.manufacturing.single().unwrap(), &child);
    assert!(
        after
            .pins
            .iter()
            .any(|pin| pin.object_id == generated_id && matches!(pin.root, f::PinRoot::BedPlane))
    );
    assert!(
        after
            .models
            .iter()
            .any(|model| matches!(model.classification, f::FoundationClass::Unsupported { .. }))
    );
    assert!(
        !temp
            .0
            .join("extraction-child-native/schedule.json")
            .exists()
    );

    let policy = extraction_policy(&child);
    let complete_input_bytes = fs::metadata(&frozen.path).unwrap().len()
        + fs::metadata(&a.path).unwrap().len()
        + fs::metadata(&z.path).unwrap().len()
        + 2 * child
            .candidate()
            .objects()
            .iter()
            .map(|o| fs::metadata(&o.geometry.artifact.path).unwrap().len())
            .sum::<u64>();
    assert!(
        complete_input_bytes < 1024 * 1024,
        "Full artifact and double mesh admission must fit original cap: {complete_input_bytes}"
    );
    let mut extraction_budget = budget();
    let plan = extract(&frozen, &policy, &mut extraction_budget).unwrap();
    let source_document_bytes = extraction_budget.completed_source_document_bytes();
    assert!(source_document_bytes > 0);
    assert!(source_document_bytes <= child.request().declaration().resources.max_input_bytes);
    write(
        &temp.0.join("conditional-extraction-input-counters.json"),
        &json!({
            "consumer_artifact_geometry_bytes": plan.input_bytes,
            "fs01_source_document_bytes": source_document_bytes,
            "each_counter_limit_bytes": child.request().declaration().resources.max_input_bytes,
            "actual_combined_read_bytes": plan.input_bytes + source_document_bytes,
            "scope": "two independently 1 MiB-bounded read counters; input_bytes is consumer only, not total IO"
        }),
    );
    write(&temp.0.join("conditional-extraction.json"), &plan);
    let plan: s::removal::BoxPinExtractionPlan =
        serde_json::from_slice(&fs::read(temp.0.join("conditional-extraction.json")).unwrap())
            .unwrap();
    replay(&plan, &mut budget()).unwrap();
    assert_eq!(plan.candidate_sha256, child.candidate_sha256());
    assert_eq!(plan.target_sha256, parent.plan().target_sha256());
    assert_eq!(
        plan.generated_origin_sha256,
        m::canonical_hash(origin).unwrap()
    );
    assert_eq!(plan.input_bytes, complete_input_bytes);
    assert!(
        plan.scope
            .contains("two independently 1048576-byte-bounded read counters")
    );
    assert!(
        plan.scope
            .contains("input_bytes is consumer only, not total operation IO")
    );
    assert_eq!(
        plan.bed_plane_mm,
        child.request().declaration().slabs.origin_z_mm
    );
    assert_eq!(plan.bed_plane_mm, 0.);
    assert_eq!(plan.fragments.len(), 3);
    assert_eq!(plan.states.len(), 3);
    assert_eq!(plan.motions.len(), 10);
    assert!(plan.scope.contains("conditional_geometric_extraction_only"));
    assert!(
        plan.scope
            .contains("physical severability/force/stability/restraint unmeasured")
    );
    let q = p::Quantizer::new(&construction.accuracy).unwrap();
    for fragment in &plan.fragments {
        let object = child
            .candidate()
            .objects()
            .iter()
            .find(|o| o.id == fragment.object_id)
            .unwrap();
        assert_eq!(fragment.mesh, object.geometry.artifact);
        assert_eq!(
            fragment.mesh.sha256,
            evidence::artifact(&fragment.mesh.path).unwrap().sha256
        );
        if let Some(contact) = &fragment.contact {
            assert_eq!(contact.gap_mm, 0.24);
            assert_eq!(
                q.tick(6.04).unwrap() - q.tick(fragment.source_bounds.max[2]).unwrap(),
                q.tick(0.24).unwrap()
            );
        }
    }
    let generated = plan
        .fragments
        .iter()
        .find(|f| f.object_id == generated_id)
        .unwrap();
    assert_eq!(
        generated.generated_from_template.as_deref(),
        Some("designed_pins")
    );
    assert_eq!(
        generated.source_bounds,
        ns::BoxMm {
            min: [109.52, 102., 0.],
            max: [111.52, 106., 5.8]
        }
    );
    assert_eq!(
        plan.fragments
            .iter()
            .find(|f| f.object_id == "model")
            .unwrap()
            .source_bounds,
        ns::BoxMm {
            min: [109.28, 101.76, 6.04],
            max: [116., 106.24, 6.2]
        }
    );
    let pose = |state: usize, id: &str| {
        plan.states[state]
            .fragments
            .iter()
            .find(|f| f.object_id == id)
            .unwrap()
    };
    assert!(
        plan.states[0]
            .fragments
            .iter()
            .all(|f| !f.outside_exit && f.translation_mm == [0.; 3])
    );
    assert_eq!(pose(1, "designed_pins").translation_mm, [10., 0., 0.]);
    assert!(pose(1, "designed_pins").outside_exit);
    assert!(!pose(1, &generated_id).outside_exit);
    assert_eq!(pose(2, &generated_id).translation_mm, [9., 0., 0.]);
    assert!(pose(2, &generated_id).outside_exit);
    assert_eq!(pose(2, "model").translation_mm, [0.; 3]);
    assert!(!pose(2, "model").outside_exit);
    assert!(
        plan.states
            .iter()
            .all(|state| state.tool_pose_mm == policy.park_mm)
    );
    let mut tool_pose = policy.park_mm;
    for motion in &plan.motions {
        assert_eq!(
            motion.start_mm, tool_pose,
            "No tool reset/teleport between phases or steps"
        );
        tool_pose = motion.end_mm;
        if motion.step == 1 {
            assert!(
                motion.obstacles.iter().any(|id| id == "designed_pins"),
                "Extracted pin remains in complete scene"
            );
        }
    }
    assert_eq!(tool_pose, policy.park_mm);
    // A larger empty workcell does not move the source bed or alter the real
    // connected extraction route. The exact same complete published child is read.
    let mut lower_workcell = policy.clone();
    lower_workcell.workcell.min[2] = -2.;
    let lower_plan = extract(&frozen, &lower_workcell, &mut budget()).unwrap();
    assert_eq!(lower_plan.bed_plane_mm, plan.bed_plane_mm);
    assert_eq!(lower_plan.fragments, plan.fragments);
    assert_eq!(lower_plan.protected, plan.protected);
    assert_eq!(lower_plan.states, plan.states);
    assert_eq!(lower_plan.motions, plan.motions);
    assert_eq!(lower_plan.input_bytes, plan.input_bytes);
    replay(&lower_plan, &mut budget()).unwrap();
    write(
        &temp.0.join("conditional-extraction-lower-workcell.json"),
        &lower_plan,
    );

    let mut failures = Vec::new();
    // Park is still valid. The first actual tool leg goes below the source bed,
    // though it remains inside the caller's lower workcell Y/Z corridor.
    let mut under_bed = lower_workcell;
    under_bed.steps[0].approach_mm.insert(0, [119., 108., -0.5]);
    let error = extract(&frozen, &under_bed, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_bed_plane");
    assert_eq!(
        error.message,
        "Complete tool crosses the frozen source slab-origin bed plane"
    );
    failures.push(json!({"case":"workcell_cannot_move_source_bed", "error":error}));
    let mut false_bed = plan.clone();
    false_bed.bed_plane_mm = -2.;
    rehash_extraction(&mut false_bed);
    let error = replay(&false_bed, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_changed");
    failures.push(json!({"case":"rehashed_false_bed_plane", "error":error}));
    let mut reversed = policy.clone();
    reversed.steps.reverse();
    let error = extract(&frozen, &reversed, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_collision");
    assert_eq!(error.object_id.as_deref(), Some("designed_pins"));
    assert!(
        error.message.contains("step 0 pull fragment"),
        "Reach actual moving-fragment obstruction: {error:?}"
    );
    failures.push(json!({"case":"reverse_order", "error":error}));

    // A farther second pull must still collide with the already extracted pin.
    let mut hits_removed = policy.clone();
    hits_removed.steps[1].pull_distance_mm = 12.;
    hits_removed.steps[1].withdrawal_mm[0][0] = 123.57;
    let error = extract(&frozen, &hits_removed, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_collision");
    assert_eq!(error.object_id.as_deref(), Some("designed_pins"));
    assert!(error.message.contains("step 1 pull fragment"));
    failures.push(json!({"case":"outside_exit_still_occupied", "error":error}));

    let mut false_state = plan.clone();
    false_state.states[0]
        .fragments
        .iter_mut()
        .find(|f| f.object_id == "designed_pins")
        .unwrap()
        .outside_exit = true;
    rehash_extraction(&mut false_state);
    let error = replay(&false_state, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_changed");
    failures.push(json!({"case":"rehashed_false_removed", "error":error}));
    let mut missing = plan.clone();
    missing.fragments.retain(|f| f.object_id != "designed_pins");
    for state in &mut missing.states {
        state.fragments.retain(|f| f.object_id != "designed_pins");
    }
    for motion in &mut missing.motions {
        motion.obstacles.retain(|id| id != "designed_pins");
    }
    rehash_extraction(&mut missing);
    let error = replay(&missing, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_changed");
    failures.push(json!({"case":"rehashed_missing_fragment", "error":error}));
    let mut physical = plan.clone();
    physical.scope = "support-removal-review/1 pass".into();
    rehash_extraction(&mut physical);
    let error = replay(&physical, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_changed");
    failures.push(json!({"case":"rehashed_physical_claim", "error":error}));

    let mut high_tool = policy.clone();
    high_tool.tool.max[2] = 4.7; // Centre stays at Z=1.5, full tool reaches shelf.
    let error = extract(&frozen, &high_tool, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_collision");
    assert_eq!(error.object_id.as_deref(), Some("model"));
    failures.push(json!({"case":"full_tool_above_clear_centre", "error":error}));
    let mut protected = policy.clone();
    protected
        .protected_features
        .push("extraction-exit-protected".into());
    let error = extract(&frozen, &protected, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_protected");
    assert_eq!(
        error.object_id.as_deref(),
        Some("extraction-exit-protected")
    );
    assert!(
        error.message.contains("step 0 pull fragment"),
        "Protected selector must obstruct the actual exit sweep: {error:?}"
    );
    failures.push(json!({"case":"source_bound_protected_exit", "error":error}));
    let mut short = policy.clone();
    short.steps[0].pull_distance_mm = 5.; // Pin [117,119] straddles X=118.
    let error = extract(&frozen, &short, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_exit");
    failures.push(json!({"case":"partial_exit", "error":error}));
    let mut whole = policy.clone();
    whole.steps[0].engagement = ns::BoxMm {
        min: [112., 102., 0.],
        max: [114., 106., 5.8],
    };
    let error = extract(&frozen, &whole, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_engagement");
    failures.push(json!({"case":"whole_target_engagement_waiver", "error":error}));
    let mut misses_grasp = policy.clone();
    misses_grasp.steps[0].approach_mm = vec![[115., 108., 1.5], [115., 104., 1.5]];
    let error = extract(&frozen, &misses_grasp, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_engagement");
    failures.push(json!({"case":"no_real_grasp_overlap", "error":error}));
    let mut shared = policy.clone();
    shared.steps[1].pin_object = "designed_pins".into();
    let error = extract(&frozen, &shared, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_contact_scope");
    failures.push(json!({"case":"shared_step_omits_real_pin", "error":error}));

    // Rehashed *requests* with extra contacts are cheap typed refusals, not a
    // claim that a shared-contact source acquired valid generation ancestry.
    let mut multi = serde_json::to_value(&child).unwrap();
    let extra = multi["request"]["declaration"]["objects"][1]["pin_contacts"][0].clone();
    multi["request"]["declaration"]["objects"][1]["pin_contacts"]
        .as_array_mut()
        .unwrap()
        .push(extra);
    reseal(&mut multi);
    let path = temp.0.join("extraction-multiple-contact-request.json");
    write(&path, &multi);
    let error = extract(&evidence::artifact(&path).unwrap(), &policy, &mut budget()).unwrap_err();
    assert_eq!(error.code, "extraction_contact_scope");
    failures.push(json!({"case":"multiple_contact_request", "error":error}));

    // Authenticated current-source replay must reject a changed construction,
    // even though the underlying generated STL bytes are all still present.
    let mut changed_origin = serde_json::to_value(&child).unwrap();
    let x = changed_origin["request"]["generated_support"]["placements"][0]["translation_ticks"][0]
        .as_i64()
        .unwrap();
    changed_origin["request"]["generated_support"]["placements"][0]["translation_ticks"][0] =
        json!(x + 1);
    reseal(&mut changed_origin);
    let path = temp.0.join("extraction-forged-origin.json");
    // Match the compact publisher bytes so the one-tick forgery reaches replay.
    fs::write(&path, serde_json::to_vec(&changed_origin).unwrap()).unwrap();
    let error = extract(&evidence::artifact(&path).unwrap(), &policy, &mut budget()).unwrap_err();
    assert_eq!(error.code, "support_generation");
    failures.push(json!({"case":"rehash_origin_placement", "error":error}));
    let pin = &origin.generated_objects[0].geometry.artifact;
    let preserved_pin = fs::read(&pin.path).unwrap();
    let mut corrupted = preserved_pin.clone();
    corrupted.push(b' ');
    fs::write(&pin.path, corrupted).unwrap();
    let error = extract(&frozen, &policy, &mut budget()).unwrap_err();
    fs::write(&pin.path, preserved_pin).unwrap();
    assert_eq!(error.code, "stale_source");
    failures.push(json!({"case":"actual_generated_mesh_changed", "error":error}));
    let mut changed_binding = frozen.clone();
    changed_binding.sha256 = "0".repeat(64);
    let error = extract(&changed_binding, &policy, &mut budget()).unwrap_err();
    assert_eq!(error.code, "support_source_changed");
    failures.push(json!({"case":"frozen_artifact_hash_changed", "error":error}));
    // Full original documents stay counted even when their selected JSON values
    // and geometry are identical. JSON trailing whitespace is valid, not a
    // substitute for the complete native source or its original 1 MiB ceiling.
    let padded_path = temp.0.join("extraction-complete-padded-intent.json");
    let mut padded = fs::read(&a.path).unwrap();
    padded.resize(1024 * 1024, b' ');
    fs::write(&padded_path, padded).unwrap();
    let mut over_cap = serde_json::to_value(&child).unwrap();
    over_cap["request"]["generated_support"]["original_intent"] =
        serde_json::to_value(evidence::artifact(&padded_path).unwrap()).unwrap();
    reseal(&mut over_cap);
    let path = temp.0.join("extraction-full-origin-over-cap.json");
    write(&path, &over_cap);
    let error = extract(&evidence::artifact(&path).unwrap(), &policy, &mut budget()).unwrap_err();
    assert_eq!(error.code, "resource_budget");
    assert_eq!(
        error.message,
        "Complete extraction source exceeds original input cap"
    );
    failures.push(json!({"case":"full_origin_not_selected_ranges", "error":error}));
    let mut cancelled = budget();
    cancelled.cancel();
    let error = extract(&frozen, &policy, &mut cancelled).unwrap_err();
    assert_eq!(error.code, "cancelled");
    failures.push(json!({"case":"cancelled", "error":error}));
    let mut resource = child.request().declaration().resources.clone();
    resource.max_input_bytes = fs::metadata(&frozen.path).unwrap().len() + 1;
    let mut tight = p::WorkBudget::new(&resource).unwrap();
    let error = extract(&frozen, &policy, &mut tight).unwrap_err();
    assert_eq!(error.code, "resource_budget");
    assert_eq!(
        error.message,
        "Geometry input/expanded XML exceeds remaining byte allowance."
    );
    failures.push(json!({"case":"caller_cap_counts_complete_origin", "error":error}));
    // A completed operation never credits its full input back to the caller.
    let error = extract(&frozen, &policy, &mut extraction_budget).unwrap_err();
    assert_eq!(error.code, "resource_budget");
    assert_eq!(
        error.message,
        "Geometry input/expanded XML exceeds remaining byte allowance."
    );
    failures.push(json!({"case":"input_not_refunded", "error":error}));
    write(
        &temp.0.join("conditional-extraction-adverses.json"),
        &failures,
    );
    assert_eq!(serde_json::to_vec(&parent).unwrap(), parent_bytes);
    assert_eq!(
        child.request().declaration().resources.max_input_bytes,
        1024 * 1024
    );
    assert_eq!(
        child.request().declaration().resources.memory_bytes,
        512 * 1024 * 1024
    );
    temp.retain_requested_evidence();
}

// Diagnostic only: reproduce the current producer's Boolean sequence on a
// freshly sectioned COMPLETE source and preserve every actual backend polygon.
// This is not an independent correctness oracle or a support capability pass.
#[test]
#[ignore = "wave85 exact producer trace; root central diagnostic run only"]
fn complete_stepped_surface_partition_trace_retains_actual_backend_geometry() {
    use threedp_rs::{fill, walls};
    let (temp, parent) = small_shelf_with_lower_lip();
    let frozen_before = serde_json::to_vec(&parent).unwrap();
    let directory = temp.0.join("surface-partition-trace");
    fs::create_dir(&directory).unwrap();
    let policy = policy();
    let mut work = budget();
    let sections = p::section_plan_with_policy(
        &parent,
        &policy.accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        &mut work,
    )
    .unwrap();
    let walls = walls::generate_walls(
        &parent,
        &sections,
        &policy.walls(),
        &policy.limits,
        &mut work,
    )
    .unwrap();
    write(&directory.join("sections.json"), &sections);
    write(&directory.join("walls.json"), &walls);
    let model = sections
        .objects
        .iter()
        .find(|o| o[0].object.id == "model")
        .unwrap();
    let inputs: Vec<_> = model
        .iter()
        .map(|section| fill::LayerInput {
            section,
            walls: walls
                .layers
                .iter()
                .find(|w| w.object_id == "model" && w.slab == section.slab)
                .unwrap(),
        })
        .collect();
    let shell = fill::ShellPolicy {
        top_thickness_mm: policy.top_thickness_mm,
        bottom_thickness_mm: policy.bottom_thickness_mm,
        accuracy: policy.accuracy.clone(),
    };
    let result = fill::classify_surfaces(&inputs, &shell, &mut work);
    let actual_error = result
        .as_ref()
        .err()
        .map(|e| json!({"code":e.code,"message":e.message}));
    write(
        &directory.join("classifier-result.json"),
        &json!({"error":actual_error,"complete_source":parent,
        "scope":"actual current producer, diagnostic only; no gate weakened"}),
    );
    let a = &shell.accuracy;
    let top_ticks = (shell.top_thickness_mm / a.quantum_mm).ceil() as i64;
    let bottom_ticks = (shell.bottom_thickness_mm / a.quantum_mm).ceil() as i64;
    let empty = || p::PolygonSet {
        regions: vec![],
        quantum_mm: a.quantum_mm,
        boundary_error_bound_mm: 0.,
        generated_hole_contacts: vec![],
    };
    let mut operations = Vec::new();
    let mut op =
        |left: &p::PolygonSet, right: &p::PolygonSet, kind, stage: &str, b: &mut p::WorkBudget| {
            let result = left.boolean(right, kind, a, b).unwrap();
            operations.push(json!({"stage":stage,"topology":result.generated_topology}));
            result.polygons
        };
    let n = inputs.len();
    let void = empty();
    let mut exposed_top = Vec::new();
    let mut exposed_bottom = Vec::new();
    let mut top_shell = Vec::new();
    let mut bottom_shell = Vec::new();
    for i in 0..n {
        let domain = &inputs[i].section.polygons;
        let above = inputs
            .get(i + 1)
            .map(|s| &s.section.polygons)
            .unwrap_or(&void);
        let below = if i > 0 {
            &inputs[i - 1].section.polygons
        } else {
            &void
        };
        exposed_top.push(if top_ticks == 0 {
            empty()
        } else {
            op(
                domain,
                above,
                p::BooleanOp::Difference,
                "top_exposure",
                &mut work,
            )
        });
        exposed_bottom.push(op(
            domain,
            below,
            p::BooleanOp::Difference,
            "bottom_exposure",
            &mut work,
        ));
        top_shell.push(empty());
        bottom_shell.push(empty());
    }
    for seed in 0..n {
        let mut current = exposed_top[seed].clone();
        for i in (0..=seed).rev() {
            if inputs[seed].section.slab.top - inputs[i].section.slab.top >= top_ticks
                || current.regions.is_empty()
            {
                break;
            }
            if i < seed {
                current = op(
                    &current,
                    &inputs[i].section.polygons,
                    p::BooleanOp::Intersection,
                    "top_material_column",
                    &mut work,
                );
            }
            top_shell[i] = op(
                &top_shell[i],
                &current,
                p::BooleanOp::Union,
                "top_shell",
                &mut work,
            );
        }
        let mut current = exposed_bottom[seed].clone();
        for i in seed..n {
            if inputs[i].section.slab.bottom - inputs[seed].section.slab.bottom >= bottom_ticks
                || current.regions.is_empty()
            {
                break;
            }
            if i > seed {
                current = op(
                    &current,
                    &inputs[i].section.polygons,
                    p::BooleanOp::Intersection,
                    "bottom_material_column",
                    &mut work,
                );
            }
            bottom_shell[i] = op(
                &bottom_shell[i],
                &current,
                p::BooleanOp::Union,
                "bottom_shell",
                &mut work,
            );
        }
    }
    let mut traces = Vec::new();
    let mut failed = Vec::new();
    for i in 0..n {
        let residual = &inputs[i].walls.residual_interior;
        let top = op(
            &exposed_top[i],
            residual,
            p::BooleanOp::Intersection,
            "top_residual",
            &mut work,
        );
        let underside = op(
            &exposed_bottom[i],
            residual,
            p::BooleanOp::Intersection,
            "bottom_residual",
            &mut work,
        );
        let bottom = if bottom_ticks == 0 {
            empty()
        } else {
            underside.clone()
        };
        let bottom = op(
            &bottom,
            &top,
            p::BooleanOp::Difference,
            "bottom_disjoint",
            &mut work,
        );
        let surfaces = op(
            &top,
            &bottom,
            p::BooleanOp::Union,
            "surface_roles",
            &mut work,
        );
        let whole_shell = op(
            &top_shell[i],
            &bottom_shell[i],
            p::BooleanOp::Union,
            "physical_shell",
            &mut work,
        );
        let shell = op(
            &whole_shell,
            residual,
            p::BooleanOp::Intersection,
            "shell_residual",
            &mut work,
        );
        let internal = op(
            &shell,
            &surfaces,
            p::BooleanOp::Difference,
            "internal_solid_disjoint",
            &mut work,
        );
        let sparse = op(
            residual,
            &shell,
            p::BooleanOp::Difference,
            "sparse_residual",
            &mut work,
        );
        let roles = [&top, &bottom, &internal, &sparse];
        let mut overlaps = Vec::new();
        for left in 0..4 {
            for right in left + 1..4 {
                let overlap = op(
                    roles[left],
                    roles[right],
                    p::BooleanOp::Intersection,
                    "partition_overlap",
                    &mut work,
                );
                if !overlap.regions.is_empty() {
                    overlaps.push(json!({"left":left,"right":right,"polygon":overlap}));
                }
            }
        }
        let mut joined = empty();
        for role in roles {
            joined = op(
                &joined,
                role,
                p::BooleanOp::Union,
                "partition_join",
                &mut work,
            );
        }
        let missing = op(
            residual,
            &joined,
            p::BooleanOp::Difference,
            "partition_missing_residual",
            &mut work,
        );
        let outside = op(
            &joined,
            residual,
            p::BooleanOp::Difference,
            "partition_outside_residual",
            &mut work,
        );
        if !overlaps.is_empty() || !missing.regions.is_empty() || !outside.regions.is_empty() {
            failed.push(inputs[i].section.slab.index);
        }
        traces.push(json!({"slab":inputs[i].section.slab,"section":inputs[i].section.polygons,
            "residual":residual,"raw_top_exposure":exposed_top[i],"raw_bottom_exposure":exposed_bottom[i],
            "top":top,"exposed_bottom":underside,"bottom":bottom,"physical_shell":whole_shell,"shell":shell,
            "internal_solid":internal,"sparse":sparse,"joined":joined,
            "overlaps":overlaps,"missing":missing,"outside":outside}));
    }
    drop(op);
    write(
        &directory.join("actual-boolean-partitions.json"),
        &json!({"layers":traces,"operations":operations,"failed_slabs":failed}),
    );
    assert_eq!(serde_json::to_vec(&parent).unwrap(), frozen_before);
    assert_eq!(
        parent.request().declaration().resources.max_input_bytes,
        1024 * 1024
    );
    assert_eq!(
        parent.request().declaration().resources.memory_bytes,
        512 * 1024 * 1024
    );
    temp.retain_requested_evidence();
    assert_eq!(
        result.unwrap_err().code,
        "surface_partition_excess",
        "Trace-only test of the currently failing producer; not a repair"
    );
    assert_eq!(
        failed.first(),
        Some(&38),
        "Retained complete trace must locate the real first failing slab"
    );
}
