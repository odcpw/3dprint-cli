//! Exact owned-state continuation on complete actual native preparation and
//! retained donor commands. These are software equivalence tests, not physical
//! measurements, cache performance or FS11 qualification of edited suffixes.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};
use threedp_rs::{
    deposition as d, evidence, lowering as l, manufacturing as m, native_schedule as ns,
    native_slice as n, planar as p,
    sim_engine::{
        checkpoint as c, direct as x, input,
        run::{self, SimOptions, SimResult},
    },
    simulation::{SimFailure, SimView},
};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs11-checkpoint-{}", uuid::Uuid::new_v4()));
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
    source_height(0.36)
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
        max_candidates: 1,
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

fn resources() -> m::ResourceBudget {
    m::ResourceBudget {
        memory_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 240,
        max_candidates: 1,
        max_input_bytes: 32 * 1024 * 1024,
    }
}
fn sim_options(thermal: &str) -> SimOptions {
    SimOptions {
        thermal: thermal.into(),
        ambient_c: Some(35.),
        element_mm: 0.5,
        raster_mm: 0.1,
        max_elements: 400_000,
        ..Default::default()
    }
}
fn finish(progress: c::Progress) -> SimResult {
    match progress {
        c::Progress::Complete(r) => r,
        c::Progress::Paused(_) => panic!("Expected completed Engine run"),
    }
}
fn paused(progress: c::Progress) -> c::Checkpoint {
    match progress {
        c::Progress::Paused(c) => c,
        c::Progress::Complete(_) => panic!("Premature finish"),
    }
}
fn failure<T>(r: Result<T, SimFailure>) -> SimFailure {
    match r {
        Err(e) => e,
        Ok(_) => panic!("Expected explicit refusal"),
    }
}
fn columns(v: &SimView) -> [&Vec<f64>; 31] {
    [
        &v.x0,
        &v.y0,
        &v.x1,
        &v.y1,
        &v.z,
        &v.width,
        &v.height,
        &v.area,
        &v.support,
        &v.lateral,
        &v.gap,
        &v.substrate_c,
        &v.weld,
        &v.sag,
        &v.droop,
        &v.flow,
        &v.value,
        &v.melt_c,
        &v.flow_ratio,
        &v.fill_top,
        &v.fill_bottom,
        &v.bulge,
        &v.off_x,
        &v.off_y,
        &v.cmd_flow,
        &v.width0,
        &v.weld_lumped,
        &v.contact,
        &v.vit_sub,
        &v.ambient_at_deposition,
        &v.t,
    ]
}
fn exact(fresh: &SimResult, mut resumed: SimResult, options: &SimOptions) {
    assert!(!fresh.view.is_empty());
    assert_eq!(fresh.view.len(), resumed.view.len());
    for (column, (a, b)) in columns(&fresh.view)
        .into_iter()
        .zip(columns(&resumed.view))
        .enumerate()
    {
        assert_eq!(a.len(), b.len());
        for (i, (a, b)) in a.iter().zip(b).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "column {column} element {i}: {a} != {b}"
            );
        }
    }
    // All class/tool/object/flags and descriptive metadata, not just volume.
    assert_eq!(
        serde_json::to_value(&fresh.view).unwrap(),
        serde_json::to_value(&resumed.view).unwrap()
    );
    let provenance = resumed
        .report
        .as_object_mut()
        .unwrap()
        .remove("checkpoint")
        .expect("Explicit continuation provenance");
    assert_eq!(provenance["mode"], "exact_owned_timed_prefix");
    assert_eq!(provenance["edited_suffix_reuse"], false);
    // Reconstruct both identity documents independently of the production
    // branch. A continuation may agree bitwise yet must not claim fresh input.
    let expected_identity = |report: &Value, state: &str| {
        m::canonical_hash(&json!({
            "source":report["deposition_input"]["sha256"],
            "gcode":report["gcode"],"model":report["model_input_sha256"],
            "implementation":report["implementation"],"conditions":report["conditions"],
            "numerical_mode":report["numerical_mode"],
            "thresholds":report["analysis"]["thresholds"],"region":options.region,
            "max_elements":options.max_elements,"max_lines":options.max_lines,
            "execution_state":state
        }))
        .unwrap()
    };
    assert_eq!(
        fresh.report["evaluation_input_sha256"],
        expected_identity(&fresh.report, "fresh_whole_run_no_incremental_state_reuse")
    );
    assert_eq!(
        resumed.report["evaluation_input_sha256"],
        expected_identity(&resumed.report, "exact_single_owner_in_memory_continuation")
    );
    assert_ne!(
        fresh.report["evaluation_input_sha256"],
        resumed.report["evaluation_input_sha256"]
    );
    let fresh_fields = fresh.report.as_object().unwrap();
    let resumed_fields = resumed.report.as_object().unwrap();
    assert_eq!(fresh_fields.len(), resumed_fields.len());
    for (key, value) in fresh_fields {
        if key != "evaluation_input_sha256" {
            assert_eq!(
                Some(value),
                resumed_fields.get(key),
                "Report field {key} changed"
            );
        }
    }
}
fn resume_twice(prepared: &x::PreparedEvents, options: &SimOptions) -> SimResult {
    let initial = c::pause(prepared, options, 0, &resources()).unwrap();
    assert_eq!(initial.applied_moves(), 0);
    let total = initial.total_moves();
    assert!(total > 4);
    let initial_hash = initial.prefix_sha256().to_owned();
    // The cursor counts TIMED rows. Unknown-start/zero-length moves can be
    // dropped, so use actual TimedStepper output and its source-line binding.
    // Load the same actual model and motion options used by the Engine route.
    let model = options.model_value.clone().unwrap_or_else(|| {
        input::load_model(
            &options.root,
            options.model.as_deref(),
            options.calibration.as_deref(),
            &options.context,
            &run::implementation_signature(),
            &run::calibration_policy(&options.root).unwrap(),
        )
        .unwrap()
    });
    let m = &model["machine"];
    let motion = threedp_rs::sim_engine::process::MotionMachine {
        square_corner_velocity_mm_s: m["square_corner_velocity_mm_s"].as_f64().unwrap(),
        default_accel_mm_s2: m["default_accel_mm_s2"].as_f64().unwrap(),
        max_accel_mm_s2: m["max_accel_mm_s2"].as_f64(),
        max_velocity_mm_s: m["max_velocity_mm_s"].as_f64(),
        minimum_cruise_ratio: m["minimum_cruise_ratio"].as_f64().unwrap(),
        macro_seconds: m["macro_seconds"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, seconds)| (name.clone(), seconds.as_f64().unwrap()))
            .collect(),
    };
    let timed = x::time_prepared(prepared, &motion).unwrap();
    assert_eq!(total, timed.moves.len());
    assert!(
        timed
            .moves
            .windows(2)
            .all(|rows| rows[0].move_data.line < rows[1].move_data.line)
    );
    let model_moves: Vec<_> = prepared
        .moves()
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            row.process.kind == threedp_rs::sim_engine::process::Kind::Extrude
                && threedp_rs::toolpaths::is_model_role(&row.process.role)
                && row.process.extrusion_mm > 0.
        })
        .map(|(i, _)| i)
        .collect();
    assert!(model_moves.len() > 2);
    let model_line = model_moves[model_moves.len() / 2] + 1;
    let boundary = timed
        .moves
        .iter()
        .position(|row| row.move_data.line == model_line)
        .expect("Chosen actual model extrusion must survive timing")
        + 1;
    let chosen = &timed.moves[boundary - 1].move_data;
    assert_eq!(chosen.start, prepared.moves()[model_line - 1].process.start);
    assert_eq!(chosen.end, prepared.moves()[model_line - 1].process.end);
    assert!(boundary < total);
    assert!(
        timed.moves[boundary..].iter().any(|row| {
            row.move_data.kind == threedp_rs::sim_engine::process::Kind::Extrude
                && threedp_rs::toolpaths::is_model_role(&row.move_data.role)
                && row.move_data.extrusion_mm > 0.
        }),
        "A real timed model suffix must remain"
    );
    let a = paused(c::resume(prepared, options, initial, Some(boundary)).unwrap());
    assert_eq!(a.applied_moves(), boundary);
    assert_ne!(a.prefix_sha256(), initial_hash);
    assert!(
        a.deposited_elements() > 0,
        "Pause must retain real deposited matter"
    );
    assert!(a.retained_bytes() > 0);
    assert!(a.charged_bytes() >= a.retained_bytes());
    let charged = a.charged_bytes();
    let b = paused(c::resume(prepared, options, a, Some(total)).unwrap());
    assert_eq!(b.applied_moves(), total);
    assert!(b.charged_bytes() >= charged);
    // End-of-stream pause still hasn't invoked Engine::finish or analysis.
    finish(c::resume(prepared, options, b, None).unwrap())
}
#[test]
fn whole_native_spacer_direct_and_emitted_resume_exactly_in_both_thermal_modes() {
    let (temp, frozen) = source();
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let stages = temp.0.join("checkpoint-native-stages");
    fs::create_dir(&stages).unwrap();
    let native = n::compose(
        &frozen,
        &policy(),
        &machine(),
        &mut budget,
        |name, bytes| {
            fs::write(stages.join(name), bytes).unwrap();
            Ok(())
        },
    )
    .unwrap();
    assert!(native.gates.iter().all(|g| !matches!(
        g.code.as_str(),
        "foundation_unclassified" | "geometry_incomplete"
    )));
    assert!(native.intent.paths.len() > 2);
    let input = x::DirectOptions::default();
    let direct = x::prepare_execution(&native.execution, &input).unwrap();
    let emitted = x::prepare_emitted(&native.execution, &native.output, &input).unwrap();
    let identity = m::canonical_hash(&native.execution).unwrap();
    for mode in ["lumped", "field"] {
        let opts = SimOptions {
            max_elements: 200_000,
            ..sim_options(mode)
        };
        assert!(opts.region.is_none());
        let fresh = x::simulate_execution(&native.execution, &opts, &input).unwrap();
        assert_eq!(
            fresh
                .view
                .z
                .iter()
                .zip(&fresh.view.cls)
                .filter(|(_, role)| threedp_rs::simulation::MODEL_CODES.contains(role))
                .map(|(z, _)| *z)
                .fold(0.0, f64::max),
            0.36
        );
        exact(&fresh, resume_twice(&direct, &opts), &opts);
        let fresh = x::simulate_emitted(&native.execution, &native.output, &opts, &input).unwrap();
        exact(&fresh, resume_twice(&emitted, &opts), &opts);
    }
    assert_eq!(m::canonical_hash(&native.execution).unwrap(), identity);
}
fn import_options() -> d::ImportOptions {
    let opts = sim_options("lumped");
    let model =
        input::load_model(&opts.root, None, None, &json!({}), &json!({}), &json!({})).unwrap();
    d::ImportOptions {
        arc_step_mm: 0.25,
        filament_diameter_mm: BTreeMap::from([(
            0,
            model["material"]["filament_diameter_mm"].as_f64().unwrap(),
        )]),
        profile_sha256: BTreeMap::from([(
            "simulation_command_conversion".into(),
            model["_sources"]["model"]["sha256"]
                .as_str()
                .unwrap()
                .into(),
        )]),
        ..Default::default()
    }
}
#[test]
fn complete_retained_prusa_donor_resumes_exactly_with_unknown_gaps_retained() {
    let file = root().join("tests/fixtures/fslicer_deposition/prusa-designed-pins.gcode");
    assert_eq!(
        evidence::digest(&file).unwrap(),
        "adb3da46244f55fee59a8b6bb85b5c474ea6682faec04ac0ed33c0f185c2eea1"
    );
    let text = fs::read_to_string(&file).unwrap();
    let (settings, _) = input::gcode_settings(&text);
    let diameter = input::first_number(settings.get("filament_diameter").unwrap()).unwrap();
    let plan = d::import_reader(
        text.as_bytes(),
        &d::ImportOptions {
            dialect: d::Dialect::Prusa,
            filament_diameter_mm: BTreeMap::from([(0, diameter)]),
            profile_sha256: BTreeMap::from([(
                "retained_embedded_effective_settings".into(),
                m::canonical_hash(&settings).unwrap(),
            )]),
            ..import_options()
        },
    )
    .unwrap();
    let opts = sim_options("lumped");
    let input = x::DirectOptions::default();
    let prepared = x::prepare_observed(&plan, &input).unwrap();
    let fresh = x::simulate_observed(&plan, &opts, &input).unwrap();
    assert!(fresh.view.len() > 1000);
    assert!(fresh.report["timing"]["total_time_s"].is_null());
    assert_eq!(fresh.report["optimizer_eligibility"]["eligible"], false);
    exact(&fresh, resume_twice(&prepared, &opts), &opts);
    assert_eq!(
        evidence::digest(&file).unwrap(),
        "adb3da46244f55fee59a8b6bb85b5c474ea6682faec04ac0ed33c0f185c2eea1"
    );
}
// Positive command fixture explicitly selects its tool before heating/extrusion.
// The old bytes remain below as an adverse case; no implicit tool is invented.
const PROGRAM: &str = "G21\nG90\nM83\nT0\nM104 S210\nM140 S60\n; FEATURE: Outer wall\n; LAYER_HEIGHT: 0.2\n; WIDTH:0.4\n; HEIGHT:0.2\n; Z_HEIGHT:0.2\nG1 X0 Y0 Z0.2 F600\nG1 X10 Y0 E0.32 F600\nG1 X10 Y10 E0.32\nM106 S128\nG4 P250\nG1 X0 Y10 E0.32\nG1 X0 Y0 E0.32\nM400\n";
const UNBOUND_TOOL_PROGRAM: &str = "G21\nG90\nM83\nM104 S210\nM140 S60\n; FEATURE: Outer wall\n; LAYER_HEIGHT: 0.2\n; WIDTH:0.4\n; HEIGHT:0.2\n; Z_HEIGHT:0.2\nG1 X0 Y0 Z0.2 F600\nG1 X10 Y0 E0.32 F600\nG1 X10 Y10 E0.32\nM106 S128\nG4 P250\nG1 X0 Y10 E0.32\nG1 X0 Y0 E0.32\nM400\n";
fn prepared(text: &str) -> x::PreparedEvents {
    let plan = d::import_reader(text.as_bytes(), &import_options()).unwrap();
    x::prepare_observed(&plan, &x::DirectOptions::default()).unwrap()
}
#[test]
fn changed_suffix_order_or_duration_refuses_the_owned_prefix() {
    let p = prepared(PROGRAM);
    let opts = sim_options("lumped");
    for text in [
        PROGRAM.replace("G4 P250", "G4 P500"),
        PROGRAM.replace("M106 S128\nG4 P250", "G4 P250\nM106 S128"),
        PROGRAM.replace("X0 Y10 E0.32", "X1 Y10 E0.32"),
    ] {
        let cp = c::pause(&p, &opts, 1, &resources()).unwrap();
        let changed = prepared(&text);
        assert_ne!(p.sha256(), changed.sha256());
        assert_eq!(
            failure(c::resume(&changed, &opts, cp, None)).code,
            "checkpoint_mismatch"
        );
    }
}
#[test]
fn loaded_material_solver_options_and_snapshot_bytes_are_bound() {
    let p = prepared(PROGRAM);
    let opts = sim_options("lumped");
    let model = input::load_model(
        &opts.root,
        None,
        None,
        &opts.context,
        &run::implementation_signature(),
        &run::calibration_policy(&opts.root).unwrap(),
    )
    .unwrap();
    let opts = SimOptions {
        model_value: Some(model),
        ..opts
    };
    for change in 0..4 {
        let cp = c::pause(&p, &opts, 1, &resources()).unwrap();
        let mut changed = opts.clone();
        match change {
            0 => changed.model_value.as_mut().unwrap()["material"]["density_kg_m3"] = json!(1100.),
            1 => changed.model_value.as_mut().unwrap()["machine"]["max_accel_mm_s2"] = json!(321.),
            2 => changed.thermal = "field".into(),
            _ => changed.element_mm = 0.25,
        }
        assert_eq!(
            failure(c::resume(&p, &changed, cp, None)).code,
            "checkpoint_mismatch"
        );
    }
    let temp = Temp::new();
    let state = temp.0.join("snapshot.json");
    fs::write(&state, b"{\"chamber\":35,\"firmware\":\"first\"}").unwrap();
    let opts = SimOptions {
        ambient_c: None,
        printer_state: Some(state.clone()),
        ..opts
    };
    let cp = c::pause(&p, &opts, 1, &resources()).unwrap();
    // Same parsed ambient, different actual snapshot bytes must still refuse.
    fs::write(&state, b"{\"chamber\":35,\"firmware\":\"second\"}").unwrap();
    assert_eq!(
        failure(c::resume(&p, &opts, cp, None)).code,
        "checkpoint_mismatch"
    );
}
#[test]
fn loaded_model_file_changes_at_same_path_refuse() {
    let p = prepared(PROGRAM);
    let temp = Temp::new();
    let path = temp.0.join("model.toml");
    let original = fs::read_to_string(root().join("../profiles/sim/q2-pla-generic.toml")).unwrap();
    fs::write(&path, &original).unwrap();
    let opts = SimOptions {
        model: Some(path.to_str().unwrap().into()),
        ..sim_options("lumped")
    };
    let cp = c::pause(&p, &opts, 1, &resources()).unwrap();
    let mut table: toml::Value = toml::from_str(&original).unwrap();
    table["material"]["specific_heat_j_kgk"] = toml::Value::Float(1777.);
    fs::write(&path, toml::to_string(&table).unwrap()).unwrap();
    assert_eq!(
        failure(c::resume(&p, &opts, cp, None)).code,
        "checkpoint_mismatch"
    );
}

#[test]
fn loaded_threshold_content_changes_at_same_path_refuse() {
    let p = prepared(PROGRAM);
    let temp = Temp::new();
    let path = temp.0.join("thresholds.toml");
    let original = fs::read_to_string(root().join("../profiles/thresholds-default.toml")).unwrap();
    fs::write(&path, &original).unwrap();
    let opts = SimOptions {
        thresholds: Some(path.clone()),
        ..sim_options("lumped")
    };
    let cp = c::pause(&p, &opts, 1, &resources()).unwrap();
    let mut table: toml::Value = toml::from_str(&original).unwrap();
    table["simulate"]["parse_coverage_min"] = toml::Value::Float(0.123);
    fs::write(&path, toml::to_string(&table).unwrap()).unwrap();
    assert_eq!(
        failure(c::resume(&p, &opts, cp, None)).code,
        "checkpoint_mismatch"
    );
}
#[test]
fn checkpoint_boundary_and_cancel_are_enforced() {
    let p = prepared(PROGRAM);
    let opts = sim_options("lumped");
    let cp = c::pause(&p, &opts, 1, &resources()).unwrap();
    let total = cp.total_moves();
    assert_eq!(
        failure(c::resume(&p, &opts, cp, Some(1))).code,
        "checkpoint_boundary"
    );
    assert_eq!(
        failure(c::pause(&p, &opts, total + 1, &resources())).code,
        "checkpoint_boundary"
    );
    let cp = c::pause(&p, &opts, 1, &resources()).unwrap();
    cp.cancellation_handle().store(true, Ordering::Relaxed);
    let e = failure(c::resume(&p, &opts, cp, None));
    assert_eq!(e.code, "cancelled");
    assert_eq!(e.exit_code, 130);
    // An unchanged input still produces a useful complete output under original
    // limits after the failed attempts; failure is never a success checkpoint.
    let cp = c::pause(&p, &opts, total, &resources()).unwrap();
    let resumed = finish(c::resume(&p, &opts, cp, None).unwrap());
    assert!(!resumed.view.is_empty());
    let plan = d::import_reader(PROGRAM.as_bytes(), &import_options()).unwrap();
    let fresh = x::simulate_observed(&plan, &opts, &x::DirectOptions::default()).unwrap();
    exact(&fresh, resumed, &opts);
}

#[test]
fn nonfinite_checkpoint_options_cannot_alias_json_null() {
    let p = prepared(PROGRAM);
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for field in 0..4 {
            let mut opts = sim_options("lumped");
            match field {
                0 => opts.element_mm = value,
                1 => opts.raster_mm = value,
                2 => opts.ambient_c = Some(value),
                _ => opts.region = Some([[value, 0., 0.], [10., 10., 1.]]),
            }
            let err = failure(c::pause(&p, &opts, 0, &resources()));
            assert_eq!(err.code, "invalid_argument");
            assert!(err.message.contains("finite before identity binding"));
        }
    }
}

#[test]
fn unselected_tool_original_program_never_gains_invented_deposition_on_resume() {
    // Exact original short-program bytes from wave79, whose missing T0 made the
    // positive nonempty assertion invalid. Retain the unresolved behavior.
    let plan = d::import_reader(UNBOUND_TOOL_PROGRAM.as_bytes(), &import_options()).unwrap();
    let positive_e: Vec<_> = plan
        .events
        .iter()
        .filter(|event| {
            event
                .raw_command
                .as_deref()
                .is_some_and(|line| line.contains("E0.32"))
        })
        .collect();
    assert_eq!(positive_e.len(), 4);
    assert!(
        positive_e
            .iter()
            .all(|e| e.tool.is_none() && e.volumes.commanded_mm3.is_none())
    );
    let p = x::prepare_observed(&plan, &x::DirectOptions::default()).unwrap();
    assert!(p.issues().iter().any(|v| v["code"] == "unknown_tool"));
    let opts = sim_options("lumped");
    let fresh = x::simulate_observed(&plan, &opts, &x::DirectOptions::default()).unwrap();
    assert!(fresh.view.is_empty());
    assert_eq!(fresh.report["optimizer_eligibility"]["eligible"], false);
    let cp = c::pause(&p, &opts, 0, &resources()).unwrap();
    let resumed = finish(c::resume(&p, &opts, cp, None).unwrap());
    assert!(resumed.view.is_empty());
    assert_eq!(resumed.report["optimizer_eligibility"]["eligible"], false);
    for key in ["execution_scope", "volume_accounting", "timing"] {
        assert_eq!(
            fresh.report[key], resumed.report[key],
            "Unresolved {key} changed"
        );
    }
}
