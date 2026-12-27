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
        let path = std::env::temp_dir().join(format!("fs13-orientation-{}", uuid::Uuid::new_v4()));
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
// Same complete-source oracle, with the expected authorized small pose explicit.
fn assert_whole(
    plate: &plate::FrozenPlate,
    prepared: &n::PreparedPlate,
    small_layers: usize,
    small_xy: [[f64; 2]; 2],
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
            small_xy,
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

struct WholeSources {
    small_dir: Temp,
    _large_dir: Temp,
    plate: plate::FrozenPlate,
    budget: p::WorkBudget,
}
fn whole_sources() -> WholeSources {
    let (small_dir, small) = source([8., 4., 0.36]);
    let (large_dir, large) = source([12., 8., 0.68]);
    let mut declared = request(&small, &large);
    declared
        .instances
        .iter_mut()
        .find(|i| i.id == "small")
        .unwrap()
        .placement
        .allowed = vec![pose(0, [-20., 0.]), pose(1, [184., 0.])];
    let mut budget = work(&declared);
    let plate = plate::freeze_plate(declared, &mut budget).unwrap();
    WholeSources {
        small_dir,
        _large_dir: large_dir,
        plate,
        budget,
    }
}
fn retained_plate(product: &n::PreparedPlate) -> &plate::FrozenPlate {
    let d::NativeManufacturingSource::Plate(frozen) = &product.route.intent.manufacturing else {
        panic!("Actual composed plate source required")
    };
    frozen
}
fn assert_complete_choice(
    original: &plate::FrozenPlate,
    report: &plate::OrientationReport,
    choice: usize,
    stages: &Path,
) {
    assert!(!report.selection_eligible);
    assert_eq!(report.base_candidate_sha256, original.candidate_sha256());
    assert_eq!(report.instance_id, "small");
    // Identities are crate version + stage names; no source text is hashed.
    // The report still binds the evaluated generator separately from the
    // evaluator.
    assert_eq!(
        report.implementation_sha256,
        evidence::implementation_identity("native_plate_orientation")
    );
    let generator = evidence::implementation_identity("native_plate");
    assert_eq!(report.plate_implementation_sha256, generator);
    assert_eq!(
        serde_json::to_value(original).unwrap()["implementation_sha256"],
        generator
    );
    assert_ne!(
        report.implementation_sha256,
        report.plate_implementation_sha256
    );
    assert!(report.policy_sha256.is_some() && report.machine_sha256.is_some());
    let row = report
        .alternatives
        .iter()
        .find(|r| r.choice_index == choice)
        .unwrap();
    assert_eq!(row.state, plate::OrientationState::Complete);
    assert!(row.failure.code.is_empty());
    let product = row.product.as_ref().unwrap();
    let actual = retained_plate(product);
    let mut expected = original.request().clone();
    expected
        .instances
        .iter_mut()
        .find(|i| i.id == "small")
        .unwrap()
        .choice_index = choice;
    // Includes BOTH complete source catalog entries, original child resources,
    // accuracy/profiles, full placement domains, assembly frames and other pose.
    assert_eq!(actual.request(), &expected);
    for id in ["small", "large"] {
        assert_eq!(
            actual.target_sha256(id).unwrap(),
            original.target_sha256(id).unwrap()
        );
        assert_eq!(
            actual.finished_target(id).unwrap(),
            original.finished_target(id).unwrap()
        );
        assert!(product.instances[id].quality.iter().all(|q| q.accepted));
        assert!(product.instances[id].walls.unresolved.iter().all(|issue| {
            !matches!(
                issue.code.as_str(),
                "resource_budget" | "cancelled" | "source_validation_stage"
            )
        }));
    }
    let xy = match choice {
        0 => [[80., 100.], [88., 104.]],
        1 => [[80., 100.], [84., 108.]],
        _ => panic!("Only the original two declared poses exist"),
    };
    assert_whole(actual, product, 2, xy, stages);
    assert_frames(actual);
    let cost = row.cost.as_ref().unwrap();
    let schedule = product.route.scheduled.best.as_ref().unwrap();
    assert_eq!(cost.nominal_schedule_seconds, schedule.nominal_duration_s);
    assert_eq!(cost.travel_mm, schedule.travel_mm);
    assert_eq!(
        cost.deposited_command_mm3,
        product.route.audit.deposited_command_mm3
    );
    assert!(
        cost.nominal_schedule_seconds > 0.
            && cost.travel_mm > 0.
            && cost.deposited_command_mm3 > 0.
    );
    assert!(
        product
            .route
            .gates
            .iter()
            .any(|g| g.code == "comparative_bounds_unverified")
    );
    let saved: Value =
        serde_json::from_slice(&fs::read(stages.join("gates.json")).unwrap()).unwrap();
    assert_eq!(saved, serde_json::to_value(&product.route.gates).unwrap());
    assert!(!product.route.audit.complete);
}
fn write_choice(stages: &Path, choice: usize, name: &str, bytes: &[u8]) -> n::Result<()> {
    stage_writer(&stages.join(format!("choice-{choice}")))(name, bytes)
}

fn assert_shroud_collision_evidence(base: &plate::FrozenPlate, stages: &Path) {
    let read = |name: &str| fs::read(stages.join(name)).unwrap();
    let schedule_bytes = read("schedule.json");
    let schedule: ns::ScheduleOutcome = serde_json::from_slice(&schedule_bytes).unwrap();
    let intent_bytes = read("intent.json");
    let intent: d::DepositionPlan = serde_json::from_slice(&intent_bytes).unwrap();
    let profile_bytes = read("resolved-schedule-profile.json");
    let profile: ns::ScheduleProfile = serde_json::from_slice(&profile_bytes).unwrap();
    assert_eq!(schedule.candidate_sha256, base.candidate_sha256());
    assert_eq!(schedule.deposition_sha256, intent.sha256);
    assert!(schedule.best.is_none());
    assert!(
        schedule
            .diagnostics
            .iter()
            .any(|d| d.contains("no_feasible_path:"))
    );
    assert!(
        !schedule
            .diagnostics
            .iter()
            .any(|d| d.contains("resource_budget:") || d.contains("cancelled:"))
    );
    assert_eq!(profile.envelope.static_obstacles.len(), 1);
    assert_eq!(profile.envelope.static_obstacles[0].id, "shroud-only-small");
    // FS07 currently keeps a generic no_feasible_path diagnostic, not the
    // obstacle witness. Pin that saved failure to its actual generated span
    // and resolved envelope using the existing continuous sweep checker.
    let mut collision = None;
    let mut budget = work(base.request());
    let bindings = intent.plate_bindings.as_ref().unwrap();
    'paths: for (id, path) in &intent.paths {
        if bindings.paths[id].instance != "small" {
            continue;
        }
        for (index, span) in path.points.windows(2).enumerate() {
            let witnesses = ns::check_motion(
                &profile.envelope,
                &[],
                &[],
                span[0],
                span[1],
                false,
                &mut budget,
            )
            .unwrap();
            if witnesses.iter().any(|w| {
                !w.clear
                    && w.component == "shroud"
                    && w.obstacle.as_deref() == Some("shroud-only-small")
            }) {
                assert!(
                    witnesses
                        .iter()
                        .filter(|w| w.component != "shroud")
                        .all(|w| w.clear)
                );
                let mut without_obstacle = profile.envelope.clone();
                without_obstacle.static_obstacles.clear();
                assert!(
                    ns::check_motion(
                        &without_obstacle,
                        &[],
                        &[],
                        span[0],
                        span[1],
                        false,
                        &mut budget
                    )
                    .unwrap()
                    .iter()
                    .all(|w| w.clear)
                );
                collision = Some(json!({
                    "schedule_sha256":evidence::digest_bytes(&schedule_bytes),
                    "intent_sha256":evidence::digest_bytes(&intent_bytes),
                    "resolved_profile_sha256":evidence::digest_bytes(&profile_bytes),
                    "candidate_sha256":schedule.candidate_sha256,
                    "path_id":id,"span_index":index,"start":span[0],"end":span[1],
                    "witnesses":witnesses,"same_span_without_named_obstacle_clear":true,
                    "scope":"Actual failed scheduler inputs; standalone swept witness, not a replacement full schedule"
                }));
                break 'paths;
            }
        }
    }
    write(
        &stages.join("shroud-collision-evidence.json"),
        &collision.expect("Actual generated small-source span must hit only shroud-only-small"),
    );
}

#[test]
fn shroud_blocked_pose_rotates_complete_plate_and_preserves_both_physics_routes() {
    let mut source = whole_sources();
    let original = serde_json::to_vec(&source.plate).unwrap();
    let mut configured = policy();
    configured
        .scheduler
        .envelope
        .static_obstacles
        .push(obstacle(
            "shroud-only-small",
            [88.2, 100., 2.9],
            [88.3, 104., 3.],
        ));
    let stages = source.small_dir.0.join("shroud-orientations");
    let report = plate::evaluate_orientations(
        &source.plate,
        "small",
        &[2, 1, 0],
        &configured,
        &machine(),
        &mut source.budget,
        |i, name, bytes| write_choice(&stages, i, name, bytes),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&source.plate).unwrap(), original);
    assert_eq!(report.stop, plate::OrientationStop::AlternativesComplete);
    assert_eq!(
        report
            .alternatives
            .iter()
            .map(|r| r.choice_index)
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );
    assert_eq!(
        report.alternatives[0].state,
        plate::OrientationState::Rejected
    );
    assert_eq!(
        report.alternatives[0].failure.code,
        "native_schedule_incomplete"
    );
    assert!(report.alternatives[0].product.is_none() && report.alternatives[0].cost.is_none());
    assert!(stages.join("choice-0/intent.json").is_file());
    assert_shroud_collision_evidence(&source.plate, &stages.join("choice-0"));
    assert_eq!(
        report.alternatives[2].state,
        plate::OrientationState::Rejected
    );
    assert_eq!(report.alternatives[2].failure.code, "placement_domain");
    assert!(report.alternatives[2].product.is_none());
    assert!(!stages.join("choice-2").exists());
    assert_eq!(report.cost_order, [1]);
    assert_complete_choice(&source.plate, &report, 1, &stages.join("choice-1"));
    assert_complete_native_simulation_equivalence(
        &report.alternatives[1].product.as_ref().unwrap().route,
        &stages.join("choice-1"),
        4,
    );
    write(&stages.join("orientations.json"), &report);
}

#[test]
fn two_clear_whole_plate_choices_have_reproducible_cost_order_and_unchanged_qualifications() {
    let mut source = whole_sources();
    let stages = source.small_dir.0.join("two-clear-orientations");
    let configured = policy();
    let report = plate::evaluate_orientations(
        &source.plate,
        "small",
        &[1, 0],
        &configured,
        &machine(),
        &mut source.budget,
        |i, name, bytes| write_choice(&stages, i, name, bytes),
    )
    .unwrap();
    assert_eq!(report.stop, plate::OrientationStop::AlternativesComplete);
    assert_eq!(report.alternatives.len(), 2);
    for i in 0..2 {
        assert_complete_choice(
            &source.plate,
            &report,
            i,
            &stages.join(format!("choice-{i}")),
        );
    }
    let a = report.alternatives[0].product.as_ref().unwrap();
    let z = report.alternatives[1].product.as_ref().unwrap();
    // The candidate objects differ only by the requested pose. Other member's
    // actual full generated geometry, not merely its ID, remains unchanged.
    assert_eq!(
        serde_json::to_vec(&a.instances["large"]).unwrap(),
        serde_json::to_vec(&z.instances["large"]).unwrap()
    );
    assert_ne!(a.route.audit.gcode_sha256, z.route.audit.gcode_sha256);
    let sa = a.route.scheduled.best.as_ref().unwrap();
    let sz = z.route.scheduled.best.as_ref().unwrap();
    assert_ne!(
        (sa.nominal_duration_s, sa.travel_mm),
        (sz.nominal_duration_s, sz.travel_mm)
    );
    let order = sa
        .nominal_duration_s
        .total_cmp(&sz.nominal_duration_s)
        .then(sa.travel_mm.total_cmp(&sz.travel_mm))
        .then(
            a.route
                .audit
                .deposited_command_mm3
                .total_cmp(&z.route.audit.deposited_command_mm3),
        );
    let expected = if order.is_gt() {
        vec![1, 0]
    } else {
        vec![0, 1]
    };
    assert_eq!(report.cost_order, expected);
    assert!(!report.selection_eligible);
    assert!(source.budget.completed_source_document_bytes() > 0);
    write(&stages.join("orientations.json"), &report);
}

#[test]
fn stale_disk_source_and_forged_domain_keep_every_declared_alternative_unattempted() {
    let source = whole_sources();
    let configured = policy();
    let machine = machine();
    let brief = source.small_dir.0.join("brief/brief.md");
    let original = fs::read(&brief).unwrap();
    let mut changed = original.clone();
    changed.extend_from_slice(b"\nchanged after real independent freezes\n");
    fs::write(&brief, changed).unwrap();
    let report = plate::evaluate_orientations(
        &source.plate,
        "small",
        &[0, 1],
        &configured,
        &machine,
        &mut work(source.plate.request()),
        |_, _, _| panic!("Stale source reached generation"),
    )
    .unwrap();
    fs::write(&brief, original).unwrap();
    assert_eq!(report.stop, plate::OrientationStop::InvalidSource);
    assert_eq!(report.terminal_failure.code, "stale_source");
    for row in &report.alternatives {
        assert_eq!(row.state, plate::OrientationState::NotAttempted);
        assert_eq!(row.failure.code, "stale_source");
        assert!(row.product.is_none());
    }
    assert!(report.cost_order.is_empty() && !report.selection_eligible);
    plate::verify_plate(&source.plate, &mut work(source.plate.request())).unwrap();
    let mut forged = serde_json::to_value(&source.plate).unwrap();
    let small = forged["request"]["instances"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|i| i["id"] == "small")
        .unwrap();
    small["placement"]["allowed"][0]["translation_xy_mm"][0] = json!(-19.);
    let forged = serde_json::from_value(forged).unwrap();
    let report = plate::evaluate_orientations(
        &forged,
        "small",
        &[0, 1],
        &configured,
        &machine,
        &mut work(source.plate.request()),
        |_, _, _| panic!("Forged source reached generation"),
    )
    .unwrap();
    assert_eq!(report.stop, plate::OrientationStop::InvalidSource);
    assert_eq!(report.terminal_failure.code, "plate_binding");
    assert_eq!(report.alternatives.len(), 2);
    assert!(
        report
            .alternatives
            .iter()
            .all(|r| r.state == plate::OrientationState::NotAttempted
                && r.failure.code == "plate_binding"
                && r.product.is_none())
    );
}

#[test]
fn cancellation_in_later_trial_preserves_complete_incumbent_and_pending_denominator() {
    let mut source = whole_sources();
    let stages = source.small_dir.0.join("cancel-second-choice");
    let cancel = source.budget.cancellation_handle();
    let report = plate::evaluate_orientations(
        &source.plate,
        "small",
        &[0, 1, 2],
        &policy(),
        &machine(),
        &mut source.budget,
        |i, name, bytes| {
            write_choice(&stages, i, name, bytes)?;
            if i == 1 {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.stop, plate::OrientationStop::Cancelled);
    assert_eq!(report.terminal_failure.code, "cancelled");
    assert_eq!(report.cost_order, [0]);
    assert_complete_choice(&source.plate, &report, 0, &stages.join("choice-0"));
    assert_eq!(
        report.alternatives[1].state,
        plate::OrientationState::Interrupted
    );
    assert_eq!(report.alternatives[1].failure.code, "cancelled");
    assert_eq!(
        report.alternatives[2].state,
        plate::OrientationState::NotAttempted
    );
    assert_eq!(report.alternatives[2].failure.code, "cancelled");
    assert_eq!(source.budget.checkpoint().unwrap_err().code, "cancelled");
    write(&stages.join("orientations.json"), &report);
}

#[test]
fn real_deadline_preserves_the_requested_denominator() {
    let source = whole_sources();
    let configured = policy();
    let machine = machine();
    // Tighten ONLY the caller's ceiling. The frozen plate and child requests
    // keep their original 120-second declarations. No test/harness limit rises.
    let mut tighter = source.plate.request().resources.clone();
    tighter.wall_time_seconds = 1;
    let mut timed = p::WorkBudget::new(&tighter).unwrap();
    let report = plate::evaluate_orientations(
        &source.plate,
        "small",
        &[0, 1],
        &configured,
        &machine,
        &mut timed,
        |_, _, _| {
            std::thread::sleep(std::time::Duration::from_millis(1100));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.stop, plate::OrientationStop::Budget);
    assert_eq!(report.terminal_failure.code, "resource_budget");
    assert!(report.terminal_failure.message.contains("wall-time"));
    assert!(report.alternatives.iter().all(|r| matches!(
        r.state,
        plate::OrientationState::NotAttempted | plate::OrientationState::Interrupted
    )));
    assert_eq!(report.alternatives.len(), 2);
    assert!(
        report
            .alternatives
            .iter()
            .all(|r| r.product.is_none() && r.failure.code == "resource_budget")
    );
    assert!(report.cost_order.is_empty() && !report.selection_eligible);
    assert_eq!(source.plate.request().resources.wall_time_seconds, 120);
    assert!(
        source.plate.request().sources.values().all(|s| s
            .frozen
            .request()
            .declaration()
            .resources
            .wall_time_seconds
            == 120)
    );
}

#[test]
fn stage_retention_error_is_recorded_before_a_later_complete_alternative() {
    let mut source = whole_sources();
    let stages = source.small_dir.0.join("retention-error");
    let mut configured = policy();
    configured.scheduler.envelope.qualification = ns::Qualification::Unverified {
        reasons: vec!["orientation-envelope-unmeasured".into()],
    };
    let report = plate::evaluate_orientations(
        &source.plate,
        "small",
        &[0, 1],
        &configured,
        &machine(),
        &mut source.budget,
        |i, name, bytes| {
            write_choice(&stages, i, name, bytes)?;
            if i == 0 {
                return Err(n::NativeFailure {
                    code: "test_retention_failure".into(),
                    message: "bounded diagnostic é".repeat(400),
                    exit_code: 4,
                    hint: "controlled retention fault".into(),
                    attempt: None,
                });
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.stop, plate::OrientationStop::AlternativesComplete);
    assert_eq!(
        report.alternatives[0].state,
        plate::OrientationState::Rejected
    );
    assert_eq!(
        report.alternatives[0].failure.code,
        "test_retention_failure"
    );
    assert_eq!(report.alternatives[0].failure.exit_code, 4);
    assert!(report.alternatives[0].failure.message_truncated);
    assert!(!report.alternatives[0].failure.code_truncated);
    assert_eq!(report.cost_order, [1]);
    assert!(!report.selection_eligible);
    let product = report.alternatives[1].product.as_ref().unwrap();
    assert_eq!(
        product
            .route
            .scheduled
            .best
            .as_ref()
            .unwrap()
            .profile
            .envelope
            .qualification,
        configured.scheduler.envelope.qualification
    );
    assert!(
        product
            .route
            .gates
            .iter()
            .any(|g| g.code == "unqualified_schedule"
                && g.message.contains("orientation-envelope-unmeasured"))
    );
    assert_complete_choice(&source.plate, &report, 1, &stages.join("choice-1"));
}

#[test]
fn candidate_admission_refuses_duplicate_and_over_cap_lists_without_generation() {
    let source = whole_sources();
    for choices in [&[0, 0][..], &[0, 1, 2, 3][..], &[][..]] {
        let result = plate::evaluate_orientations(
            &source.plate,
            "small",
            choices,
            &policy(),
            &machine(),
            &mut work(source.plate.request()),
            |_, _, _| panic!("Invalid candidate list reached generation"),
        );
        let Err(error) = result else {
            panic!("Invalid choices must refuse")
        };
        assert_eq!(error.code, "placement_domain");
    }
}

#[test]
fn source_edit_after_real_section_stage_is_rechecked_inside_orientation_allowance() {
    let source = whole_sources();
    let stages = source.small_dir.0.join("source-edit-during-generation");
    // Canonical instance order generates large before small. The callback can
    // change an original only after its first actual complete section stage.
    let brief = source._large_dir.0.join("brief/brief.md");
    let original = fs::read(&brief).unwrap();
    let mut changed = false;
    let report = plate::evaluate_orientations(
        &source.plate,
        "small",
        &[0, 1],
        &policy(),
        &machine(),
        &mut work(source.plate.request()),
        |i, name, bytes| {
            write_choice(&stages, i, name, bytes)?;
            if i == 0 && name.ends_with("/sections.json") && !changed {
                let mut altered = original.clone();
                altered.push(b'\n');
                fs::write(&brief, altered).unwrap();
                changed = true;
            }
            Ok(())
        },
    )
    .unwrap();
    assert!(changed, "Actual large-source sections must reach retention");
    assert_eq!(report.stop, plate::OrientationStop::AlternativesComplete);
    assert_eq!(report.alternatives.len(), 2);
    assert_eq!(
        report.alternatives[0].state,
        plate::OrientationState::Rejected
    );
    assert_eq!(
        report.alternatives[0].failure.code,
        "manufacturing_stale_source"
    );
    assert_eq!(
        report.alternatives[1].state,
        plate::OrientationState::Rejected
    );
    assert_eq!(report.alternatives[1].failure.code, "stale_source");
    assert!(report.alternatives.iter().all(|r| r.product.is_none()));
    assert!(report.cost_order.is_empty());
    assert!(!report.selection_eligible);
    assert_eq!(fs::read(&brief).unwrap().len(), original.len() + 1);
}

#[test]
fn source_edit_after_real_quality_stage_is_rechecked_by_intent_construction() {
    let source = whole_sources();
    let stages = source.small_dir.0.join("source-edit-after-quality");
    let brief = source._large_dir.0.join("brief/brief.md");
    let original = fs::read(&brief).unwrap();
    let mut changed = false;
    let report = plate::evaluate_orientations(
        &source.plate,
        "small",
        &[0, 1],
        &policy(),
        &machine(),
        &mut work(source.plate.request()),
        |i, name, bytes| {
            write_choice(&stages, i, name, bytes)?;
            if i == 0 && name.ends_with("/quality.json") && !changed {
                let mut altered = original.clone();
                altered.push(b'\n');
                fs::write(&brief, altered).unwrap();
                changed = true;
            }
            Ok(())
        },
    )
    .unwrap();
    assert!(changed, "Actual large-source quality must reach retention");
    assert_eq!(report.stop, plate::OrientationStop::AlternativesComplete);
    assert_eq!(report.alternatives.len(), 2);
    assert_eq!(
        report.alternatives[0].state,
        plate::OrientationState::Rejected
    );
    assert_eq!(
        report.alternatives[0].failure.code,
        "manufacturing_stale_source"
    );
    assert_eq!(
        report.alternatives[1].state,
        plate::OrientationState::Rejected
    );
    assert_eq!(report.alternatives[1].failure.code, "stale_source");
    assert!(report.alternatives.iter().all(|r| r.product.is_none()));
    assert!(report.cost_order.is_empty());
    assert!(!report.selection_eligible);
    assert_eq!(fs::read(&brief).unwrap().len(), original.len() + 1);
}
