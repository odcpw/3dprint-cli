//! Two independent complete finished targets through ONE native execution stream.
//! Controlled software geometry is never measured machine/part qualification.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, lowering as l, manufacturing as m, native_placement as place,
    native_plate as plate, native_schedule as ns, native_slice as n, planar as p,
};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs13-plate-{}", uuid::Uuid::new_v4()));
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
fn box_stl(dimensions: [f64; 3]) -> String {
    let [x, y, height] = dimensions;
    let vertices = [
        [0., 0., 0.],
        [x, 0., 0.],
        [x, y, 0.],
        [0., y, 0.],
        [0., 0., height],
        [x, 0., height],
        [x, y, height],
        [0., y, height],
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
fn source(dimensions: [f64; 3]) -> (Temp, m::FrozenPlan) {
    let [x, y, height] = dimensions;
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
        "A complete {x} by {y} by {height} mm solid spacer; software evidence only."
    ));
    brief["requirements"] = json!([{"id":"solid-spacer","text":"Keep the complete rectangular spacer","kind":"functional","verify":"exact nominal native geometry; physical fit unmeasured"}]);
    brief["interfaces"] = json!([]);
    brief["acceptance"] = json!([]);
    brief["tolerances"]["per_interface"] = json!({});
    for (name, value) in [("x_mm", x), ("y_mm", y), ("z_mm", height)] {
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
    fs::write(temp.0.join("cad/spacer.stl"), box_stl(dimensions)).unwrap();
    let mesh = evidence::artifact(&temp.0.join("cad/spacer.stl")).unwrap();
    let mut cad: Value =
        serde_json::from_slice(&fs::read(temp.0.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    write(
        &temp.0.join("cad/spacer-source.json"),
        &json!({"kind":"analytical-fixture","dimensions_mm":dimensions,"physical_evidence":false}),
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
        id: "3:abc/x".into(),
        object_id: "model".into(),
        description: "Complete analytical spacer volume".into(),
        lineage: vec!["analytic-spacer".into()],
        mapping: m::FeatureMapping::Direct {
            geometry: request.objects[0].geometry.clone(),
            selector: m::Selector::Bounds {
                min_mm: [0., 0., 0.],
                max_mm: [x, y, height],
            },
        },
    }];
    request.design_freedom.clear();
    request.requirements = vec![m::Requirement {
        id: "solid-spacer".into(),
        purpose: "Keep the complete rectangular spacer".into(),
        class: m::RequirementClass::HardGeometry,
        feature_ids: vec!["3:abc/x".into()],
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

    // Both independently frozen sources bind the SAME exact captured files.
    request.machine.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/machine-q2-0.4.json")).unwrap();
    request.process.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/process-0.16-optimal.json")).unwrap();
    request.material.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/filament-generic-pla.json")).unwrap();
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
    request.slabs.count = ((height - 0.20) / 0.16).round() as u32 + 1;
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
    // Encoded-looking valid local identities are ordinary source data.
    request.objects[0].instance_id = "3:abc/x".into();
    // Distinct target/model PART frames but identical original plate geometry.
    request.finished_target.geometry.source_to_part[0][3] = 2.;
    request.finished_target.geometry.part_to_plate[0][3] = 98.;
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
// Predeclared FS03 decimal-output allowances, shared with sim_direct's small
// cases. This full-object check never crops to a layer, feature or path subset.
fn assert_complete_native_simulation_equivalence(
    prepared: &n::NativeExecution,
    stages: &Path,
    layer_count: usize,
) {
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
    assert_eq!(expected_layers.len(), layer_count);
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
fn stage_writer<'a>(path: &'a Path) -> impl FnMut(&str, &[u8]) -> n::Result<()> + 'a {
    fs::create_dir_all(path).unwrap();
    move |name, bytes| {
        let output = path.join(name);
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::write(output, bytes).unwrap();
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

fn request(small: &m::FrozenPlan, large: &m::FrozenPlan) -> plate::PlateRequest {
    let sources = [small, large]
        .into_iter()
        .map(|s| {
            (
                m::canonical_hash(s).unwrap(),
                plate::PlateSource { frozen: s.clone() },
            )
        })
        .collect();
    let instance =
        |id: &str, s: &m::FrozenPlan, pose: place::BuildPose, origin| plate::PlateInstance {
            id: id.into(),
            source_sha256: m::canonical_hash(s).unwrap(),
            placement: domain(s, vec![pose]),
            choice_index: 0,
            assembly: plate::AssemblyBinding::Declared {
                assembly_id: "spacer-assembly".into(),
                source_plate_to_assembly: plate::AssemblyFrame {
                    axes: [[1, 0, 0], [0, 1, 0], [0, 0, 1]],
                    origin_mm: origin,
                },
            },
        };
    plate::PlateRequest {
        sources,
        instances: vec![
            instance("small", small, pose(0, [-20., 0.]), [-100., -100., 0.]),
            instance("large", large, pose(1, [224., 0.]), [-90., -100., 0.]),
        ],
        accuracy: p::AccuracyPolicy::default(),
        resources: small.request().declaration().resources.clone(),
        machine_fixed_protected_surface_ids: vec![],
    }
}
fn work(request: &plate::PlateRequest) -> p::WorkBudget {
    p::WorkBudget::new(&request.resources).unwrap()
}
fn source_at<'a>(plate: &'a plate::FrozenPlate, id: &str) -> &'a m::FrozenPlan {
    let i = plate
        .request()
        .instances
        .iter()
        .find(|i| i.id == id)
        .unwrap();
    &plate.request().sources[&i.source_sha256].frozen
}
fn local_intents(
    plate: &plate::FrozenPlate,
    stages: &Path,
) -> std::collections::BTreeMap<String, d::DepositionPlan> {
    plate
        .request()
        .instances
        .iter()
        .map(|i| {
            let file = stages.join(format!(
                "instance-{}/intent.json",
                evidence::digest_bytes(i.id.as_bytes())
            ));
            (
                i.id.clone(),
                serde_json::from_slice(&fs::read(file).unwrap()).unwrap(),
            )
        })
        .collect()
}
fn assert_whole(
    plate: &plate::FrozenPlate,
    prepared: &n::PreparedPlate,
    small_layers: usize,
    stages: &Path,
) {
    let route = &prepared.route;
    assert_eq!(prepared.instances.len(), 2);
    assert_eq!(route.intent.objects.len(), 2);
    let ids = route.intent.plate_bindings.as_ref().unwrap();
    assert_eq!(ids.objects.len(), 2);
    assert_eq!(ids.features.len(), 2);
    assert_eq!(ids.source_instances.len(), 2);
    assert_eq!(ids.paths.len(), route.intent.paths.len());
    for map in [&ids.features, &ids.source_instances] {
        assert_eq!(map.values().filter(|p| p.local == "3:abc/x").count(), 2);
        assert_ne!(map.keys().next(), map.keys().next_back());
    }
    let originals = local_intents(plate, stages);
    let mut total_paths = 0;
    for (id, layers, top, xy) in [
        (
            "small",
            small_layers,
            0.20 + (small_layers - 1) as f64 * 0.16,
            [[80., 100.], [88., 104.]],
        ),
        ("large", 4, 0.68, [[116., 100.], [124., 112.]]),
    ] {
        let products = &prepared.instances[id];
        let q = p::Quantizer::new(&plate.request().accuracy).unwrap();
        assert_eq!(products.sections.slabs.len(), layers);
        assert_eq!(products.sections.objects.len(), 1);
        assert_eq!(products.sections.objects[0].len(), layers);
        assert!((products.sections.source_extents[0].top_mm - top).abs() < 1e-14);
        for section in &products.sections.objects[0] {
            let points = section
                .polygons
                .rings()
                .flat_map(|r| r.points.iter())
                .collect::<Vec<_>>();
            assert_eq!(
                [
                    q.mm(points.iter().map(|p| p.x).min().unwrap()),
                    q.mm(points.iter().map(|p| p.y).min().unwrap())
                ],
                xy[0]
            );
            assert_eq!(
                [
                    q.mm(points.iter().map(|p| p.x).max().unwrap()),
                    q.mm(points.iter().map(|p| p.y).max().unwrap())
                ],
                xy[1]
            );
        }
        let local = &originals[id];
        total_paths += local.paths.len();
        assert!(local.plate_bindings.is_none());
        assert_eq!(
            local
                .manufacturing
                .single()
                .unwrap()
                .request()
                .declaration()
                .finished_target,
            *plate.finished_target(id).unwrap()
        );
        let actual = ids
            .paths
            .iter()
            .filter(|(_, v)| v.instance == id)
            .collect::<Vec<_>>();
        assert_eq!(actual.len(), local.paths.len());
        for (global, pair) in actual {
            // Independent lookup, not parsing the encoded spelling for authority.
            let source = &local.paths[&pair.local];
            let path = &route.intent.paths[global];
            assert_eq!(path.points, source.points);
            assert_eq!(path.bead, source.bead);
            assert_eq!(path.stratum, source.stratum);
            assert_eq!(ids.objects[&path.object_id].local, source.object_id);
            assert_eq!(
                route.intent.purposes.as_ref().unwrap().paths[global].path_sha256,
                m::canonical_hash(path).unwrap()
            );
        }
    }
    assert_eq!(route.intent.paths.len(), total_paths);
    assert_eq!(route.foundation.models.len(), total_paths);
    assert!(route.foundation.pins.is_empty());
    assert!(route.foundation.models.iter().all(|w| matches!(
        w.classification,
        threedp_rs::native_foundation::FoundationClass::BedFounded
            | threedp_rs::native_foundation::FoundationClass::SelfSupported { .. }
    )));
    let best = route
        .scheduled
        .best
        .as_ref()
        .expect("One complete feasible schedule for BOTH sources");
    assert_eq!(best.candidate_sha256, plate.candidate_sha256());
    assert_eq!(best.layers.len(), 4);
    assert!(best.nominal_duration_s > 0.);
    assert!(!best.unresolved.is_empty());
    assert!(route.audit.nominal_geometry_verified);
    assert!(
        !route.gates.iter().any(|g| matches!(
            g.code.as_str(),
            "foundation_unclassified" | "incomplete_solid" | "final_layer_adjusted"
        )),
        "{:?}",
        route.gates
    );
    assert_eq!(
        route.audit.gcode_sha256,
        evidence::digest_bytes(route.output.gcode.as_bytes())
    );
    // One contiguous startup and ending; no concatenated per-instance streams.
    let phases = route
        .execution
        .origins
        .iter()
        .map(|o| &o.phase)
        .collect::<Vec<_>>();
    let first_body = phases
        .iter()
        .position(|p| **p != l::Phase::Startup)
        .unwrap();
    assert!(first_body > 0);
    assert!(!phases[first_body..].contains(&&l::Phase::Startup));
    let ending = phases.iter().position(|p| **p == l::Phase::Ending).unwrap();
    assert!(phases[ending..].iter().all(|p| **p == l::Phase::Ending));
}
fn transform(matrix: m::Transform, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| matrix[r][3] + (0..3).map(|k| matrix[r][k] * p[k]).sum::<f64>())
}
fn assert_frames(plate: &plate::FrozenPlate) {
    for i in &plate.request().instances {
        let plate::AssemblyBinding::Declared {
            source_plate_to_assembly: a,
            ..
        } = &i.assembly
        else {
            panic!("Declared assembly expected")
        };
        let target = &source_at(plate, &i.id)
            .request()
            .declaration()
            .finished_target
            .geometry;
        assert_ne!(
            target.source_to_part,
            source_at(plate, &i.id).request().declaration().objects[0]
                .geometry
                .source_to_part
        );
        let point = [1., 2., 0.];
        let original = transform(
            target.part_to_plate,
            transform(target.source_to_part, point),
        );
        let t = &i.placement.allowed[i.choice_index];
        let rotated = match t.quarter_turns_z {
            0 => [original[0], original[1]],
            1 => [-original[1], original[0]],
            _ => panic!(),
        };
        let built = [
            rotated[0] + t.translation_xy_mm[0],
            rotated[1] + t.translation_xy_mm[1],
            original[2],
        ];
        let unshift = [
            built[0] - t.translation_xy_mm[0],
            built[1] - t.translation_xy_mm[1],
        ];
        let restored = match t.quarter_turns_z {
            0 => [unshift[0], unshift[1], built[2]],
            1 => [unshift[1], -unshift[0], built[2]],
            _ => panic!(),
        };
        let assembly = |p: [f64; 3]| {
            std::array::from_fn::<_, 3, _>(|r| {
                a.origin_mm[r] + (0..3).map(|k| f64::from(a.axes[r][k]) * p[k]).sum::<f64>()
            })
        };
        assert_eq!(assembly(original), assembly(restored));
    }
}
// Every case owns fresh complete source directories. No retained test output
// or validation result is shared across independent harness invocations.
struct OriginalPlate {
    small_dir: Temp,
    _large_dir: Temp,
    large: m::FrozenPlan,
    plate: plate::FrozenPlate,
    budget: p::WorkBudget,
    freeze_reads: u64,
}

fn original_plate() -> OriginalPlate {
    let (small_dir, small) = source([8., 4., 0.36]);
    let (_large_dir, large) = source([12., 8., 0.68]);
    let declared = request(&small, &large);
    let mut b = work(&declared);
    let plate = plate::freeze_plate(declared, &mut b).unwrap();
    let freeze_reads = b.completed_source_document_bytes();
    assert!(freeze_reads > 0 && freeze_reads <= plate.request().resources.max_input_bytes);
    assert_eq!(source_at(&plate, "small"), &small);
    assert_eq!(source_at(&plate, "large"), &large);
    assert_ne!(
        plate.target_sha256("small").unwrap(),
        plate.target_sha256("large").unwrap()
    );
    assert_frames(&plate);
    OriginalPlate {
        small_dir,
        _large_dir,
        large,
        plate,
        budget: b,
        freeze_reads,
    }
}

fn compose_original(original: &mut OriginalPlate, name: &str) -> (PathBuf, n::PreparedPlate) {
    let stages = original.small_dir.0.join(name);
    // Continue the exact freeze budget through compose, as in the unsplit test.
    let prepared = plate::compose_plate(
        &original.plate,
        &policy(),
        &machine(),
        &mut original.budget,
        stage_writer(&stages),
    )
    .unwrap();
    write(
        &stages.join("source-read-observation.json"),
        &json!({"freeze_actual_document_bytes":original.freeze_reads,"completed_scopes_actual_document_bytes":original.budget.completed_source_document_bytes(),"per_scope_cap":original.plate.request().resources.max_input_bytes,"note":"Normal compose stages retain their existing independent parser scopes; no whole-route aggregate claim."}),
    );
    assert_whole(&original.plate, &prepared, 2, &stages);
    (stages, prepared)
}

fn edited_plate(original: &OriginalPlate) -> (Temp, plate::FrozenPlate, p::WorkBudget) {
    let plate = &original.plate;
    let large = &original.large;
    // A real edited WHOLE source gets new identities; the untouched large
    // target/source remains byte-for-byte the same, including its full height.
    let (edited_dir, edited) = source([8., 4., 0.52]);
    let next = request(&edited, &large);
    let mut b = work(&next);
    let changed = plate::freeze_plate(next, &mut b).unwrap();
    assert_ne!(changed.candidate_sha256(), plate.candidate_sha256());
    assert_ne!(
        changed.target_sha256("small").unwrap(),
        plate.target_sha256("small").unwrap()
    );
    assert_eq!(source_at(&changed, "large"), source_at(&plate, "large"));
    (edited_dir, changed, b)
}

#[test]
fn two_whole_spacers_keep_distinct_targets_and_reach_one_audited_physics_stream() {
    let mut original = original_plate();
    let (stages, prepared) = compose_original(&mut original, "two-complete");
    assert_complete_native_simulation_equivalence(&prepared.route, &stages, 4);
}

#[test]
fn whole_plate_preserves_complete_adverses_and_edit_binding() {
    let mut original = original_plate();
    let (stages, prepared) = compose_original(&mut original, "complete-adverses");
    let plate = &original.plate;
    let limits = policy().limits;
    prepared
        .route
        .intent
        .validate(&limits)
        .expect("Unmodified complete plate must validate before adverses count");
    let remerged = d::DepositionPlan::from_plate(
        plate.clone(),
        local_intents(&plate, &stages),
        &limits,
        &mut work(plate.request()),
    )
    .expect("Unmodified whole members must remerge under the original resources");
    assert_eq!(remerged, prepared.route.intent);
    let mut swapped = prepared.route.intent.clone();
    let key = swapped
        .plate_bindings
        .as_ref()
        .unwrap()
        .paths
        .keys()
        .next()
        .unwrap()
        .clone();
    let pair = swapped
        .plate_bindings
        .as_mut()
        .unwrap()
        .paths
        .get_mut(&key)
        .unwrap();
    pair.instance = if pair.instance == "small" {
        "large"
    } else {
        "small"
    }
    .into();
    swapped.sha256 = swapped.content_hash().unwrap();
    assert_eq!(
        swapped.validate(&limits).unwrap_err().code,
        "plate_identity"
    );
    let locals_for_limits = local_intents(&plate, &stages);
    let mut capped = limits.clone();
    capped.max_events = prepared.route.intent.paths.len() - 1;
    assert!(
        locals_for_limits
            .values()
            .all(|p| p.paths.len() <= capped.max_events)
    );
    let e = d::DepositionPlan::from_plate(
        plate.clone(),
        locals_for_limits,
        &capped,
        &mut work(plate.request()),
    )
    .unwrap_err();
    assert_eq!(e.code, "budget_exceeded");
    let (_edited_dir, changed, _edited_budget) = edited_plate(&original);
    let mut stale = prepared.route.intent.clone();
    stale.manufacturing = d::NativeManufacturingSource::Plate(changed.clone());
    stale.manufacturing_request_sha256 = changed.request_sha256().into();
    stale.sha256 = stale.content_hash().unwrap();
    assert_eq!(stale.validate(&limits).unwrap_err().code, "plate_binding");
}

#[test]
fn edited_whole_plate_preserves_original_identity_and_reaches_audited_physics() {
    // Compare against a real independently frozen original plate and the SAME
    // complete large source. No cross-test archive or fabricated identity.
    let original = original_plate();
    let (edited_dir, changed, mut b) = edited_plate(&original);
    let stages = edited_dir.0.join("edited-two-complete");
    let regenerated = plate::compose_plate(
        &changed,
        &policy(),
        &machine(),
        &mut b,
        stage_writer(&stages),
    )
    .unwrap();
    assert_whole(&changed, &regenerated, 3, &stages);
    assert_complete_native_simulation_equivalence(&regenerated.route, &stages, 4);
}

#[test]
fn whole_plate_replay_cost_and_strict_source_controls() {
    let mut original = original_plate();
    let (stages, prepared) = compose_original(&mut original, "strict-replay-controls");
    let plate = &original.plate;
    let small_dir = &original.small_dir;
    let limits = policy().limits;
    let mut validation_work = work(plate.request());
    let validation_started = std::time::Instant::now();
    prepared
        .route
        .intent
        .validate_with_budget(&limits, &mut validation_work)
        .expect("Unmodified complete plate must validate before adverses count");
    let validation_seconds = validation_started.elapsed().as_secs_f64();
    let validation_reads = validation_work.completed_source_document_bytes();
    let mut merge_work = work(plate.request());
    let merge_started = std::time::Instant::now();
    let remerged = d::DepositionPlan::from_plate(
        plate.clone(),
        local_intents(&plate, &stages),
        &limits,
        &mut merge_work,
    )
    .expect("Unmodified whole members must remerge under the original resources");
    assert_eq!(remerged, prepared.route.intent);
    // Both entry points must freshly verify the plate plus each local source
    // once. Reopening a plate used to verify every local source FOUR times and
    // regenerate its complete wall/fill stack THREE times. Count actual parser
    // reads, not a wall-clock threshold or a changed request/harness budget.
    let merge_seconds = merge_started.elapsed().as_secs_f64();
    let merge_reads = merge_work.completed_source_document_bytes();
    assert!(merge_reads > 0);
    assert_eq!(validation_reads, merge_reads);
    write(
        &stages.join("plate-validation-cost.json"),
        &json!({"validation_actual_document_bytes":validation_reads,"remerge_actual_document_bytes":merge_reads,"source_read_count_equal":true,"validation_seconds":validation_seconds,"remerge_seconds":merge_seconds,"scope":"fresh plate verification plus one complete replay per member; original resources"}),
    );
    assert_strict_plate_replay(&prepared.route.intent, &limits);
    // An immutable in-memory plan does not freeze its external source files.
    // A prior successful replay must never authorize a later source change.
    let brief = small_dir.0.join("brief/brief.md");
    let original = fs::read(&brief).unwrap();
    let mut changed_bytes = original.clone();
    changed_bytes.extend_from_slice(b"\nchanged after successful plate replay\n");
    fs::write(&brief, changed_bytes).unwrap();
    let changed_result = prepared.route.intent.validate(&limits);
    fs::write(&brief, original).unwrap();
    assert_eq!(changed_result.unwrap_err().code, "stale_source");
    let mut restored_work = work(plate.request());
    prepared
        .route
        .intent
        .validate_with_budget(&limits, &mut restored_work)
        .unwrap();
    assert_eq!(
        restored_work.completed_source_document_bytes(),
        validation_reads
    );
}

// These all start from the complete positive above. Recompute public hashes
// deliberately: independent source/geometry replay must remain authoritative.
fn assert_strict_plate_replay(intent: &d::DepositionPlan, limits: &d::Limits) {
    let mut global_hash = intent.clone();
    global_hash
        .purposes
        .as_mut()
        .unwrap()
        .paths
        .values_mut()
        .next()
        .unwrap()
        .path_sha256 = "0".repeat(64);
    global_hash.sha256 = global_hash.content_hash().unwrap();
    assert_eq!(
        global_hash.validate(limits).unwrap_err().code,
        "plate_replay"
    );

    let mut object = intent.clone();
    object.objects[0].geometry_sha256 = "0".repeat(64);
    object.sha256 = object.content_hash().unwrap();
    assert_eq!(
        object.validate(limits).unwrap_err().code,
        "source_binding_mismatch"
    );

    let mut tighter = limits.clone();
    tighter.max_spans = 1;
    assert_eq!(
        intent.validate(&tighter).unwrap_err().code,
        "budget_exceeded"
    );
    let mut cancelled = p::WorkBudget::new(intent.manufacturing.resources()).unwrap();
    cancelled.cancel();
    assert_eq!(
        intent
            .validate_with_budget(limits, &mut cancelled)
            .unwrap_err()
            .code,
        "cancelled"
    );
}

#[test]
fn independent_sources_refuse_closed_touch_overlap_wrong_frames_profiles_and_budget() {
    let (small_dir, small) = source([8., 4., 0.36]);
    let (_large_dir, large) = source([12., 8., 0.68]);
    let original = request(&small, &large);
    for offset in [[-12., 0.], [-13., 0.]] {
        let mut r = original.clone();
        // small X80..88; independently authored large begins X88 (touch)
        // or X87 (positive overlap). Both source meshes remain whole.
        r.instances[1].placement.allowed = vec![pose(0, offset)];
        let e = plate::freeze_plate(r.clone(), &mut work(&r)).unwrap_err();
        assert_eq!(e.code, "plate_intersection", "{e}");
    }
    for change in 0..6 {
        let mut r = original.clone();
        match change {
            0 => r.instances[0].placement.accuracy.quantum_mm *= 2.,
            1 => r.instances[0].source_sha256 = "0".repeat(64),
            2 => r.instances[0].id = r.instances[1].id.clone(),
            3 => {
                if let plate::AssemblyBinding::Declared {
                    source_plate_to_assembly: a,
                    ..
                } = &mut r.instances[0].assembly
                {
                    a.axes[0][0] = -1;
                }
            }
            4 => {
                if let plate::AssemblyBinding::Declared {
                    source_plate_to_assembly: a,
                    ..
                } = &mut r.instances[0].assembly
                {
                    a.origin_mm[0] = 0.000001;
                }
            }
            5 => {
                if let plate::AssemblyBinding::Declared {
                    source_plate_to_assembly: a,
                    ..
                } = &mut r.instances[0].assembly
                {
                    a.axes[0] = [1, 1, 0];
                }
            }
            _ => unreachable!(),
        }
        let error = plate::freeze_plate(r.clone(), &mut work(&r)).unwrap_err();
        assert_eq!(error.code, "plate_binding", "change {change}: {error}");
    }
    // A real separately frozen profile identity, not just a forged outer SHA.
    let mut declaration = small.request().declaration().clone();
    let copy_profile = small_dir.0.join("distinct-process-profile.json");
    fs::copy(&declaration.process.profile.path, &copy_profile).unwrap();
    declaration.process.profile = evidence::artifact(&copy_profile).unwrap();
    let different = m::freeze(&small_dir.0, declaration).unwrap();
    let r = request(&different, &large);
    assert_eq!(
        plate::freeze_plate(r.clone(), &mut work(&r))
            .unwrap_err()
            .code,
        "unsupported_plate_scope"
    );
    let mut b = work(&original);
    b.cancel();
    assert_eq!(
        plate::freeze_plate(original.clone(), &mut b)
            .unwrap_err()
            .code,
        "cancelled"
    );
    // An honest explicit caller cap: one byte below the source brief alone.
    // Repeated verify/freeze reads must refuse without multiplying allowances.
    let mut near = original.clone();
    let m::WorkspaceSource::Engineered { brief, .. } = &small.request().declaration().source else {
        panic!()
    };
    near.resources.max_input_bytes = fs::metadata(&brief.path).unwrap().len() - 1;
    assert_eq!(
        plate::freeze_plate(near.clone(), &mut work(&near))
            .unwrap_err()
            .code,
        "resource_budget"
    );
    let mut independent = original.clone();
    for i in &mut independent.instances {
        i.assembly = plate::AssemblyBinding::Independent;
    }
    let a = plate::freeze_plate(original.clone(), &mut work(&original)).unwrap();
    let z = plate::freeze_plate(independent.clone(), &mut work(&independent)).unwrap();
    assert_ne!(a.candidate_sha256(), z.candidate_sha256());
    assert_eq!(
        a.finished_target("small").unwrap(),
        z.finished_target("small").unwrap()
    );
    // Request insertion order cannot affect schedule identity.
    let mut reverse = original.clone();
    reverse.instances.reverse();
    let r = plate::freeze_plate(reverse.clone(), &mut work(&reverse)).unwrap();
    assert_eq!(a, r);
    // The wire representation keeps the existing Single shape, but a caller
    // cannot relabel a Plate discriminator and rehash it into a usable source.
    let explicit = d::NativeManufacturingSource::Plate(a.clone());
    assert_eq!(
        explicit.single().unwrap_err().code,
        "unsupported_plate_scope"
    );
    let mut malformed = serde_json::to_value(&a).unwrap();
    malformed["schema"] = json!("3dp/manufacturing-plan/1");
    malformed["candidate_sha256"] = json!("");
    malformed["candidate_sha256"] = json!(m::canonical_hash(&malformed).unwrap());
    let malformed: plate::FrozenPlate = serde_json::from_value(malformed).unwrap();
    assert_eq!(
        plate::verify_plate(&malformed, &mut work(&original))
            .unwrap_err()
            .code,
        "plate_binding"
    );
}
#[test]
fn plate_route_refuses_actual_shroud_collision_and_ambiguous_protection() {
    let (small_dir, small) = source([8., 4., 0.36]);
    let (_large_dir, large) = source([12., 8., 0.68]);
    let r = request(&small, &large);
    let plate = plate::freeze_plate(r.clone(), &mut work(&r)).unwrap();
    let mut configured = policy();
    // Outside the whole large source, nozzle and heater. Its shroud reaches
    // this fixed fixture while depositing the actual outer right wall.
    configured
        .scheduler
        .envelope
        .static_obstacles
        .push(obstacle(
            "shroud-only",
            [124.2, 100., 2.9],
            [124.3, 112., 3.],
        ));
    let stages = small_dir.0.join("blocked-whole-plate");
    let e = plate::compose_plate(
        &plate,
        &configured,
        &machine(),
        &mut work(&r),
        stage_writer(&stages),
    )
    .err()
    .unwrap();
    assert_eq!(e.code, "native_schedule_incomplete", "{e}");
    let mut changed = r.clone();
    changed.instances[0]
        .placement
        .machine_fixed_protected_surface_ids
        .push("undeclared-frame".into());
    assert_eq!(
        plate::freeze_plate(changed.clone(), &mut work(&changed))
            .unwrap_err()
            .code,
        "plate_binding"
    );
}
#[test]
fn single_source_wire_shape_hash_and_retained_native_archive_are_unchanged() {
    // Exact immutable archived native schedule, no implementation-ID rewrite.
    let bytes = include_bytes!("fixtures/fslicer_canonical/full50-native-schedule.json");
    assert_eq!(
        evidence::digest_bytes(bytes),
        "21bcda484d615b3f592c7b4edd3413c1a6a92fce950b71b8e8e7c284452e16b0"
    );
    let reopened: ns::NativeSchedule = serde_json::from_slice(bytes).unwrap();
    let d::ScheduleSource::Native { intent } = &reopened.schedule.source else {
        panic!()
    };
    let source = intent.manufacturing.single().unwrap();
    assert_eq!(
        serde_json::to_vec(&intent.manufacturing).unwrap(),
        serde_json::to_vec(source).unwrap()
    );
    assert!(intent.plate_bindings.is_none());
    // Independent pre-Plate content tuple, with the original concrete source.
    let legacy = m::canonical_hash(&(
        &intent.schema,
        &intent.manufacturing_request_sha256,
        source,
        &intent.objects,
        &intent.features,
        &intent.paths,
        &intent.dependencies,
        &intent.auxiliary,
        &intent.purposes,
    ))
    .unwrap();
    assert_eq!(intent.content_hash().unwrap(), legacy);
    // Compare the old typed object field sequence, including absence of the
    // new optional field; do not compare arbitrary pretty JSON whitespace.
    #[derive(serde::Serialize)]
    struct Legacy<'a> {
        schema: &'a str,
        sha256: &'a str,
        manufacturing_request_sha256: &'a str,
        manufacturing: &'a m::FrozenPlan,
        objects: &'a Vec<d::ObjectIdentity>,
        features: &'a d::FeatureSet,
        paths: &'a std::collections::BTreeMap<String, d::NativePath>,
        dependencies: &'a Vec<d::Dependency>,
        #[serde(skip_serializing_if = "Option::is_none")]
        auxiliary: Option<&'a d::AuxiliaryAdmission>,
        purposes: Option<&'a d::NativePurposeBinding>,
    }
    let old = Legacy {
        schema: &intent.schema,
        sha256: &intent.sha256,
        manufacturing_request_sha256: &intent.manufacturing_request_sha256,
        manufacturing: source,
        objects: &intent.objects,
        features: &intent.features,
        paths: &intent.paths,
        dependencies: &intent.dependencies,
        auxiliary: intent.auxiliary.as_ref(),
        purposes: intent.purposes.as_ref(),
    };
    assert_eq!(
        serde_json::to_vec(intent).unwrap(),
        serde_json::to_vec(&old).unwrap()
    );
    assert_eq!(reopened.events.len(), 553);
    assert_eq!(reopened.layers.len(), 50);
    // Old implementation-bound proofs still have their original gates. Typed
    // reopening/serialization is compatibility, never current replay approval.
}
#[test]
fn actual_separately_frozen_pin_group_is_refused_before_plate_generation() {
    let (dir, small) = source([8., 4., 0.36]);
    let (_large_dir, large) = source([12., 8., 0.68]);
    let mut declaration = small.request().declaration().clone();
    let path = dir.0.join("cad/explicit-pin.stl");
    fs::write(&path, box_stl([1., 1., 0.20])).unwrap();
    let mut geometry = declaration.objects[0].geometry.clone();
    geometry.artifact = evidence::artifact(&path).unwrap();
    declaration.objects.push(m::ManufacturingObject {
        id: "pin".into(),
        instance_id: "explicit-pin".into(),
        role: m::ObjectRole::SacrificialPin,
        geometry: geometry.clone(),
        material_id: declaration.material.id.clone(),
        pin_contacts: vec![m::PinContact {
            model_feature: "3:abc/x".into(),
            pin_feature: "pin-tip".into(),
            gap_mm: 0.16,
            removal_stage: m::AcceptanceStage::AfterRemoval,
        }],
    });
    declaration.features.push(m::Feature {
        id: "pin-tip".into(),
        object_id: "pin".into(),
        description: "Actual authored pin tip; no foundation or removal qualification".into(),
        lineage: vec![geometry.artifact.sha256.clone()],
        mapping: m::FeatureMapping::Direct {
            geometry,
            selector: m::Selector::Bounds {
                min_mm: [0., 0., 0.19],
                max_mm: [1., 1., 0.20],
            },
        },
    });
    let pinned = m::freeze(&dir.0, declaration).unwrap();
    pinned.verify().unwrap();
    let r = request(&pinned, &large);
    let e = plate::freeze_plate(r.clone(), &mut work(&r)).unwrap_err();
    assert_eq!(e.code, "unsupported_plate_scope");
    assert!(e.message.contains("small"));
}

#[test]
fn plate_total_may_exceed_distinct_original_child_caps_without_replacing_them() {
    let (small_dir, small) = source([8., 4., 0.36]);
    let (large_dir, large) = source([12., 8., 0.68]);
    let plate_total = small.request().declaration().resources.max_input_bytes;
    let child = |dir: &Path, source: &m::FrozenPlan, cap| {
        let mut declaration = source.request().declaration().clone();
        declaration.resources.max_input_bytes = cap;
        let frozen = m::freeze(dir, declaration).unwrap();
        frozen.verify().unwrap();
        frozen
    };
    let small = child(&small_dir.0, &small, 1024 * 1024);
    let large = child(&large_dir.0, &large, 2 * 1024 * 1024);
    let original_small = serde_json::to_vec(&small).unwrap();
    let original_large = serde_json::to_vec(&large).unwrap();
    let mut request = request(&small, &large);
    request.resources.max_input_bytes = plate_total;
    assert!(plate_total > small.request().declaration().resources.max_input_bytes);
    assert!(plate_total > large.request().declaration().resources.max_input_bytes);
    let mut b = work(&request);
    let frozen = plate::freeze_plate(request.clone(), &mut b).unwrap();
    let actual = b.completed_source_document_bytes();
    assert!(actual > 1 && actual <= plate_total);
    assert_eq!(
        serde_json::to_vec(source_at(&frozen, "small")).unwrap(),
        original_small
    );
    assert_eq!(
        serde_json::to_vec(source_at(&frozen, "large")).unwrap(),
        original_large
    );
    plate::verify_plate(&frozen, &mut work(&request)).unwrap();
    // The positive measured the exact source reads for the unchanged complete
    // sources. Less than those actual file bytes cannot admit the same plate;
    // child allowances are not added/multiplied to replenish this explicit cap.
    request.resources.max_input_bytes = actual - 1;
    let e = plate::freeze_plate(request.clone(), &mut work(&request)).unwrap_err();
    assert_eq!(e.code, "resource_budget");
}
