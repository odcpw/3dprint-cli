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
        let path =
            std::env::temp_dir().join(format!("fs13-plate-package-{}", uuid::Uuid::new_v4()));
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
    prediction: &threedp_rs::sim_engine::plate::PlatePrediction,
    execution: &l::ExecutionPlan,
    audit: &l::AuditReport,
    stages: &Path,
    layer_count: usize,
) {
    use std::collections::{BTreeMap, BTreeSet};
    const COORD_MM: f64 = 1.1e-6;
    const VOLUME_MM3: f64 = 1e-6;
    const TIME_S: f64 = 1e-5;
    const FIELD_ABS: f64 = 1e-5;
    let direct = &prediction.direct;
    let emitted = &prediction.emitted;
    assert_eq!(prediction.reconciliation["matches"], true);
    assert_eq!(prediction.reconciliation["optimizer_eligible"], false);
    assert_eq!(
        prediction.reconciliation["timing"]["total_time_s"],
        Value::Null
    );
    for route in prediction.reconciliation["attribution"]["routes"]
        .as_array()
        .unwrap()
    {
        assert!(
            route["deposited_spans_by_instance"]["small"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert!(
            route["deposited_spans_by_instance"]["large"]
                .as_u64()
                .unwrap()
                > 0
        );
    }
    // Existing test's immutable failure workspace keeps these exact paired
    // diagnostics if any whole-plan invariant below fails.
    write(&stages.join("fs09-direct-report.json"), &direct.report);
    write(&stages.join("fs09-emitted-report.json"), &emitted.report);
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
    let expected = execution
        .events
        .iter()
        .zip(&execution.origins)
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
    let d::ScheduleSource::Native { intent } = &execution.schedule.source else {
        panic!("Whole plate lost its native intent");
    };
    let owners = &intent.plate_bindings.as_ref().unwrap().objects;
    for report in [&direct.report, &emitted.report] {
        let mut instance_strata = BTreeMap::<String, BTreeSet<String>>::new();
        for row in report["deposition_input"]["moves"].as_array().unwrap() {
            if row["process"]["kind"] != "extrude"
                || row["process"]["extrusion_mm"].as_f64().unwrap_or(0.) <= 0.
            {
                continue;
            }
            let Some(object) = row["origin"]["object_id"].as_str() else {
                continue;
            };
            if let Some(owner) = owners.get(object) {
                instance_strata
                    .entry(owner.instance.clone())
                    .or_default()
                    .insert(row["origin"]["stratum"]["id"].as_str().unwrap().to_owned());
            }
        }
        assert_eq!(instance_strata["small"].len(), 2);
        assert_eq!(instance_strata["large"].len(), 4);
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
            - audit.desired_mm3)
            .abs()
            <= VOLUME_MM3
    );
    // Simulation cannot erase the captured-machine qualification gaps retained
    // by the whole native composition and independent final-output audit.
    assert!(!audit.complete && !audit.unresolved.is_empty());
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

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> T {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn prefix(id: &str) -> String {
    format!("instance-{}", evidence::digest_bytes(id.as_bytes()))
}
struct Published {
    small: Temp,
    large: Temp,
    frozen: plate::FrozenPlate,
    options: n::RunOptions,
    path: PathBuf,
    sha: String,
    outcome: n::RunOutcome,
}
fn published() -> Published {
    published_with_caps(None)
}
fn published_with_caps(caps: Option<[u64; 2]>) -> Published {
    let (small, mut sf) = source([8., 4., 0.36]);
    let (large, mut lf) = source([12., 8., 0.68]);
    let plate_total = sf.request().declaration().resources.max_input_bytes;
    if let Some(caps) = caps {
        for ((dir, source), cap) in [(&small.0, &mut sf), (&large.0, &mut lf)]
            .into_iter()
            .zip(caps)
        {
            let mut declaration = source.request().declaration().clone();
            declaration.resources.max_input_bytes = cap;
            *source = m::freeze(dir, declaration).unwrap();
        }
    }
    let mut request = request(&sf, &lf);
    request.resources.max_input_bytes = plate_total;
    let frozen = plate::freeze_plate(request.clone(), &mut work(&request)).unwrap();
    let options = n::RunOptions {
        workspace: small.0.clone(),
        plan: small.0.join("frozen-plate.json"),
        policy: small.0.join("native-policy.json"),
        reference_gcode: root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
    };
    write(&options.plan, &frozen);
    write(&options.policy, &policy());
    let outcome = n::run_plate(
        &options,
        "small",
        &d::Limits::default(),
        &n::ReaderResources::default(),
    )
    .unwrap();
    assert_eq!(outcome.payload["pipeline_completed"], true);
    assert_eq!(outcome.payload["selection_eligible"], false);
    assert_eq!(outcome.exit_code, 1);
    let path = PathBuf::from(outcome.payload["attempt"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), small.0.join("print"));
    assert_eq!(
        load::<Value>(&path.join("result.json"))["state"],
        "needs_attention"
    );
    assert_eq!(
        fs::read(path.join("frozen-plan.json")).unwrap(),
        fs::read(&options.plan).unwrap()
    );
    let sha = outcome.payload["native_package"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    Published {
        small,
        large,
        frozen,
        options,
        path,
        sha,
        outcome,
    }
}
fn inspect(path: &Path, sha: &str) -> n::Result<n::PackageInspection> {
    n::inspect_package_with_resources(
        path,
        sha,
        &d::Limits::default(),
        &n::ReaderResources::default(),
    )
}
fn assert_error(result: n::Result<n::PackageInspection>, code: &str, exit: i32) {
    let error = result.unwrap_err();
    assert_eq!(error.code, code, "{error}");
    assert_eq!(error.exit_code, exit, "{error}");
}
fn rewrite_manifest(path: &Path, edit: impl FnOnce(&mut Value)) -> String {
    let file = path.join("native-package.json");
    let mut value: Value = load(&file);
    edit(&mut value);
    write(&file, &value);
    evidence::artifact(&file).unwrap().sha256
}
fn rebind_member(manifest: &mut Value, path: &Path, name: &str) {
    let artifact = evidence::artifact(&path.join(name)).unwrap();
    manifest["members"][name]["sha256"] = json!(artifact.sha256);
    manifest["members"][name]["bytes"] = json!(fs::metadata(path.join(name)).unwrap().len());
}
fn altered(p: &Published, edit: impl FnOnce(&Path, &mut Value)) -> (Temp, String) {
    let temp = Temp::new();
    copy(&p.path, &temp.0);
    let sha = rewrite_manifest(&temp.0, |manifest| edit(&temp.0, manifest));
    (temp, sha)
}
fn assert_complete_archive(
    p: &Published,
    dir: &Path,
    reopened: &n::ReopenedNative,
    expected_machine: &l::MachineProfile,
) {
    let inspection = &reopened.inspection;
    assert!(
        inspection.byte_integrity_verified
            && inspection.semantic_replay_verified
            && inspection.pipeline_completed
    );
    assert!(!inspection.selection_eligible);
    assert!(inspection.target_sha256.is_none());
    assert_eq!(
        inspection.gates,
        serde_json::from_value::<Vec<n::Gate>>(p.outcome.payload["gates"].clone()).unwrap()
    );
    assert!(
        inspection
            .gates
            .iter()
            .any(|g| g.code == "comparative_bounds_unverified")
    );
    let binding = inspection.plate.as_ref().unwrap();
    assert_eq!(binding.owner_instance, "small");
    assert_eq!(binding.source_caps.len(), 2);
    assert_eq!(binding.targets.len(), 2);
    assert_eq!(binding.assemblies.len(), 2);
    for instance in &p.frozen.request().instances {
        assert_eq!(binding.assemblies[&instance.id], instance.assembly);
    }
    for (id, source) in &p.frozen.request().sources {
        assert_eq!(
            binding.source_caps[id],
            source.frozen.request().declaration().resources
        );
    }
    for id in ["small", "large"] {
        assert_eq!(binding.targets[id], p.frozen.target_sha256(id).unwrap());
    }
    let d::ScheduleSource::Native { intent } = &reopened.execution.schedule.source else {
        panic!("native source lost")
    };
    assert_eq!(
        intent.manufacturing,
        d::NativeManufacturingSource::Plate(p.frozen.clone())
    );
    let identities = intent.plate_bindings.as_ref().unwrap();
    assert_eq!(identities.objects.len(), 2);
    assert_eq!(identities.features.len(), 2);
    assert_eq!(identities.source_instances.len(), 2);
    assert_eq!(identities.paths.len(), intent.paths.len());
    assert_eq!(
        identities
            .features
            .values()
            .filter(|v| v.local == "3:abc/x")
            .count(),
        2
    );
    let mut count = 0;
    for (id, layers, top, bounds) in [
        ("small", 2, 0.36, [[80., 100.], [88., 104.]]),
        ("large", 4, 0.68, [[116., 100.], [124., 112.]]),
    ] {
        let stages = dir.join(prefix(id));
        let sections: Value = load(&stages.join("sections.json"));
        let local: d::DepositionPlan = load(&stages.join("intent.json"));
        let quality: Vec<Value> = load(&stages.join("quality.json"));
        assert_eq!(quality.len(), layers);
        assert_eq!(sections["slabs"].as_array().unwrap().len(), layers);
        assert_eq!(sections["objects"].as_array().unwrap().len(), 1);
        assert_eq!(sections["objects"][0].as_array().unwrap().len(), layers);
        assert!((sections["source_extents"][0]["top_mm"].as_f64().unwrap() - top).abs() < 1e-14);
        assert_eq!(
            local
                .manufacturing
                .single()
                .unwrap()
                .request()
                .declaration()
                .finished_target,
            *p.frozen.finished_target(id).unwrap()
        );
        let q = p::Quantizer::new(&p.frozen.request().accuracy).unwrap();
        for section in sections["objects"][0].as_array().unwrap() {
            let polygons: p::PolygonSet =
                serde_json::from_value(section["polygons"].clone()).unwrap();
            let points = polygons.rings().flat_map(|r| &r.points).collect::<Vec<_>>();
            assert_eq!(
                [
                    q.mm(points.iter().map(|p| p.x).min().unwrap()),
                    q.mm(points.iter().map(|p| p.y).min().unwrap())
                ],
                bounds[0]
            );
            assert_eq!(
                [
                    q.mm(points.iter().map(|p| p.x).max().unwrap()),
                    q.mm(points.iter().map(|p| p.y).max().unwrap())
                ],
                bounds[1]
            );
        }
        let paths = identities
            .paths
            .iter()
            .filter(|(_, v)| v.instance == id)
            .collect::<Vec<_>>();
        assert_eq!(paths.len(), local.paths.len());
        count += paths.len();
        for (global, original) in paths {
            assert_eq!(
                intent.paths[global].points,
                local.paths[&original.local].points
            );
            assert_eq!(intent.paths[global].bead, local.paths[&original.local].bead);
            assert_eq!(
                intent.paths[global].stratum,
                local.paths[&original.local].stratum
            );
        }
    }
    assert_eq!(count, intent.paths.len());
    // The entire originally resolved machine/options/runtime assumptions survive.
    let archived_execution: l::ExecutionPlan = load(&dir.join("execution.json"));
    assert_eq!(reopened.execution, archived_execution);
    // Captured outside the source-only archive scope; the external reference
    // G-code is intentionally not a plate source and cannot be reopened here.
    assert_eq!(reopened.execution.machine, *expected_machine);
    assert_eq!(
        reopened.output.gcode.as_bytes(),
        fs::read(dir.join("native.gcode")).unwrap()
    );
    assert!(reopened.audit.nominal_geometry_verified);
    assert_eq!(reopened.audit.gcode_sha256, inspection.gcode_sha256);
    assert_eq!(
        reopened.audit.machine_comparison["bounded_machine_scope"]["state"],
        "checked_selected_fields"
    );
    assert!(reopened.audit.machine_comparison["bounded_machine_scope"]["unqualified_reference_differences"]
        .as_array().unwrap().iter().all(|row| {
            !matches!(row.as_str(), Some("feed_policy" | "acceleration_policy" | "extrusion_reset_policy"))
        }));
    assert!(
        !inspection
            .gates
            .iter()
            .any(|g| g.code == "machine_consequential_unverified")
    );
    let machine_rows = reopened.audit.machine_comparison["checks"]
        .as_array()
        .unwrap();
    let temperature = machine_rows
        .iter()
        .find(|row| row["id"] == "temperature_policy")
        .unwrap();
    assert_eq!(temperature["state"], "source_rule_conformant");
    assert_eq!(
        temperature["qualification"]["rule"],
        "captured_redundant_bed_setpoint/v1"
    );
    assert_eq!(
        temperature["qualification"]["reference_lines"],
        json!([27, 189])
    );
    assert_eq!(temperature["reference"].as_array().unwrap().len(), 4);
    assert_eq!(temperature["native"].as_array().unwrap().len(), 3);
    assert_eq!(temperature["reference"][3], temperature["reference"][0]);
    assert!(
        !reopened
            .audit
            .unresolved
            .iter()
            .any(|reason| { reason.starts_with("reference_difference/temperature_policy:") })
    );
    for (id, rule) in [
        ("feed_policy", "captured_q2_native_feed_cap/v1"),
        ("acceleration_policy", "captured_q2_m204_cap/v1"),
        ("extrusion_reset_policy", "native_g92_e0_reset/v1"),
    ] {
        let row = machine_rows.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(row["state"], "source_rule_conformant", "{id}");
        assert_eq!(row["qualification"]["rule"], rule);
        assert_eq!(
            row["qualification"]["exact_output_sha256"],
            reopened.audit.gcode_sha256
        );
        assert_ne!(row["reference"], row["native"]);
        assert!(
            !reopened
                .audit
                .unresolved
                .iter()
                .any(|reason| reason.starts_with(&format!("reference_difference/{id}:")))
        );
    }
    for id in [
        "retraction_policy",
        "body_machine_actions",
        "terminal_body_actions",
    ] {
        let row = machine_rows.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(row["state"], "unqualified_difference", "{id}");
        assert!(
            reopened
                .audit
                .unresolved
                .iter()
                .any(|reason| reason.starts_with(&format!("reference_difference/{id}:")))
        );
    }
    assert!(!inspection.gates.iter().any(|g| matches!(
        g.code.as_str(),
        "incomplete_solid" | "foundation_unclassified"
    )));
    let phases = reopened
        .execution
        .origins
        .iter()
        .map(|o| &o.phase)
        .collect::<Vec<_>>();
    let body = phases
        .iter()
        .position(|p| **p != l::Phase::Startup)
        .unwrap();
    assert!(body > 0 && !phases[body..].contains(&&l::Phase::Startup));
    let end = phases.iter().position(|p| **p == l::Phase::Ending).unwrap();
    assert!(phases[end..].iter().all(|p| **p == l::Phase::Ending));
}

#[test]
fn native_material_accounting_uses_reimported_commands_and_bound_profile_only() {
    let p = published();
    let execution: l::ExecutionPlan = load(&p.path.join("execution.json"));
    let audit: l::AuditReport = load(&p.path.join("audit.json"));
    let accounting = &audit.native_process["material_accounting"];
    assert_eq!(accounting["schema"], "3dp/native-material-accounting/1");
    assert_eq!(
        accounting["gcode_sha256"],
        evidence::digest(&p.path.join("native.gcode")).unwrap()
    );
    assert_eq!(accounting["execution_sha256"], execution.sha256);
    assert_eq!(
        accounting["deposited_command_mm3"],
        audit.deposited_command_mm3
    );
    assert_eq!(accounting["density_g_cm3"], 1.2);
    assert_eq!(
        accounting["density_source"]["profile_pointer"],
        "/filament_density/0"
    );
    assert_eq!(accounting["declared_tool_material"]["0"], "example-polymer");
    assert_eq!(
        accounting["source_material_profile"]["sha256"],
        source_at(&p.frozen, "small")
            .request()
            .declaration()
            .material
            .profile
            .sha256
    );
    let profile: Value = load(
        &source_at(&p.frozen, "small")
            .request()
            .declaration()
            .material
            .profile
            .path,
    );
    assert_eq!(profile["filament_density"][0], "1.2");
    assert!(accounting["loaded_tool_material"].is_null());
    assert!(accounting["physical_delivered_grams"].is_null());
    assert_eq!(
        accounting["nominal_command_grams"].as_f64().unwrap(),
        audit.deposited_command_mm3 * 1.2 / 1000.
    );
    let objects = accounting["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 2);
    let d::ScheduleSource::Native { intent } = &execution.schedule.source else {
        panic!("Native source lost");
    };
    let mut summed = 0.;
    let mut features_seen = 0;
    for row in objects {
        let id = row["object_id"].as_str().unwrap();
        assert!(intent.objects.iter().any(|object| object.id == id));
        assert_eq!(row["tool"], 0);
        assert_eq!(row["declared_material_id"], "example-polymer");
        let mm3 = row["deposited_command_mm3"].as_f64().unwrap();
        assert!(mm3 > 0.);
        assert_eq!(
            row["nominal_command_grams"].as_f64().unwrap(),
            mm3 * 1.2 / 1000.
        );
        summed += mm3;
        for (feature, volume) in row["feature_coverage_mm3"].as_object().unwrap() {
            features_seen += 1;
            assert!(volume.as_f64().unwrap() > 0.);
            assert!(
                intent
                    .features
                    .features
                    .iter()
                    .any(|f| f.id == feature.as_str() && f.object_id == id)
            );
        }
    }
    assert!(features_seen >= 2);
    assert!((summed - audit.deposited_command_mm3).abs() < 1e-8);
    let replayed = n::with_replayed_package(
        &p.path,
        &p.sha,
        &d::Limits::default(),
        &n::ReaderResources::default(),
        |reopened| Ok(reopened.audit.native_process["material_accounting"].clone()),
    )
    .unwrap();
    assert_eq!(replayed, accounting.clone());
    assert!(!p.outcome.payload["selection_eligible"].as_bool().unwrap());
    assert!(
        p.outcome.payload["gates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| { g["code"] == "comparative_bounds_unverified" })
    );

    // Rebind changed sidecar bytes and its own content hash; exact command
    // replay still refuses changed material/tool claims.
    for field in ["material", "tool"] {
        let (changed, sha) = altered(&p, |dir, manifest| {
            let mut sidecar: l::Sidecar = load(&dir.join("subspans.json"));
            let command = sidecar
                .commands
                .iter_mut()
                .find(|c| c.origin.phase == l::Phase::Deposition)
                .unwrap();
            if field == "material" {
                command.event.material_id = Some("different-material".into());
            } else {
                command.event.tool = Some(1);
            }
            sidecar.sha256 = sidecar.content_hash().unwrap();
            write(&dir.join("subspans.json"), &sidecar);
            rebind_member(manifest, dir, "subspans.json");
            let mut audit: l::AuditReport = load(&dir.join("audit.json"));
            audit.sidecar_sha256 = sidecar.sha256;
            write(&dir.join("audit.json"), &audit);
            rebind_member(manifest, dir, "audit.json");
        });
        assert_error(inspect(&changed.0, &sha), "native_replay_mismatch", 5);
    }
    let (changed_gcode, sha) = altered(&p, |dir, manifest| {
        let path = dir.join("native.gcode");
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend_from_slice(b"; changed after independent audit\n");
        fs::write(&path, bytes).unwrap();
        rebind_member(manifest, dir, "native.gcode");
        let mut sidecar: l::Sidecar = load(&dir.join("subspans.json"));
        sidecar.gcode_sha256 = evidence::digest(&path).unwrap();
        sidecar.sha256 = sidecar.content_hash().unwrap();
        write(&dir.join("subspans.json"), &sidecar);
        rebind_member(manifest, dir, "subspans.json");
        let mut audit: l::AuditReport = load(&dir.join("audit.json"));
        audit.gcode_sha256 = sidecar.gcode_sha256;
        audit.sidecar_sha256 = sidecar.sha256;
        write(&dir.join("audit.json"), &audit);
        rebind_member(manifest, dir, "audit.json");
    });
    assert_error(inspect(&changed_gcode.0, &sha), "native_replay_mismatch", 5);
    let (changed_profile, sha) = altered(&p, |dir, manifest| {
        let source = source_at(&p.frozen, "small")
            .request()
            .declaration()
            .material
            .profile
            .path
            .to_str()
            .unwrap()
            .to_owned();
        let archived = manifest["sources"][source.as_str()]["path"]
            .as_str()
            .unwrap();
        let path = dir.join(archived);
        let mut profile: Value = load(&path);
        profile["filament_density"] = json!(["1.3"]);
        write(&path, &profile);
    });
    assert_error(inspect(&changed_profile.0, &sha), "stale_hash", 5);
    let (changed_hash, sha) = altered(&p, |_, manifest| {
        manifest["members"]["audit.json"]["sha256"] = json!("0".repeat(64));
    });
    assert_error(inspect(&changed_hash.0, &sha), "stale_hash", 5);
}

#[test]
fn whole_plate_archive_relocates_reopens_and_evaluates_both_actual_physics_routes() {
    let p = published();
    let relocated = Temp::new();
    copy(&p.path, &relocated.0);
    let external = Temp::new();
    let calibration = external.0.join("legacy-calibration.toml");
    fs::write(&calibration, "[simulation]\ncompliance_scale = 1.0\n").unwrap();
    let model_artifact = json!(
        evidence::artifact(
            &root()
                .parent()
                .unwrap()
                .join("profiles/sim/q2-pla-generic.toml")
        )
        .unwrap()
    );
    let calibration_artifact = json!(evidence::artifact(&calibration).unwrap());
    let expected_machine = machine();
    let small_hidden = p.small.0.with_extension("hidden");
    let large_hidden = p.large.0.with_extension("hidden");
    fs::rename(&p.small.0, &small_hidden).unwrap();
    fs::rename(&p.large.0, &large_hidden).unwrap();
    // Catch unwinds only to restore independently owned workspaces, then resume.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (execution, audit) = n::with_replayed_package(
            &relocated.0,
            &p.sha,
            &d::Limits::default(),
            &n::ReaderResources::default(),
            |reopened| {
                assert!(!p.small.0.exists() && !p.large.0.exists());
                assert_complete_archive(&p, &relocated.0, reopened, &expected_machine);
                Ok((reopened.execution.clone(), reopened.audit.clone()))
            },
        )?;
        let prediction = threedp_rs::sim_engine::plate::predict_package(
            &relocated.0,
            &p.sha,
            &threedp_rs::sim_engine::run::SimOptions {
                thermal: "lumped".into(),
                ambient_c: Some(35.),
                element_mm: 0.5,
                raster_mm: 0.1,
                max_elements: 200_000,
                calibration: Some(calibration.clone()),
                ..Default::default()
            },
            &threedp_rs::sim_engine::direct::DirectOptions::default(),
            &n::ReaderResources::default(),
        )?;
        for report in [&prediction.direct.report, &prediction.emitted.report] {
            assert_eq!(report["model"]["sources"]["model"], model_artifact);
            assert_eq!(
                report["model"]["sources"]["calibration"],
                calibration_artifact
            );
            assert_eq!(report["model"]["calibrated"], false);
        }
        assert_complete_native_simulation_equivalence(
            &prediction,
            &execution,
            &audit,
            &relocated.0,
            4,
        );
        Ok::<(), n::NativeFailure>(())
    }));
    fs::rename(&small_hidden, &p.small.0).unwrap();
    fs::rename(&large_hidden, &p.large.0).unwrap();
    match result {
        Ok(result) => result.unwrap(),
        Err(error) => std::panic::resume_unwind(error),
    }
    assert_eq!(
        evidence::artifact(&p.path.join("native-package.json"))
            .unwrap()
            .sha256,
        p.sha
    );
    // A normal downstream validation again consults disk after resolver expiry.
    let mesh = source_at(&p.frozen, "small")
        .request()
        .declaration()
        .objects[0]
        .geometry
        .artifact
        .path
        .clone();
    let saved = fs::read(&mesh).unwrap();
    fs::write(&mesh, b"stale original after archive scope").unwrap();
    let refused = plate::verify_plate(&p.frozen, &mut work(p.frozen.request()));
    fs::write(&mesh, &saved).unwrap();
    let refused = refused.unwrap_err();
    assert_eq!(refused.code, "stale_source");
    assert_eq!(refused.exit_code, 5);
    plate::verify_plate(&p.frozen, &mut work(p.frozen.request())).unwrap();
}

#[test]
fn native_plate_readiness_replays_real_archive_and_keeps_every_selection_gate() {
    let p = published();
    let record_path = p.path.join("result.json");
    let mut record: Value = load(&record_path);
    record["gate_detail_padding"] = json!("x".repeat(1024 * 1024));
    write(&record_path, &record);
    assert!(fs::metadata(&record_path).unwrap().len() > 1024 * 1024);
    let gcode = p.path.join("native.gcode");
    let state = threedp_rs::readiness::slice_readiness(&p.path);
    assert_eq!(state["state"], "blocked");
    assert_eq!(state["kind"], "native_route_package");
    assert_eq!(state["package"]["sha256"], p.sha);
    assert_eq!(state["gcode"]["sha256"], evidence::digest(&gcode).unwrap());
    let checks = state["checks"].as_array().unwrap();
    assert!(
        checks
            .iter()
            .any(|c| c["id"] == "native_archive" && c["state"] == "pass")
    );
    assert!(
        checks
            .iter()
            .any(|c| c["id"] == "native_history_layout" && c["state"] == "pass")
    );
    assert!(
        checks
            .iter()
            .any(|c| c["id"] == "native_selection_eligibility" && c["state"] == "fail")
    );
    assert_eq!(
        checks
            .iter()
            .filter(|c| c["id"].as_str().unwrap().starts_with("native_gate/"))
            .count(),
        p.outcome.payload["gates"].as_array().unwrap().len()
    );
    let refusal =
        threedp_rs::readiness::select_cas(&gcode, "Review native package", "none").unwrap_err();
    assert_eq!(refusal.code, "slice_not_ready");
    assert!(!p.path.parent().unwrap().join("selections").exists());

    let saved = fs::read(&gcode).unwrap();
    fs::write(&gcode, b"changed final commands").unwrap();
    let stale = threedp_rs::readiness::slice_readiness(&p.path);
    fs::write(&gcode, saved).unwrap();
    assert_eq!(stale["state"], "blocked");
    assert!(
        stale["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "evidence" && c["state"] == "stale")
    );

    let complete_record: Value = load(&record_path);
    let mut failed_record = complete_record.clone();
    failed_record["state"] = json!("failed");
    failed_record["error"] = json!({"code":"controlled_failure"});
    write(&record_path, &failed_record);
    let failed = threedp_rs::readiness::slice_readiness(&p.path);
    assert!(failed["checks"].as_array().unwrap().iter().any(|c| {
        c["id"] == "evidence" && c["state"] == "fail" && c["code"] == "controlled_failure"
    }));
    fs::remove_file(&record_path).unwrap();
    let unfinished = threedp_rs::readiness::slice_readiness(&p.path);
    assert!(unfinished["checks"].as_array().unwrap().iter().any(|c| {
        c["id"] == "evidence" && c["state"] == "unmeasured" && c["code"] == "attempt_unfinished"
    }));
    write(&record_path, &complete_record);

    #[cfg(unix)]
    {
        let manifest = p.path.join("native-package.json");
        let copy_path = p.path.join("native-package-copy.json");
        fs::copy(&manifest, &copy_path).unwrap();
        fs::remove_file(&manifest).unwrap();
        std::os::unix::fs::symlink(&copy_path, &manifest).unwrap();
        let redirected = threedp_rs::readiness::slice_readiness(&p.path);
        assert!(
            redirected["checks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| { c["id"] == "evidence" && c["state"] == "stale" })
        );
        fs::remove_file(&manifest).unwrap();
        fs::rename(&copy_path, &manifest).unwrap();
    }
    let saved_record = fs::read(&record_path).unwrap();
    let mut changed_record: Value = serde_json::from_slice(&saved_record).unwrap();
    changed_record["payload"]["native_package"]["sha256"] = json!("f".repeat(64));
    write(&record_path, &changed_record);
    let stale_record = threedp_rs::readiness::slice_readiness(&p.path);
    fs::write(&record_path, saved_record).unwrap();
    assert_eq!(stale_record["state"], "blocked");
    assert!(
        stale_record["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "evidence" && c["state"] == "stale")
    );

    let history_parent = p.path.parent().unwrap();
    assert_eq!(
        threedp_rs::readiness::selection_check(&gcode, true)["state"],
        "unmeasured"
    );
    let folder = history_parent.join("selections");
    fs::create_dir(&folder).unwrap();
    // This is a history-shape regression, not a selected native positive: the
    // actual replay above remains ineligible and select_cas refused it.
    let first = folder.join("000001.json");
    let v3 = json!({"schema":"3dp/slice-selection/3","kind":"native_route_package",
        "reason":"constructed history token only","workspace":history_parent.parent().unwrap().canonicalize().unwrap(),
        "workspace_layout":"engineered","previous_selection_sha256":null,
        "gcode":evidence::artifact(&gcode).unwrap(),
        "package":evidence::artifact(&p.path.join("native-package.json")).unwrap(),
        "package_sha256":p.sha,"record":evidence::artifact(&record_path).unwrap()});
    evidence::write_json(&first, &v3).unwrap();
    assert_eq!(
        threedp_rs::readiness::current_selection_in(history_parent).unwrap()["selected"],
        v3
    );
    for change in 0..7 {
        let mut invalid = v3.clone();
        match change {
            0 => invalid["workspace_layout"] = json!("artwork"),
            1 => invalid["package"]["path"] = json!(gcode),
            2 => invalid["record"]["path"] = json!(p.path.join("start.json")),
            3 => invalid["gcode"]["path"] = json!(p.path.join("other.gcode")),
            4 => invalid["package_sha256"] = json!("f".repeat(64)),
            5 => invalid["record"]["sha256"] = json!("bad"),
            6 => invalid["previous_selection_sha256"] = json!("f".repeat(64)),
            _ => unreachable!(),
        }
        fs::write(&first, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert_eq!(
            threedp_rs::readiness::current_selection_in(history_parent)
                .unwrap_err()
                .code,
            "invalid_history",
            "change {change}"
        );
        fs::write(&first, serde_json::to_vec(&v3).unwrap()).unwrap();
    }
    let first_sha = evidence::digest(&first).unwrap();
    let second = folder.join("000002.json");
    let mut successor = v3.clone();
    successor["previous_selection_sha256"] = json!(first_sha);
    fs::write(&second, serde_json::to_vec(&successor).unwrap()).unwrap();
    assert_eq!(
        threedp_rs::readiness::current_selection_in(history_parent).unwrap()["selected"],
        successor
    );
    assert_eq!(
        threedp_rs::readiness::select_cas(
            &gcode,
            "Still ineligible",
            &evidence::digest(&second).unwrap()
        )
        .unwrap_err()
        .code,
        "slice_not_ready"
    );
    assert!(!folder.join("000003.json").exists());
    let selected = threedp_rs::readiness::selection_check(&gcode, true);
    assert_eq!(selected["state"], "stale", "{selected}");
    assert!(
        selected["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| { c["id"] == "native_selection_eligibility" && c["state"] == "fail" })
    );
    let mut wrong_workspace = successor.clone();
    wrong_workspace["workspace"] = json!(p.path.clone());
    fs::write(&second, serde_json::to_vec(&wrong_workspace).unwrap()).unwrap();
    assert!(threedp_rs::readiness::current_selection_in(history_parent).is_ok());
    assert_eq!(
        threedp_rs::readiness::selection_check(&gcode, true)["state"],
        "stale"
    );
    fs::write(&second, serde_json::to_vec(&successor).unwrap()).unwrap();
    let saved_result = fs::read(&record_path).unwrap();
    fs::remove_file(&record_path).unwrap();
    assert_eq!(
        threedp_rs::readiness::selection_check(&gcode, true)["state"],
        "stale"
    );
    fs::write(&record_path, saved_result).unwrap();
    let saved_result = fs::read(&record_path).unwrap();
    fs::write(&record_path, b"changed terminal result").unwrap();
    assert_eq!(
        threedp_rs::readiness::selection_check(&gcode, true)["state"],
        "stale"
    );
    fs::write(&record_path, saved_result).unwrap();
    let saved_manifest = fs::read(p.path.join("native-package.json")).unwrap();
    fs::write(p.path.join("native-package.json"), b"changed package").unwrap();
    assert_eq!(
        threedp_rs::readiness::selection_check(&gcode, true)["state"],
        "stale"
    );
    fs::write(p.path.join("native-package.json"), saved_manifest).unwrap();
    let saved_gcode = fs::read(&gcode).unwrap();
    fs::write(&gcode, b"changed final G-code").unwrap();
    assert_eq!(
        threedp_rs::readiness::selection_check(&gcode, true)["state"],
        "stale"
    );
    fs::write(&gcode, saved_gcode).unwrap();

    // A moved v3 token remains a readable CAS predecessor; its old absolute
    // selection binding fails the gate, and an ineligible package still cannot
    // be selected in the new workspace.
    let moved = p.small.0.with_extension("relocated");
    fs::rename(&p.small.0, &moved).unwrap();
    let relocated = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let history = moved.join("print");
        let gcode = history
            .join(p.path.file_name().unwrap())
            .join("native.gcode");
        let token = history.join("selections/000002.json");
        assert_eq!(
            threedp_rs::readiness::current_selection_in(&history).unwrap()["selected"],
            successor
        );
        assert_eq!(
            threedp_rs::readiness::selection_check(&gcode, true)["state"],
            "stale"
        );
        assert_eq!(
            threedp_rs::readiness::select_cas(
                &gcode,
                "Review relocated package",
                &evidence::digest(&token).unwrap()
            )
            .unwrap_err()
            .code,
            "slice_not_ready"
        );
    }));
    fs::rename(&moved, &p.small.0).unwrap();
    if let Err(error) = relocated {
        std::panic::resume_unwind(error);
    }
}

#[test]
fn native_plate_physics_cli_publishes_both_complete_reports_but_withholds_eligibility() {
    let p = published();
    let temp = Temp::new();
    let limits_path = temp.0.join("limits.json");
    let resources_path = temp.0.join("resources.json");
    write(&limits_path, &d::Limits::default());
    write(&resources_path, &n::ReaderResources::default());
    let args = |output: &Path, resources: &Path, extra: &[&str]| {
        let mut values = vec![
            "simulate".into(),
            "native-plate".into(),
            p.path.display().to_string(),
            "--sha256".into(),
            p.sha.clone(),
            "--output".into(),
            output.display().to_string(),
            "--limits".into(),
            limits_path.display().to_string(),
            "--resources".into(),
            resources.display().to_string(),
            "--thermal".into(),
            "lumped".into(),
        ];
        values.extend(extra.iter().map(|value| (*value).into()));
        values
    };
    let output = temp.0.join("two-route-physics");
    let (code, cli) = plate_cli_run(&args(
        &output,
        &resources_path,
        &["--max-elements", "200000", "--no-dynamics"],
    ));
    assert_eq!(code, 1);
    assert_eq!(cli["command"], "simulate native-plate");
    assert_eq!(cli["error"]["code"], "physics_gates_pending");
    assert_eq!(cli["pipeline_completed"], true);
    assert_eq!(cli["selection_eligible"], false);
    assert_eq!(
        cli["selection_eligible"],
        cli["package"]["selection_eligible"]
    );
    assert_eq!(cli["optimizer_eligible"], false);
    assert_eq!(cli["reconciliation"]["matches"], true);
    assert_eq!(
        cli["reconciliation"]["unknown_fields"],
        json!(["simulated_delivered_mm3"])
    );
    assert_eq!(cli["reconciliation"]["optimizer_eligible"], false);
    assert_eq!(cli["reconciliation"]["package_sha256"], p.sha);
    assert_eq!(
        cli["reader_resources"],
        json!(n::ReaderResources::default())
    );
    assert_eq!(cli["limits"], json!(d::Limits::default()));
    assert_eq!(cli["simulation_options"]["max_elements"], 200000);
    assert_eq!(cli["simulation_options"]["dynamics"], false);
    assert!(
        cli["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning["code"] == "native_plate_ineligible")
    );
    let complete = output.join("complete");
    let reconciliation: Value = load(&complete.join("reconciliation.json"));
    assert_eq!(reconciliation["schema"], "3dp/native-plate-physics/1");
    assert_eq!(reconciliation, cli["reconciliation"]);
    for route in ["direct", "emitted"] {
        let report_path = complete.join(route).join("simulation.json");
        let report: Value = load(&report_path);
        assert_eq!(report["schema"], "3dp/simulation/1");
        if route == "emitted" {
            assert_eq!(report["gcode"]["sha256"], cli["package"]["gcode_sha256"]);
        } else {
            assert!(report["gcode"].is_null());
        }
        assert_eq!(cli[route]["report"]["path"], json!(report_path));
        assert_eq!(
            cli[route]["report"]["sha256"],
            evidence::artifact(&report_path).unwrap().sha256
        );
        assert!(complete.join(route).join("physics-scope.json").is_file());
    }
    assert!(!output.join("failure.json").exists());
    let manifest_before = fs::read(complete.join("reconciliation.json")).unwrap();
    let (code, conflict) = plate_cli_run(&args(&output, &resources_path, &[]));
    assert_eq!(code, 5);
    assert_eq!(conflict["error"]["code"], "output_exists");
    assert!(conflict.get("output").is_none());
    assert_eq!(
        fs::read(complete.join("reconciliation.json")).unwrap(),
        manifest_before
    );

    let invalid_output = temp.0.join("invalid-physics-bounds");
    let (code, invalid) = plate_cli_run(&args(
        &invalid_output,
        &resources_path,
        &["--element-mm", "0"],
    ));
    assert_eq!(code, 2);
    assert_eq!(invalid["error"]["code"], "invalid_argument");
    assert!(!invalid_output.exists());
    for (flag, value) in [("--raster-mm", "0"), ("--max-elements", "3000001")] {
        let path = temp
            .0
            .join(format!("invalid-{}", flag.trim_start_matches("--")));
        let (code, invalid) = plate_cli_run(&args(&path, &resources_path, &[flag, value]));
        assert_eq!(code, 2);
        assert_eq!(invalid["error"]["code"], "invalid_argument");
        assert!(!path.exists());
    }
    let narrow_resources = temp.0.join("narrow-resources.json");
    write(
        &narrow_resources,
        &n::ReaderResources {
            memory_bytes: 1,
            wall_time_seconds: 120,
        },
    );
    let refused_output = temp.0.join("reader-refusal");
    let (code, refused) = plate_cli_run(&args(&refused_output, &narrow_resources, &[]));
    assert_eq!(code, 1);
    assert_eq!(refused["error"]["code"], "resource_budget");
    assert_eq!(refused["output"], json!(refused_output));
    assert_eq!(
        load::<Value>(&refused_output.join("failure.json"))["code"],
        "resource_budget"
    );
    assert!(!refused_output.join("complete").exists());
    assert!(fs::read_dir(&refused_output).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".pending-")
    }));
    assert!(!p.path.join("authorisation.json").exists());
    assert!(!p.path.join("input-selection.json").exists());
}

#[test]
fn native_plate_physics_flags_and_report_schema_are_discoverable() {
    let (code, capabilities) = plate_cli_run(&["capabilities".into()]);
    assert_eq!(code, 0);
    assert_eq!(
        capabilities["native_slice"]["physics"]["command"],
        "simulate native-plate"
    );
    assert_eq!(
        capabilities["native_slice"]["physics"]["report_schema"],
        "3dp/native-plate-physics/1"
    );
    let (code, help) = plate_cli_run(&["simulate".into(), "native-plate".into(), "--help".into()]);
    assert_eq!(code, 0);
    let help = help["help"].as_str().unwrap();
    for flag in [
        "--limits",
        "--resources",
        "--max-elements",
        "--element-mm",
        "--raster-mm",
        "--no-dynamics",
    ] {
        assert!(
            help.contains(flag),
            "Missing {flag} from native-plate help: {help}"
        );
    }
}

#[test]
fn plate_archive_refuses_missing_stale_and_redirected_child_sources() {
    let p = published(); // Real publication includes independent positive replay.
    let source = source_at(&p.frozen, "small")
        .request()
        .declaration()
        .objects[0]
        .geometry
        .artifact
        .path
        .to_str()
        .unwrap()
        .to_owned();
    let (missing, sha) = altered(&p, |_, m| {
        m["sources"].as_object_mut().unwrap().remove(&source);
    });
    assert_error(inspect(&missing.0, &sha), "missing_source", 5);
    let refused = threedp_rs::sim_engine::plate::predict_package(
        &missing.0,
        &sha,
        &threedp_rs::sim_engine::run::SimOptions::default(),
        &threedp_rs::sim_engine::direct::DirectOptions::default(),
        &n::ReaderResources::default(),
    )
    .err()
    .expect("Missing archived source must stop before prediction");
    assert_eq!(
        (refused.code.as_str(), refused.exit_code),
        ("missing_source", 5)
    );
    let prediction_dir = missing.0.join("refused-physics");
    let (code, cli) = plate_cli_run(&[
        "simulate".into(),
        "native-plate".into(),
        missing.0.display().to_string(),
        "--sha256".into(),
        sha.clone(),
        "--output".into(),
        prediction_dir.display().to_string(),
    ]);
    assert_eq!(code, 5);
    assert_eq!(cli["command"], "simulate native-plate");
    assert_eq!(cli["error"]["code"], "missing_source");
    assert_eq!(cli["output"], json!(prediction_dir));
    assert!(
        cli["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("Retain this immutable attempt")
    );
    assert!(
        cli["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("failure.json")
    );
    assert_eq!(
        load::<Value>(&prediction_dir.join("failure.json"))["code"],
        "missing_source"
    );
    assert!(!prediction_dir.join("complete").exists());
    assert!(Path::new(&source).is_file()); // No fallback to the still-present source.
    let (absent_blob, sha) = altered(&p, |dir, m| {
        fs::remove_file(dir.join(m["sources"][&source]["path"].as_str().unwrap())).unwrap();
    });
    assert_error(inspect(&absent_blob.0, &sha), "io_error", 3);
    let (stale, sha) = altered(&p, |dir, m| {
        let blob = dir.join(m["sources"][&source]["path"].as_str().unwrap());
        let mut bytes = fs::read(&blob).unwrap();
        bytes[0] ^= 1;
        fs::write(blob, bytes).unwrap();
    });
    assert_error(inspect(&stale.0, &sha), "stale_hash", 5);
    let (forged, sha) = altered(&p, |dir, m| {
        let relative = m["sources"][&source]["path"].as_str().unwrap().to_owned();
        let blob = dir.join(relative);
        let mut bytes = fs::read(&blob).unwrap();
        bytes[0] ^= 1;
        fs::write(&blob, &bytes).unwrap();
        m["sources"][&source]["sha256"] = json!(evidence::digest_bytes(&bytes));
    });
    assert_error(inspect(&forged.0, &sha), "missing_source", 5);
    let (redirected, sha) = altered(&p, |_, m| {
        let other = source_at(&p.frozen, "large")
            .request()
            .declaration()
            .objects[0]
            .geometry
            .artifact
            .path
            .to_str()
            .unwrap()
            .to_owned();
        m["aliases"][&source] = json!(other);
    });
    assert_error(inspect(&redirected.0, &sha), "missing_source", 5);
}

#[test]
fn plate_archive_refuses_forged_target_owner_child_cap_and_reader_allowance() {
    let p = published();
    for edit in 0..5 {
        let (bad, sha) = altered(&p, |dir, m| match edit {
            0 => m["plate"]["targets"]["small"] = json!(p.frozen.target_sha256("large").unwrap()),
            1 => m["plate"]["owner_instance"] = json!("missing"),
            2 => {
                let key = m["plate"]["source_caps"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .next()
                    .unwrap()
                    .clone();
                m["plate"]["source_caps"][key]["max_input_bytes"] = json!(1);
            }
            3 => {
                let mut frozen: Value = load(&dir.join("frozen-plan.json"));
                let key = frozen["request"]["sources"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .next()
                    .unwrap()
                    .clone();
                frozen["request"]["sources"][key]["frozen"]["request"]["declaration"]["resources"]
                    ["max_input_bytes"] = json!(1);
                write(&dir.join("frozen-plan.json"), &frozen);
                rebind_member(m, dir, "frozen-plan.json");
                m["frozen_plan_sha256"] = m["members"]["frozen-plan.json"]["sha256"].clone();
            }
            4 => m["plate"]["assemblies"]["small"] = m["plate"]["assemblies"]["large"].clone(),
            _ => unreachable!(),
        });
        assert_error(
            inspect(&bad.0, &sha),
            if edit == 1 {
                "plate_binding"
            } else {
                "package_binding"
            },
            if edit == 1 { 1 } else { 5 },
        );
    }
    for ceiling in [
        n::ReaderResources {
            memory_bytes: 2 * 1024 * 1024 * 1024 - 1,
            wall_time_seconds: 120,
        },
        n::ReaderResources {
            memory_bytes: 2 * 1024 * 1024 * 1024,
            wall_time_seconds: 119,
        },
    ] {
        assert_error(
            n::inspect_package_with_resources(&p.path, &p.sha, &d::Limits::default(), &ceiling),
            "resource_budget",
            1,
        );
    }
    let manifest: Value = load(&p.path.join("native-package.json"));
    let total: u64 = manifest["sources"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v["bytes"].as_u64().unwrap())
        .sum();
    assert!(total > 1 && total <= p.frozen.request().resources.max_input_bytes);
    let mut limits = d::Limits::default();
    limits.max_input_bytes = total - 1;
    assert_error(
        n::inspect_package_with_resources(&p.path, &p.sha, &limits, &n::ReaderResources::default()),
        "resource_budget",
        1,
    );
    // An owner mismatch is rejected before reserving/publishing another attempt.
    let mut wrong = p.options.clone();
    wrong.workspace = p.large.0.clone();
    let error = n::run_plate(
        &wrong,
        "small",
        &d::Limits::default(),
        &n::ReaderResources::default(),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("workspace_mismatch", 2)
    );
    assert!(error.attempt.is_none());
}

#[test]
fn plate_archive_refuses_missing_swapped_and_forged_instance_members() {
    let p = published();
    let small = format!("{}/sections.json", prefix("small"));
    let large = format!("{}/sections.json", prefix("large"));
    let (missing, sha) = altered(&p, |_, m| {
        m["members"].as_object_mut().unwrap().remove(&small);
    });
    assert_error(inspect(&missing.0, &sha), "missing_member", 5);
    let (swapped, sha) = altered(&p, |_, m| {
        m["members"][&small] = m["members"][&large].clone();
    });
    assert_error(inspect(&swapped.0, &sha), "package_binding", 5);
    let (forged, sha) = altered(&p, |dir, m| {
        fs::copy(dir.join(&large), dir.join(&small)).unwrap();
        rebind_member(m, dir, &small);
    });
    // Inventory hashes are all internally consistent; actual regeneration must
    // refuse the wrong complete source's sections at the first retained stage.
    assert_error(inspect(&forged.0, &sha), "native_replay_mismatch", 5);
}

#[test]
fn plate_archive_refuses_rehashed_schedule_replay_and_gate_erasure() {
    let p = published();
    let (bad, sha) = altered(&p, |dir, m| {
        let mut schedule: Value = load(&dir.join("schedule.json"));
        schedule["candidate_sha256"] = json!("0".repeat(64));
        write(&dir.join("schedule.json"), &schedule);
        rebind_member(m, dir, "schedule.json");
    });
    assert_error(inspect(&bad.0, &sha), "schedule_binding", 5);
    let (erased, sha) = altered(&p, |_, m| {
        m["gates"] = json!([]);
        m["selection_eligible"] = json!(true);
    });
    assert_error(inspect(&erased.0, &sha), "native_replay_mismatch", 5);
}

#[test]
fn plate_archive_evaluation_refusal_releases_scoped_source_resolver() {
    let p = published();
    // A rejected callback still tears down the same resolver, permitting the
    // next independently checked archive scope. No blanket verified state.
    let failure = n::with_replayed_package(
        &p.path,
        &p.sha,
        &d::Limits::default(),
        &n::ReaderResources::default(),
        |_| -> n::Result<()> {
            Err(n::NativeFailure {
                code: "evaluation_refused".into(),
                message: "controlled consumer refusal".into(),
                exit_code: 1,
                hint: "retain archive".into(),
                attempt: None,
            })
        },
    )
    .unwrap_err();
    assert_eq!(failure.code, "evaluation_refused");
    assert!(inspect(&p.path, &p.sha).unwrap().semantic_replay_verified);
}

#[test]
fn whole_plate_archive_keeps_distinct_child_caps_and_deduplicates_shared_sources() {
    let p = published_with_caps(Some([1024 * 1024, 2 * 1024 * 1024]));
    let inspected = inspect(&p.path, &p.sha).unwrap();
    let binding = inspected.plate.as_ref().unwrap();
    for (id, cap) in [("small", 1024 * 1024), ("large", 2 * 1024 * 1024)] {
        let instance = p
            .frozen
            .request()
            .instances
            .iter()
            .find(|i| i.id == id)
            .unwrap();
        assert_eq!(
            binding.source_caps[&instance.source_sha256].max_input_bytes,
            cap
        );
        assert!(p.frozen.request().resources.max_input_bytes > cap);
        assert_eq!(
            source_at(&p.frozen, id)
                .request()
                .declaration()
                .resources
                .max_input_bytes,
            cap
        );
        assert_eq!(
            source_at(&p.frozen, id)
                .request()
                .declaration()
                .resources
                .wall_time_seconds,
            120
        );
    }
    let manifest: Value = load(&p.path.join("native-package.json"));
    let sources = manifest["sources"].as_object().unwrap();
    let original = source_at(&p.frozen, "small").request().declaration();
    let mut shared_bytes = 0;
    for artifact in [
        &original.machine.profile,
        &original.process.profile,
        &original.material.profile,
    ] {
        let key = artifact.path.to_str().unwrap();
        assert_eq!(
            sources.keys().filter(|path| path.as_str() == key).count(),
            1
        );
        assert_eq!(sources[key]["sha256"], artifact.sha256);
        shared_bytes += sources[key]["bytes"].as_u64().unwrap();
    }
    assert!(shared_bytes > 0);
    let own = |dir: &Path| {
        sources
            .iter()
            .filter(|(path, _)| Path::new(path).starts_with(dir))
            .map(|(_, v)| v["bytes"].as_u64().unwrap())
            .sum::<u64>()
    };
    let total: u64 = sources.values().map(|v| v["bytes"].as_u64().unwrap()).sum();
    assert_eq!(total, own(&p.small.0) + own(&p.large.0) + shared_bytes);
    assert!(own(&p.small.0) + shared_bytes <= 1024 * 1024);
    assert!(own(&p.large.0) + shared_bytes <= 2 * 1024 * 1024);
    assert!(total <= p.frozen.request().resources.max_input_bytes);
    assert_eq!(
        load::<Value>(&p.path.join("source-index.json"))["sources"],
        manifest["sources"]
    );
}

#[test]
fn plate_archive_refuses_child_closure_over_cap_and_retains_terminal_attempt() {
    let (small, original) = source([8., 4., 0.36]);
    let (_large, large) = source([12., 8., 0.68]);
    // Preserve both complete geometries. The editable source records a real
    // opaque dependency beyond FS01's direct document set; archive closure must
    // still honor this child's original input cap, even under a larger plate.
    let dependency = small.0.join("cad/editable-dependency.bin");
    fs::write(&dependency, vec![0x5au8; 1024 * 1024]).unwrap();
    let editable_path = small.0.join("cad/spacer-source.json");
    let mut editable: Value = load(&editable_path);
    editable["dependency"] = json!(evidence::artifact(&dependency).unwrap());
    write(&editable_path, &editable);
    let cad_path = small.0.join("cad/spacer.cad-part.json");
    let mut cad: Value = load(&cad_path);
    cad["source"] = json!(evidence::artifact(&editable_path).unwrap());
    write(&cad_path, &cad);
    let mut declaration = original.request().declaration().clone();
    let m::WorkspaceSource::Engineered { cad, .. } = &mut declaration.source else {
        unreachable!()
    };
    *cad = evidence::artifact(&cad_path).unwrap();
    declaration.resources.max_input_bytes = 1024 * 1024;
    let sf = m::freeze(&small.0, declaration).unwrap();
    sf.verify().unwrap();
    let mut request = request(&sf, &large);
    request.resources.max_input_bytes = 16 * 1024 * 1024;
    let frozen = plate::freeze_plate(request.clone(), &mut work(&request)).unwrap();
    plate::verify_plate(&frozen, &mut work(&request)).unwrap();
    let options = n::RunOptions {
        workspace: small.0.clone(),
        plan: small.0.join("frozen-plate.json"),
        policy: small.0.join("native-policy.json"),
        reference_gcode: root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
    };
    write(&options.plan, &frozen);
    write(&options.policy, &policy());
    let error = n::run_plate(
        &options,
        "small",
        &d::Limits::default(),
        &n::ReaderResources::default(),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("resource_budget", 1)
    );
    assert!(
        error.message.contains("original child input allowance"),
        "{error}"
    );
    let attempt = error
        .attempt
        .as_ref()
        .expect("failure belongs to an immutable attempt");
    assert_eq!(
        load::<Value>(&attempt.join("result.json"))["state"],
        "failed"
    );
    assert_eq!(
        fs::read(attempt.join("frozen-plan.json")).unwrap(),
        fs::read(&options.plan).unwrap()
    );
    assert_eq!(
        fs::read(attempt.join("policy.json")).unwrap(),
        fs::read(&options.policy).unwrap()
    );
    assert!(!attempt.join("native-package.json").exists());
    assert_eq!(source_at(&frozen, "large"), &large);
    assert_eq!(
        source_at(&frozen, "small")
            .request()
            .declaration()
            .finished_target,
        original.request().declaration().finished_target
    );
}

#[test]
fn plate_archive_refuses_schema_binding_mismatches_after_real_publication() {
    let p = published(); // Both complete sources, generation and independent self-replay.
    let manifest: Value = load(&p.path.join("native-package.json"));
    assert_eq!(manifest["schema"], "3dp/native-route-package/2");
    assert!(manifest["plate"].is_object());
    for schema_one_with_binding in [true, false] {
        let (bad, sha) = altered(&p, |_, manifest| {
            if schema_one_with_binding {
                manifest["schema"] = json!("3dp/native-route-package/1");
            } else {
                manifest.as_object_mut().unwrap().remove("plate");
            }
        });
        // Rehash only these internally well-formed schema/binding edits, so the
        // external digest check cannot mask the intended discriminator refusal.
        assert_ne!(sha, p.sha);
        assert_error(inspect(&bad.0, &sha), "unsupported_package", 2);
    }
    assert_eq!(
        evidence::artifact(&p.path.join("native-package.json"))
            .unwrap()
            .sha256,
        p.sha
    );
}

#[test]
fn whole_plate_capture_binds_two_source_features_to_two_specimens_and_compares() {
    use threedp_rs::{
        capture::{
            learning, native as capture,
            store::{Store, read as store_read, resolve_ref, stamp, write as store_write},
        },
        sim_engine::{direct, run::SimOptions},
    };

    let p = published();
    let reopened = n::read_package_with_resources(
        &p.path,
        &p.sha,
        &d::Limits::default(),
        &n::ReaderResources::default(),
    )
    .unwrap();
    let d::ScheduleSource::Native { intent } = &reopened.execution.schedule.source else {
        panic!("Verified plate execution lost native intent");
    };
    let bindings = intent.plate_bindings.as_ref().unwrap();
    let scoped = |instance: &str| {
        let local = &source_at(&p.frozen, instance)
            .request()
            .declaration()
            .features[0]
            .id;
        bindings
            .features
            .iter()
            .find(|(_, pair)| pair.instance == instance && &pair.local == local)
            .map(|(id, _)| id.clone())
            .expect("Verified plate supplies this exact instance/local feature")
    };
    let ids = [
        ("small", "small-01", scoped("small")),
        ("large", "large-01", scoped("large")),
    ];
    assert_ne!(ids[0].2, ids[1].2);
    let temp = Temp::new();
    let store = Store::new(temp.0.join("capture-store")).unwrap();
    let context = temp.0.join("plate-context.json");
    store_write(
        &context,
        &json!({"schema":"3dp/capture-context/1","project":"two-plate-spacers-software",
            "conversation":"software-test-no-physical-run",
            "specimens":[{"id":"small-01"},{"id":"large-01"}],
            "material":{"polymer":"PLA"},"nozzle_mm":0.4}),
    )
    .unwrap();
    let options = capture::NativePrepareOptions {
        package_directory: p.path.clone(),
        expected_package_sha256: p.sha.clone(),
        context,
        fresh_output_directory: temp.0.join("plate-capture"),
        reader: n::ReaderResources::default(),
        simulation: SimOptions {
            thermal: "lumped".into(),
            max_elements: 200_000,
            ..Default::default()
        },
        direct: direct::DirectOptions::default(),
        features: ids
            .iter()
            .map(|(_, specimen, id)| capture::NativeFeatureObservation {
                feature_id: id.clone(),
                specimen_id: (*specimen).into(),
                kind: "volume".into(),
                axis: None,
            })
            .collect(),
    };
    let record = capture::prepare(&store, &options).unwrap();
    assert_eq!(record["schema"], "3dp/capture-input/1");
    assert_eq!(record["local_preparation"]["selected"], false);
    assert_eq!(record["local_preparation"]["print_authorized"], false);
    let report =
        store_read(&resolve_ref(&record["prediction_before_print"], &store.root).unwrap()).unwrap();
    assert_eq!(report["prediction_kind"], "prospective_model");
    assert_eq!(report["optimizer_eligibility"]["eligible"], false);
    assert_eq!(report["gcode"]["sha256"], reopened.inspection.gcode_sha256);
    let rows = report["features"]["features"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let frozen_value = serde_json::to_value(&p.frozen).unwrap();
    for (instance, specimen, id) in &ids {
        let row = rows
            .iter()
            .find(|row| row["id"].as_str() == Some(id.as_str()))
            .unwrap();
        assert_eq!(row["specimen"], *specimen);
        assert!(row["value"].as_f64().unwrap() > 0.);
        let selector = &row["selector"];
        let feature = intent
            .features
            .features
            .iter()
            .find(|f| f.id == *id)
            .unwrap();
        assert_eq!(
            selector["box_mm"],
            json!([feature.bounds.min.0, feature.bounds.max.0])
        );
        assert_eq!(selector["object"], feature.object_id);
        let pair = bindings.features.get(id).unwrap();
        assert_eq!(pair.instance, *instance);
        let source = source_at(&p.frozen, instance);
        let original = p
            .frozen
            .request()
            .instances
            .iter()
            .find(|i| i.id == *instance)
            .unwrap();
        let placed = frozen_value["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == *instance)
            .unwrap();
        let native = &selector["native_feature"];
        assert_eq!(native["instance"], *instance);
        assert_eq!(native["local_feature"], pair.local);
        assert_eq!(native["request_sha256"], source.request_sha256());
        assert_ne!(source.request_sha256(), p.frozen.request_sha256());
        assert_eq!(native["plate_request_sha256"], p.frozen.request_sha256());
        assert_eq!(native["source_sha256"], original.source_sha256);
        assert_eq!(
            native["placed_candidate_sha256"],
            placed["placed_candidate_sha256"]
        );
        assert_eq!(
            native["target_sha256"],
            p.frozen.target_sha256(instance).unwrap()
        );
        assert_eq!(native["geometry_sha256"], feature.geometry_sha256);
    }
    let retained = record["assets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["original_name"] == "native-capture.json")
        .unwrap();
    let capture_binding = store_read(&resolve_ref(retained, &store.root).unwrap()).unwrap();
    assert!(capture_binding["inspection"]["plate"].is_object());
    assert_eq!(capture_binding["inspection"]["selection_eligible"], false);
    assert_eq!(capture_binding["remote_archived"], false);

    let run = "software-two-specimen-plate";
    store_write(
        &store.root.join("runs").join(run).join("run.json"),
        &json!({
        "schema":"3dp/capture-run/1","id":run,"state":"captured","outcome":"software_fixture",
        "gcode":record["gcode"],"input_matches":[record["record"]],"quality":{},
        "meta":{"first_seen":stamp()}}),
    )
    .unwrap();
    for (_, specimen, id) in &ids {
        let value = rows
            .iter()
            .find(|row| row["id"].as_str() == Some(id.as_str()))
            .unwrap()["value"]
            .as_f64()
            .unwrap();
        let measure = temp.0.join(format!("observation-{specimen}.json"));
        store_write(
            &measure,
            &json!({"schema":"3dp/print-observation/1","observations":[{
            "feature":"software plate volume arithmetic","feature_id":id,"kind":"volume",
            "method":"constructed numerical observation, no physical specimen",
            "value":value+0.125,"unit":"mm3","uncertainty":0.01,"stage":"as_printed"}]}),
        )
        .unwrap();
        store.observe(run, specimen, &measure).unwrap();
    }
    let comparison = learning::compare(&store, run, None).unwrap();
    assert_eq!(comparison["rows"].as_array().unwrap().len(), 2);
    for (_, specimen, id) in &ids {
        let row = comparison["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["feature_id"].as_str() == Some(id.as_str()))
            .unwrap();
        assert_eq!(row["specimen"], *specimen);
        assert!((row["baseline_residual"].as_f64().unwrap() + 0.125).abs() < 1e-12);
    }

    let mut shared_specimen = options.clone();
    shared_specimen.fresh_output_directory = temp.0.join("shared-specimen-refusal");
    shared_specimen.features[0].specimen_id = "large-01".into();
    let error = capture::prepare(&store, &shared_specimen).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit),
        ("specimen_instance_mismatch", 2)
    );
    assert!(
        shared_specimen
            .fresh_output_directory
            .join("failure.json")
            .is_file()
    );
    let mut bare_local = options.clone();
    bare_local.fresh_output_directory = temp.0.join("bare-local-refusal");
    bare_local.features[0].feature_id = bindings.features[&ids[0].2].local.clone();
    let error = capture::prepare(&store, &bare_local).unwrap_err();
    assert_eq!((error.code.as_str(), error.exit), ("unknown_feature", 2));
    assert!(
        bare_local
            .fresh_output_directory
            .join("failure.json")
            .is_file()
    );
    assert_eq!(fs::read_dir(store.root.join("inputs")).unwrap().count(), 1);

    let wrong_run = "software-wrong-specimen-plate";
    store_write(
        &store.root.join("runs").join(wrong_run).join("run.json"),
        &json!({
        "schema":"3dp/capture-run/1","id":wrong_run,"state":"captured","outcome":"software_fixture",
        "gcode":record["gcode"],"input_matches":[record["record"]],"quality":{},
        "meta":{"first_seen":stamp()}}),
    )
    .unwrap();
    let wrong = temp.0.join("wrong-specimen-observation.json");
    let small_value = rows
        .iter()
        .find(|row| row["id"].as_str() == Some(ids[0].2.as_str()))
        .unwrap()["value"]
        .as_f64()
        .unwrap();
    store_write(
        &wrong,
        &json!({"schema":"3dp/print-observation/1","observations":[{
        "feature":"small feature under wrong specimen","feature_id":ids[0].2,"kind":"volume",
        "method":"constructed numerical observation, no physical specimen",
        "value":small_value,"unit":"mm3","uncertainty":0.01,"stage":"as_printed"}]}),
    )
    .unwrap();
    store.observe(wrong_run, "large-01", &wrong).unwrap();
    assert_eq!(
        learning::compare(&store, wrong_run, None).unwrap_err().code,
        "prediction_specimen_mismatch"
    );
    assert!(!p.path.join("authorisation.json").exists());
    assert!(!p.path.join("input-selection.json").exists());
}

#[test]
fn real_single_archive_refuses_forged_plate_binding_and_source_kind() {
    let (temp, frozen) = source([8., 4., 0.36]);
    let options = n::RunOptions {
        workspace: temp.0.clone(),
        plan: temp.0.join("frozen-single.json"),
        policy: temp.0.join("native-policy.json"),
        reference_gcode: root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
    };
    write(&options.plan, &frozen);
    write(&options.policy, &policy());
    let outcome = n::run(&options).unwrap();
    assert_eq!(outcome.payload["pipeline_completed"], true);
    assert_eq!(outcome.payload["selection_eligible"], false);
    assert_eq!(outcome.exit_code, 1);
    let path = PathBuf::from(outcome.payload["attempt"].as_str().unwrap());
    let sha = outcome.payload["native_package"]["sha256"]
        .as_str()
        .unwrap();
    let manifest: Value = load(&path.join("native-package.json"));
    assert_eq!(manifest["schema"], "3dp/native-route-package/1");
    assert!(manifest.get("plate").is_none());
    assert_eq!(
        fs::read(path.join("frozen-plan.json")).unwrap(),
        fs::read(&options.plan).unwrap()
    );
    let positive = inspect(&path, sha).unwrap();
    assert!(positive.semantic_replay_verified && positive.pipeline_completed);
    assert!(!positive.selection_eligible && positive.plate.is_none());
    assert_eq!(
        positive.target_sha256.as_deref(),
        Some(frozen.plan().target_sha256())
    );
    let forged = n::PlatePackageBinding {
        owner_instance: "small".into(),
        source_caps: std::collections::BTreeMap::from([(
            m::canonical_hash(&frozen).unwrap(),
            frozen.request().declaration().resources.clone(),
        )]),
        targets: std::collections::BTreeMap::from([(
            "small".into(),
            frozen.plan().target_sha256().into(),
        )]),
        assemblies: std::collections::BTreeMap::from([(
            "small".into(),
            plate::AssemblyBinding::Independent,
        )]),
    };
    for (schema, code, exit) in [
        ("3dp/native-route-package/1", "unsupported_package", 2),
        ("3dp/native-route-package/2", "package_binding", 5),
    ] {
        let bad = Temp::new();
        copy(&path, &bad.0);
        let changed = rewrite_manifest(&bad.0, |manifest| {
            manifest["schema"] = json!(schema);
            manifest["plate"] = json!(forged);
        });
        assert_ne!(changed, sha);
        // Schema 2 plus a binding passes the first discriminator, then fails
        // because the exact archived manufacturing source is still Single.
        assert_error(inspect(&bad.0, &changed), code, exit);
    }
    assert_eq!(
        evidence::artifact(&path.join("native-package.json"))
            .unwrap()
            .sha256,
        sha
    );
}

// CLI-specific input setup reuses the existing complete source, placement,
// policy and budget helpers. Generation/publication happen only in the actual
// binary; this helper neither composes nor pre-publishes a library package.
fn plate_cli_inputs() -> (Temp, Temp, plate::FrozenPlate, n::RunOptions) {
    let (small_dir, small) = source([8., 4., 0.36]);
    let (large_dir, large) = source([12., 8., 0.68]);
    let request = request(&small, &large);
    let frozen = plate::freeze_plate(request.clone(), &mut work(&request)).unwrap();
    let options = n::RunOptions {
        workspace: small_dir.0.clone(),
        plan: small_dir.0.join("cli-frozen-plate.json"),
        policy: small_dir.0.join("cli-native-policy.json"),
        reference_gcode: root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
    };
    // Deliberately retain input formatting rather than canonicalizing in CLI.
    fs::write(
        &options.plan,
        format!(" \n{}\n\n", serde_json::to_string(&frozen).unwrap()),
    )
    .unwrap();
    write(&options.policy, &policy());
    (small_dir, large_dir, frozen, options)
}
fn plate_cli_args(options: &n::RunOptions, owner: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "slice-native".into(),
        options.workspace.display().to_string(),
        "--plan".into(),
        options.plan.display().to_string(),
        "--policy".into(),
        options.policy.display().to_string(),
        "--reference-gcode".into(),
        options.reference_gcode.display().to_string(),
    ];
    if let Some(owner) = owner {
        args.extend(["--plate-owner".into(), owner.into()]);
    }
    args
}
fn plate_cli_run(args: &[String]) -> (i32, Value) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "0")
        .output()
        .unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "CLI did not emit exactly one JSON envelope: {e}; {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    let code = output.status.code().expect("CLI must exit normally");
    assert!([0, 1, 2, 3, 4, 5, 130].contains(&code));
    assert_eq!(value["schema"], "3dp/1");
    assert_eq!(value["contract_version"], "1.1");
    assert_eq!(value["ok"], code == 0);
    assert!(value.get("errors").is_none());
    assert!(value["warnings"].is_array());
    assert!(value["meta"].is_object());
    if code != 0 {
        assert!(value["error"].is_object());
        assert!(
            value["recovery"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
        );
    } else {
        assert!(value.get("recovery").is_none());
        assert!(value["error"].is_null());
    }
    (code, value)
}
fn plate_cli_attempts(workspace: &Path) -> Vec<PathBuf> {
    let parent = workspace.join("print");
    if !parent.exists() {
        return Vec::new();
    }
    let mut entries = fs::read_dir(parent)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    entries.sort();
    entries
}
fn assert_plate_cli_binding(binding: &Value, frozen: &plate::FrozenPlate) {
    assert_eq!(binding["owner_instance"], "small");
    assert_eq!(binding["targets"].as_object().unwrap().len(), 2);
    assert_eq!(binding["assemblies"].as_object().unwrap().len(), 2);
    assert_eq!(binding["source_caps"].as_object().unwrap().len(), 2);
    for instance in &frozen.request().instances {
        assert_eq!(
            binding["targets"][&instance.id],
            frozen.target_sha256(&instance.id).unwrap()
        );
        assert_eq!(
            binding["assemblies"][&instance.id],
            json!(instance.assembly)
        );
        assert_eq!(
            binding["source_caps"][&instance.source_sha256],
            json!(
                frozen.request().sources[&instance.source_sha256]
                    .frozen
                    .request()
                    .declaration()
                    .resources
            )
        );
    }
    assert_ne!(binding["targets"]["small"], binding["targets"]["large"]);
}

#[test]
fn whole_plate_cli_publishes_complete_gated_package_and_replays_relocated_sources() {
    let (small_dir, large_dir, frozen, options) = plate_cli_inputs();
    // No reader override: CLI must supply its independent bounded defaults.
    let (code, published) = plate_cli_run(&plate_cli_args(&options, Some("small")));
    assert_eq!(code, 1);
    assert_eq!(published["command"], "slice-native");
    assert_eq!(published["error"]["code"], "native_gates_pending");
    assert_eq!(published["pipeline_completed"], true);
    assert_eq!(published["selection_eligible"], false);
    assert_eq!(published["request_sha256"], frozen.request_sha256());
    assert_eq!(published["candidate_sha256"], frozen.candidate_sha256());
    assert_plate_cli_binding(&published["plate"], &frozen);
    let directory = PathBuf::from(published["attempt"].as_str().unwrap());
    assert_eq!(directory.parent().unwrap(), small_dir.0.join("print"));
    assert_eq!(
        load::<Value>(&directory.join("result.json"))["state"],
        "needs_attention"
    );
    assert_eq!(
        fs::read(directory.join("frozen-plan.json")).unwrap(),
        fs::read(&options.plan).unwrap()
    );
    let sha = published["native_package"]["sha256"].as_str().unwrap();
    let manifest: Value = load(&directory.join("native-package.json"));
    assert_eq!(manifest["schema"], "3dp/native-route-package/2");
    assert_plate_cli_binding(&manifest["plate"], &frozen);
    assert_eq!(manifest["gates"], published["gates"]);
    let execution: l::ExecutionPlan = load(&directory.join("execution.json"));
    let d::ScheduleSource::Native { intent } = &execution.schedule.source else {
        panic!("CLI lost native source")
    };
    assert_eq!(
        intent.manufacturing,
        d::NativeManufacturingSource::Plate(frozen.clone())
    );
    assert_eq!(intent.objects.len(), 2);
    for (id, layers, top) in [("small", 2, 0.36), ("large", 4, 0.68)] {
        let sections: Value = load(&directory.join(prefix(id)).join("sections.json"));
        assert_eq!(sections["slabs"].as_array().unwrap().len(), layers);
        assert!((sections["source_extents"][0]["top_mm"].as_f64().unwrap() - top).abs() < 1e-14);
        let original = &source_at(&frozen, id).request().declaration().objects[0]
            .geometry
            .artifact;
        let blob = manifest["sources"][original.path.to_str().unwrap()]["path"]
            .as_str()
            .unwrap();
        assert_eq!(
            fs::read(directory.join(blob)).unwrap(),
            fs::read(&original.path).unwrap()
        );
    }
    let relocated = Temp::new();
    copy(&directory, &relocated.0);
    let small_hidden = small_dir.0.with_extension("hidden");
    let large_hidden = large_dir.0.with_extension("hidden");
    fs::rename(&small_dir.0, &small_hidden).unwrap();
    fs::rename(&large_dir.0, &large_hidden).unwrap();
    let reopened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(!small_dir.0.exists() && !large_dir.0.exists());
        plate_cli_run(&[
            "native-package".into(),
            relocated.0.display().to_string(),
            "--sha256".into(),
            sha.into(),
        ])
    }));
    fs::rename(&small_hidden, &small_dir.0).unwrap();
    fs::rename(&large_hidden, &large_dir.0).unwrap();
    let (code, reopened) = match reopened {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error),
    };
    assert_eq!(code, 0);
    assert_eq!(reopened["command"], "native-package");
    let inspected = &reopened["native_package"];
    assert_eq!(inspected["byte_integrity_verified"], true);
    assert_eq!(inspected["semantic_replay_verified"], true);
    assert_eq!(inspected["pipeline_completed"], true);
    assert_eq!(inspected["selection_eligible"], false);
    assert!(inspected.get("target_sha256").is_none());
    assert_eq!(inspected["package_sha256"], sha);
    assert_eq!(inspected["request_sha256"], frozen.request_sha256());
    assert_eq!(inspected["candidate_sha256"], frozen.candidate_sha256());
    assert_eq!(inspected["gates"], published["gates"]);
    assert_plate_cli_binding(&inspected["plate"], &frozen);
    assert_eq!(
        evidence::artifact(&directory.join("native-package.json"))
            .unwrap()
            .sha256,
        sha
    );
}

#[test]
fn plate_cli_refuses_owner_workspace_mismatch_and_explicit_reader_caps() {
    let (small_dir, large_dir, frozen, options) = plate_cli_inputs();
    let before_small = plate_cli_attempts(&small_dir.0);
    let before_large = plate_cli_attempts(&large_dir.0);
    let mut wrong = options.clone();
    wrong.workspace = large_dir.0.clone();
    let (code, refused) = plate_cli_run(&plate_cli_args(&wrong, Some("small")));
    assert_eq!(code, 2);
    assert_eq!(refused["command"], "slice-native");
    assert_eq!(refused["error"]["code"], "workspace_mismatch");
    assert!(refused.get("attempt").is_none());
    let resources = small_dir.0.join("reader-resources.json");
    write(
        &resources,
        &n::ReaderResources {
            memory_bytes: frozen.request().resources.memory_bytes - 1,
            wall_time_seconds: frozen.request().resources.wall_time_seconds,
        },
    );
    let mut args = plate_cli_args(&options, Some("small"));
    args.extend(["--resources".into(), resources.display().to_string()]);
    let (code, refused) = plate_cli_run(&args);
    assert_eq!(code, 1);
    assert_eq!(refused["error"]["code"], "resource_budget");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("reader ceilings")
    );
    assert!(refused.get("attempt").is_none());
    let limits = small_dir.0.join("reader-limits.json");
    let mut bound = d::Limits::default();
    bound.max_document_bytes = fs::metadata(&options.plan).unwrap().len() - 1;
    write(&limits, &bound);
    let mut args = plate_cli_args(&options, Some("small"));
    args.extend(["--limits".into(), limits.display().to_string()]);
    let (code, refused) = plate_cli_run(&args);
    assert_eq!(code, 1);
    assert_eq!(refused["error"]["code"], "resource_budget");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("read budget")
    );
    assert!(refused.get("attempt").is_none());
    assert_eq!(plate_cli_attempts(&small_dir.0), before_small);
    assert_eq!(plate_cli_attempts(&large_dir.0), before_large);
    assert_eq!(load::<plate::FrozenPlate>(&options.plan), frozen);
}

#[test]
fn plate_cli_reader_flags_require_explicit_plate_owner_before_any_attempt() {
    let (code, capabilities) = plate_cli_run(&["capabilities".into()]);
    assert_eq!(code, 0);
    let native = &capabilities["native_slice"];
    assert_eq!(native["package_schema"], "3dp/native-route-package/1");
    for schema in ["3dp/native-route-package/1", "3dp/native-route-package/2"] {
        assert!(
            native["package_schemas"]
                .as_array()
                .unwrap()
                .contains(&json!(schema))
        );
    }
    assert_eq!(native["plate"]["plan_schema"], "3dp/native-plate/1");
    assert_eq!(native["plate"]["flag"], "--plate-owner");
    assert_eq!(native["external_slicer"], false);
    assert_eq!(native["printer_dispatch"], false);
    let arguments = capabilities["arguments"]["slice-native"]
        .as_array()
        .unwrap();
    for flag in ["--plate-owner", "--limits", "--resources"] {
        assert!(arguments.iter().any(|argument| {
            argument["flags"]
                .as_array()
                .is_some_and(|flags| flags.contains(&json!(flag)))
        }));
    }
    let (small_dir, large_dir, _frozen, options) = plate_cli_inputs();
    let before_small = plate_cli_attempts(&small_dir.0);
    let before_large = plate_cli_attempts(&large_dir.0);
    let limits = small_dir.0.join("reader-limits.json");
    let resources = small_dir.0.join("reader-resources.json");
    write(&limits, &d::Limits::default());
    write(&resources, &n::ReaderResources::default());
    for extra in [
        vec!["--limits".into(), limits.display().to_string()],
        vec!["--resources".into(), resources.display().to_string()],
        vec![
            "--limits".into(),
            limits.display().to_string(),
            "--resources".into(),
            resources.display().to_string(),
        ],
    ] {
        let mut args = plate_cli_args(&options, None);
        args.extend(extra);
        let (code, refused) = plate_cli_run(&args);
        assert_eq!(code, 2);
        assert_eq!(refused["error"]["code"], "invalid_arguments");
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--plate-owner")
        );
        assert!(refused.get("attempt").is_none());
    }
    assert_eq!(plate_cli_attempts(&small_dir.0), before_small);
    assert_eq!(plate_cli_attempts(&large_dir.0), before_large);
}

#[test]
fn plate_cli_reserves_reader_original_input_and_parser_memory_before_typed_plan() {
    let (small, large, frozen, options) = plate_cli_inputs();
    let before_small = plate_cli_attempts(&small.0);
    let before_large = plate_cli_attempts(&large.0);
    let original = fs::read(&options.plan).unwrap();
    let resources_path = small.0.join("admission-resources.json");
    // An actual complete plan plus a field the typed FrozenPlate MUST reject.
    // A resource refusal instead of invalid_plan demonstrates admission order;
    // no elapsed-time or RSS threshold stands in for that causal assertion.
    for case in 0..5 {
        let mut value = serde_json::to_value(&frozen).unwrap();
        value["unexpected_preparse_payload"] = json!("x".repeat(512 * 1024));
        let mut reader = n::ReaderResources::default();
        let expected_message = match case {
            0 => {
                reader.memory_bytes = 1024;
                "before full read"
            }
            1 => {
                value["request"]["resources"]["max_input_bytes"] = json!(1);
                "original input/memory"
            }
            2 => {
                let bytes = serde_json::to_vec(&value).unwrap().len() as u64;
                // Enough for raw bytes + streaming scratch, insufficient for
                // raw + 16x full typed parsing. Original child caps stay intact.
                value["request"]["resources"]["memory_bytes"] = json!(8 * bytes);
                "parser reservation"
            }
            3 => {
                let child = value["request"]["sources"]
                    .as_object_mut()
                    .unwrap()
                    .values_mut()
                    .next()
                    .unwrap();
                child["frozen"]["request"]["declaration"]["resources"]["memory_bytes"] =
                    json!(reader.memory_bytes + 1);
                "reader ceilings"
            }
            4 => {
                let caps = frozen.request().resources.clone();
                let sources = value["request"]["sources"].as_object_mut().unwrap();
                for index in 0..4097 {
                    sources.insert(
                        format!("untrusted-alias-{index}"),
                        json!({
                            "frozen":{"request":{"declaration":{"resources":caps}}}
                        }),
                    );
                }
                "bounded resource probe"
            }
            _ => unreachable!(),
        };
        assert!(serde_json::from_value::<plate::FrozenPlate>(value.clone()).is_err());
        let mut altered = options.clone();
        altered.plan = small.0.join(format!("preparse-adverse-{case}.json"));
        write(&altered.plan, &value);
        let supplied = fs::read(&altered.plan).unwrap();
        write(&resources_path, &reader);
        let mut args = plate_cli_args(&altered, Some("small"));
        args.extend(["--resources".into(), resources_path.display().to_string()]);
        let (code, refusal) = plate_cli_run(&args);
        assert_eq!(code, 1, "case {case}: {refusal}");
        assert_eq!(refusal["error"]["code"], "resource_budget", "case {case}");
        assert!(
            refusal["error"]["message"]
                .as_str()
                .unwrap()
                .contains(expected_message),
            "case {case}: {refusal}"
        );
        assert!(refusal.get("attempt").is_none());
        assert_eq!(fs::read(&altered.plan).unwrap(), supplied);
    }
    assert_eq!(fs::read(&options.plan).unwrap(), original);
    assert_eq!(plate_cli_attempts(&small.0), before_small);
    assert_eq!(plate_cli_attempts(&large.0), before_large);
}

#[test]
fn whole_plate_replay_admits_documents_before_parse_and_preserves_stale_precedence() {
    let p = published(); // Real complete compose, archive and successful self-replay.
    let original = fs::read(p.path.join("native-package.json")).unwrap();
    let (large_manifest, sha) = altered(&p, |_, manifest| {
        manifest["unexpected_preparse_payload"] = json!("x".repeat(512 * 1024));
    });
    let error = n::inspect_package_with_resources(
        &large_manifest.0,
        &sha,
        &d::Limits::default(),
        &n::ReaderResources {
            memory_bytes: 1024,
            wall_time_seconds: 120,
        },
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("resource_budget", 1)
    );
    assert!(error.message.contains("before full read"));

    for parser_memory in [false, true] {
        let (bad, sha) = altered(&p, |dir, manifest| {
            let path = dir.join("frozen-plan.json");
            let mut value: Value = load(&path);
            value["unexpected_preparse_payload"] = json!("x".repeat(512 * 1024));
            if parser_memory {
                let bytes = serde_json::to_vec(&value).unwrap().len() as u64
                    + fs::metadata(dir.join("native-package.json")).unwrap().len();
                value["request"]["resources"]["memory_bytes"] = json!(8 * bytes);
            } else {
                value["request"]["resources"]["max_input_bytes"] = json!(1);
            }
            assert!(serde_json::from_value::<plate::FrozenPlate>(value.clone()).is_err());
            write(&path, &value);
            rebind_member(manifest, dir, "frozen-plan.json");
            manifest["frozen_plan_sha256"] =
                manifest["members"]["frozen-plan.json"]["sha256"].clone();
        });
        let error = inspect(&bad.0, &sha).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("resource_budget", 1)
        );
        assert!(
            error.message.contains(if parser_memory {
                "parser reservation"
            } else {
                "original input/memory"
            }),
            "{error}"
        );
    }
    // A stale frozen declaration must remain a hash conflict, even if its new
    // contents also demand a budget refusal or cannot be typed-parsed.
    let (stale, sha) = altered(&p, |dir, _| {
        let path = dir.join("frozen-plan.json");
        let mut value: Value = load(&path);
        value["request"]["resources"]["max_input_bytes"] = json!(1);
        write(&path, &value); // Deliberately do NOT rebind member or frozen hash.
    });
    assert_error(inspect(&stale.0, &sha), "stale_hash", 5);
    let (missing, sha) = altered(&p, |_, manifest| {
        manifest["members"]
            .as_object_mut()
            .unwrap()
            .remove("frozen-plan.json");
    });
    assert_error(inspect(&missing.0, &sha), "missing_member", 5);
    let malformed = Temp::new();
    copy(&p.path, &malformed.0);
    fs::write(malformed.0.join("native-package.json"), b"{broken").unwrap();
    assert_error(inspect(&malformed.0, &p.sha), "stale_hash", 5);
    assert_eq!(
        fs::read(p.path.join("native-package.json")).unwrap(),
        original
    );
    assert_eq!(
        evidence::artifact(&p.path.join("native-package.json"))
            .unwrap()
            .sha256,
        p.sha
    );
}
