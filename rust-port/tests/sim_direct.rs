//! Direct Engine checks. Constructed command programs are software fixtures;
//! emitted tests run actual native preparation, formatting, audit and FS02 import.
//! Numerical tolerances are declared here before execution, not fitted to results.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, lowering as l, manufacturing as m,
    sim_engine::{
        direct as x, input,
        process::{self, Kind, Lookahead, MotionMachine},
        run::{self, SimOptions},
    },
    simulation::SimView,
};
const COORD_MM: f64 = 1.1e-6; // FS03 six-decimal coordinates
const VOLUME_MM3: f64 = 1e-6; // FS03 nine-decimal E, bounded small test path count
const TIME_S: f64 = 1e-5;
const FIELD_ABS: f64 = 1e-5;
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fs09-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
// These command fixtures explicitly use the SAME actual model profile as both
// Engine routes. FS02 has no implicit diameter: command conversion is an input,
// not a physical material measurement or an adapter fallback.
fn import_options() -> d::ImportOptions {
    let opts = options();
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
        ..d::ImportOptions::default()
    }
}
fn observed(text: &str) -> d::ObservedCommandPlan {
    d::import_reader(text.as_bytes(), &import_options()).unwrap()
}
fn options() -> SimOptions {
    SimOptions {
        thermal: "lumped".into(),
        ambient_c: Some(35.),
        element_mm: 0.5,
        raster_mm: 0.1,
        max_elements: 200_000,
        ..SimOptions::default()
    }
}
fn motion() -> MotionMachine {
    MotionMachine {
        square_corner_velocity_mm_s: 0.,
        default_accel_mm_s2: 10.,
        max_accel_mm_s2: Some(10.),
        max_velocity_mm_s: Some(10.),
        minimum_cruise_ratio: 0.,
        macro_seconds: Default::default(),
    }
}
fn number(v: &Value) -> f64 {
    v.as_f64().unwrap()
}
fn near(a: f64, b: f64, t: f64) {
    assert!((a - b).abs() <= t, "{a} vs {b}, tolerance {t}");
}
fn compare_view(a: &SimView, b: &SimView) {
    assert!(!a.is_empty());
    assert_eq!(a.len(), b.len());
    assert_eq!(a.tool, b.tool);
    assert_eq!(a.cls, b.cls);
    for (field, xs, ys, t) in [
        ("x0", &a.x0, &b.x0, COORD_MM),
        ("y0", &a.y0, &b.y0, COORD_MM),
        ("x1", &a.x1, &b.x1, COORD_MM),
        ("y1", &a.y1, &b.y1, COORD_MM),
        ("z", &a.z, &b.z, COORD_MM),
        ("height", &a.height, &b.height, COORD_MM),
        ("area", &a.area, &b.area, FIELD_ABS),
        ("width", &a.width, &b.width, FIELD_ABS),
        ("t", &a.t, &b.t, TIME_S),
        ("substrate_c", &a.substrate_c, &b.substrate_c, FIELD_ABS),
        ("weld", &a.weld, &b.weld, FIELD_ABS),
        ("support", &a.support, &b.support, FIELD_ABS),
        ("sag", &a.sag, &b.sag, FIELD_ABS),
        ("flow_ratio", &a.flow_ratio, &b.flow_ratio, FIELD_ABS),
    ] {
        for (index, (&x, &y)) in xs.iter().zip(ys).enumerate() {
            assert!(
                (x - y).abs() <= t,
                "{field}[{index}], direct move {} / text line {}: {x} vs {y}, tolerance {t}",
                a.line[index],
                b.line[index]
            );
        }
    }
}
const PROGRAM: &str = "M83\nG90\nT0\nM140 S55\nM104 S220\nM204 S1000\nM900 K0.02\n; FEATURE: Outer wall\n; WIDTH:0.42\n; HEIGHT:0.2\n; LAYER_HEIGHT:0.2\n; Z_HEIGHT:0.2\nG1 X0 Y0 Z0.2 F3000\nG1 X10 Y0 E0.314 F1200\nM400\nG4 P150\nM106 S128\nG1 X10 Y10 E0.314 F1200\nG1 E-0.4 F1800\nG1 X0 Y10 F3000\nG1 E0.4 F1800\nG1 X0 Y0 E0.314 F1200\n";
#[test]
fn direct_event_simulation_matches_existing_engine_for_explicit_process_program() {
    let temp = Temp::new();
    let file = temp.0.join("program.gcode");
    fs::write(&file, PROGRAM).unwrap();
    let plan = observed(PROGRAM);
    let options = options();
    let direct = x::simulate_observed(&plan, &options, &x::DirectOptions::default()).unwrap();
    let legacy = run::run(&file, &options).unwrap();
    compare_view(&direct.view, &legacy.view);
    let expected = 3. * 0.314 * std::f64::consts::PI * 1.75_f64.powi(2) / 4.;
    near(
        number(&direct.report["volume_accounting"]["deposited_command_known_mm3"]),
        expected,
        VOLUME_MM3,
    );
    assert!(
        direct.report["volume_accounting"]["desired_unknown_events"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(direct.report["volume_accounting"]["simulated_delivered_mm3"].is_number());
    assert_eq!(direct.report["optimizer_eligibility"]["eligible"], false);
    assert!(direct.report["gcode"].is_null());
    assert_eq!(
        direct.report["deposition_input"]["identity"]["plan_sha256"],
        plan.sha256
    );
}
#[test]
fn local_support_height_survives_interleaved_z_and_stratum_height() {
    let text = "M83\nG90\nT0\nM104 S220\n; FEATURE: Outer wall\n; WIDTH:0.42\n; HEIGHT:0.2\n; LAYER_HEIGHT:0.2\nG1 X0 Y0 Z0.2 F1200\nG1 X10 E0.3\nG1 X0 Y1 Z0.4\nG1 X10 E0.3\n; FEATURE: Support\n; HEIGHT:0.1\n; LAYER_HEIGHT:0.2\nG1 X0 Y2 Z0.35\nG1 X10 E0.15\n; FEATURE: Outer wall\n; HEIGHT:0.2\nG1 X0 Y3 Z0.6\nG1 X10 E0.3\n";
    let p = observed(text);
    let prepared = x::prepare_observed(&p, &x::DirectOptions::default()).unwrap();
    let rows = prepared
        .moves()
        .iter()
        .filter(|r| r.process.kind == Kind::Extrude)
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[2].process.height_mm, Some(0.1));
    assert_eq!(
        rows[2]
            .origin
            .profile
            .stratum_height
            .as_ref()
            .unwrap()
            .value_mm,
        0.2
    );
    let result = x::simulate_observed(&p, &options(), &x::DirectOptions::default()).unwrap();
    let support = (0..result.view.len())
        .filter(|&i| result.view.cls[i] == 4)
        .collect::<Vec<_>>();
    assert!(!support.is_empty());
    for i in support {
        let move_index = usize::try_from(result.view.line[i]).unwrap() - 1;
        let input = &result.report["deposition_input"]["moves"][move_index];
        near(number(&input["process"]["height_mm"]), 0.1, 1e-12);
        near(
            number(&input["origin"]["profile"]["stratum_height"]["value_mm"]),
            0.2,
            1e-12,
        );
        // This fixture has no material beneath the support strand at y=2.
        // The declared extrusion height is an input, whereas the Engine predicts
        // a round free strand from delivered cross-sectional area, not a .1mm
        // squished bead. Check that independent area/diameter relation exactly.
        near(result.view.support[i], 0.0, 1e-12);
        let diameter = (4.0 * result.view.area[i] / std::f64::consts::PI).sqrt();
        near(result.view.height[i], diameter, 1e-12);
        near(result.view.z[i], 0.35, 1e-12);
    }
    assert_eq!(p.events, observed(text).events); // source volumes/profiles never rewritten
}
#[test]
fn explicit_heater_duration_advances_existing_timing_and_stale_binding_refuses() {
    let text = PROGRAM.replace("M400\n", "M400\nM109 R215\n");
    let p = observed(&text);
    let e = p
        .events
        .iter()
        .find(|e| matches!(e.kind, d::EventKind::Temperature { wait: true, .. }))
        .unwrap();
    let missing = x::prepare_observed(&p, &x::DirectOptions::default()).unwrap();
    let before = x::time_prepared(&missing, &motion()).unwrap();
    assert!(
        before
            .unresolved
            .iter()
            .any(|g| g.name.contains("heater nozzle"))
    );
    let mut input = x::DirectOptions {
        duration_plan_sha256: Some(p.sha256.clone()),
        ..x::DirectOptions::default()
    };
    input.durations.insert(
        e.id.clone(),
        x::DurationResolution {
            event_sha256: m::canonical_hash(e).unwrap(),
            seconds: 7.25,
            source: "Explicit analytic test scenario; not measured heater timing".into(),
        },
    );
    let prepared = x::prepare_observed(&p, &input).unwrap();
    let after = x::time_prepared(&prepared, &motion()).unwrap();
    near(after.known_time_s - before.known_time_s, 7.25, TIME_S);
    assert_eq!(after.unresolved.len() + 1, before.unresolved.len());
    assert!(
        prepared
            .moves()
            .iter()
            .any(|r| r.process.kind == Kind::Dwell
                && r.process.seconds == 7.25
                && r.process.nozzle_c == Some(215.))
    );
    input.duration_plan_sha256 = Some("0".repeat(64));
    assert!(x::prepare_observed(&p, &input).is_err());
    input.duration_plan_sha256 = Some(p.sha256.clone());
    input.durations.get_mut(&e.id).unwrap().event_sha256 = "0".repeat(64);
    assert!(x::prepare_observed(&p, &input).is_err());
}
#[test]
fn legacy_wait_and_unknown_macro_drain_pending_motion_and_retain_unknown_time() {
    let mut parser = process::Parser::new(0.25, 0.01, 100).unwrap();
    let mut stepper = process::TimedStepper::new(&motion());
    let mut timed = Vec::new();
    for (i, s) in [
        "G90",
        "M83",
        "T0",
        "G1 X0 Y0 Z0 F600",
        "G1 X10",
        "M109 R210",
        "G1 X20",
        "UNSPECIFIED_EFFECT",
        "G1 X20 Y0 Z0",
        "G1 X30",
    ]
    .iter()
    .enumerate()
    {
        for m in parser.consume(i + 1, s).unwrap() {
            timed.extend(stepper.push(m));
        }
    }
    timed.extend(stepper.finish());
    assert_eq!(stepper.timing_gaps().len(), 2);
    assert_eq!(stepper.timing_gaps()[0].line, 6);
    assert_eq!(stepper.timing_gaps()[1].line, 8);
    let heater = timed.iter().find(|r| r.move_data.line == 6).unwrap();
    assert_eq!(heater.move_data.kind, Kind::Barrier);
    assert_eq!(heater.move_data.start, Some([10., 0., 0.]));
    let opaque = timed.iter().find(|r| r.move_data.line == 8).unwrap();
    assert_eq!(opaque.move_data.start, None);
    near(stepper.clock(), 6., 1e-12); // three independent 10mm /10mm/s /10mm/s² trapezoids
    for row in timed.iter().filter(|r| r.profile.is_some()) {
        near(
            row.profile
                .as_ref()
                .unwrap()
                .phases
                .last()
                .unwrap()
                .exit_mm_s,
            0.,
            1e-12,
        );
    }
}
#[test]
fn missing_bead_height_cannot_be_replaced_by_layer_height_or_z_deltas() {
    let p = observed(&PROGRAM.replace("; HEIGHT:0.2\n", ""));
    assert_eq!(
        x::prepare_observed(&p, &x::DirectOptions::default())
            .unwrap_err()
            .code,
        "missing_local_profile"
    );
}
#[test]
fn timing_only_native_events_keep_unknown_commands_and_use_shared_barriers() {
    let p = observed(PROGRAM);
    let mut events = p
        .events
        .iter()
        .filter(|e| !e.spans.is_empty())
        .take(2)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 2);
    for e in &mut events {
        e.volumes.commanded_mm3 = None;
        e.volumes.deposited_command_mm3 = None;
        for s in &mut e.spans {
            s.volumes.commanded_mm3 = None;
            s.volumes.deposited_command_mm3 = None;
        }
    }
    let sha = m::canonical_hash(&events).unwrap();
    let prepared =
        x::prepare_schedule_events(&events, &sha, 1.75, &x::DirectOptions::default()).unwrap();
    assert!(
        prepared
            .moves()
            .iter()
            .all(|r| r.origin.volumes.commanded_mm3.is_none())
    );
    let timed = x::time_prepared(&prepared, &motion()).unwrap();
    assert!(timed.known_time_s > 0.);
    assert!(timed.unresolved.is_empty());
    events.reverse();
    assert!(x::prepare_schedule_events(&events, &sha, 1.75, &x::DirectOptions::default()).is_err());
    let mut bad = motion();
    bad.default_accel_mm_s2 = f64::NAN;
    assert!(x::time_prepared(&prepared, &bad).is_err());
}
#[test]
fn source_corruption_mixed_filament_and_bounded_expansion_refuse() {
    let p = observed(PROGRAM);
    let mut altered = p.clone();
    altered.events.reverse();
    altered.sha256 = altered.content_hash().unwrap();
    assert!(x::prepare_observed(&altered, &x::DirectOptions::default()).is_err());
    let mut i = x::DirectOptions::default();
    i.limits.max_spans = 1;
    assert!(x::prepare_observed(&p, &i).is_err());
    let absent = d::import_reader(PROGRAM.as_bytes(), &d::ImportOptions::default()).unwrap();
    assert_eq!(
        x::prepare_observed(&absent, &x::DirectOptions::default())
            .unwrap_err()
            .code,
        "missing_filament_identity"
    );
    let mut conflicting = x::DirectOptions::default();
    conflicting
        .settings
        .insert("filament_diameter".into(), "2.85".into());
    assert_eq!(
        x::prepare_observed(&p, &conflicting).unwrap_err().code,
        "filament_mismatch"
    );
    let mut opts = p.options.clone();
    opts.filament_diameter_mm.insert(1, 2.85);
    let mixed = d::import_reader(PROGRAM.as_bytes(), &opts).unwrap();
    assert_eq!(
        x::prepare_observed(&mixed, &x::DirectOptions::default())
            .unwrap_err()
            .code,
        "unsupported_material_state"
    );
}
#[test]
fn unknown_macro_blocks_final_eligibility_even_with_injected_calibration() {
    let text = PROGRAM.replace("M400\n", "M400\nMYSTERY_DRIVER\nG1 X10 Y0 Z0.2\n");
    let p = observed(&text);
    let opts = options();
    let baseline = x::simulate_observed(&p, &opts, &x::DirectOptions::default()).unwrap();
    assert!(baseline.report["timing"]["total_time_s"].is_null());
    assert_eq!(baseline.report["summary"]["verdict"], "incomplete");
    let mut model =
        input::load_model(&opts.root, None, None, &json!({}), &json!({}), &json!({})).unwrap();
    model["calibrated"] = json!(true);
    model["_overridden"] = json!({"motion.resonance_x_hz":model["motion"]["resonance_x_hz"]});
    model["_validation"] = json!({"validated":true,"reasons":[],"operating_envelope":baseline.report["operating_envelope"],"numerical_mode":baseline.report["numerical_mode"],"feature_definitions":{}});
    let result = x::simulate_observed(
        &p,
        &SimOptions {
            model_value: Some(model),
            ..opts
        },
        &x::DirectOptions::default(),
    )
    .unwrap();
    assert_eq!(result.report["optimizer_eligibility"]["eligible"], false);
    assert_eq!(result.report["model"]["calibrated"], false);
    assert!(
        result.report["execution_scope"]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["code"] == "opaque_effect")
    );
    assert!(
        result.report["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["level"] != "L3 calibrated")
    );
}

// Reuse the same real FS01->FS02->FS03 public construction exercised by
// lowering_independent. This is explicitly an analytic software wall fixture.
fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let destination = target.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &destination);
        } else {
            fs::copy(entry.path(), destination).unwrap();
        }
    }
}
fn reference() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode")
}
fn machine() -> l::MachineProfile {
    l::MachineProfile::captured_q2(
        &reference(),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap()
}

#[test]
fn captured_machine_observed_bed_wait_is_bounded_and_keeps_unknown_duration() {
    let machine = machine();
    let limits = x::DirectOptions::default();
    let text = PROGRAM.replace("M140 S55\nM104 S220", "M140 S55\nM190 S124.9\nM104 S220");
    let plan = observed(&text);
    let wait = plan
        .events
        .iter()
        .find(|event| event.raw_command.as_deref() == Some("M190 S124.9"))
        .unwrap();
    let bound = x::prepare_machine_observed(&plan, &machine, &limits).unwrap();
    assert_eq!(bound.identity()["kind"], "captured_machine_observed");
    let original_scope = x::prepare_observed(&plan, &limits).unwrap();
    assert_eq!(original_scope.identity()["kind"], "observed_command_plan");
    let rows = bound
        .moves()
        .iter()
        .filter(|row| row.origin.event_id == format!("{}/effect/0", wait.id))
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].process.kind, Kind::Macro);
    assert_eq!(rows[0].process.bed_c, Some(124.9));
    assert_eq!(rows[0].process.seconds, 0.);
    assert!(
        rows[0]
            .process
            .macro_name
            .as_deref()
            .is_some_and(|name| name.contains("heater bed"))
    );
    let timed = x::time_prepared(&bound, &motion()).unwrap();
    assert!(!timed.complete);
    assert!(
        timed
            .unresolved
            .iter()
            .any(|gap| gap.name.contains("heater bed"))
    );

    for changed in [
        PROGRAM.replace("M140 S55", "M140 S125"),
        PROGRAM.replace("M140 S55\nM104 S220", "M140 S55\nM190 S125\nM104 S220"),
    ] {
        let error =
            x::prepare_machine_observed(&observed(&changed), &machine, &limits).unwrap_err();
        assert_eq!(error.code, "machine_effect");
        assert!(error.message.contains("machine_limit"), "{error:?}");
    }
}

fn one_wall(width: f64) -> (Temp, d::ScheduledPlan) {
    let workspace = Temp::new();
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    copy_tree(&crate_root.join("src/manufacturing/example"), &workspace.0);
    let mut request: m::PlanRequest =
        serde_json::from_slice(&fs::read(workspace.0.join("request.json")).unwrap()).unwrap();
    let repository = crate_root.parent().unwrap();
    request.machine.profile =
        evidence::artifact(&repository.join("profiles/qidi-q2/machine-q2-0.4.json")).unwrap();
    request.process.profile =
        evidence::artifact(&repository.join("profiles/qidi-q2/process-0.16-optimal.json")).unwrap();
    request.material.profile =
        evidence::artifact(&repository.join("profiles/qidi-q2/filament-generic-pla.json")).unwrap();
    let layer_ref = |profile, pointer: &str| m::LayerValueRef {
        profile,
        pointer: pointer.into(),
    };
    request.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: layer_ref(m::LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: layer_ref(m::LayerProfile::Process, "/layer_height"),
        minimum_height: layer_ref(m::LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: layer_ref(m::LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: true,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    let mut shift = m::IDENTITY;
    shift[0][3] = 100.;
    shift[1][3] = 100.;
    request.finished_target.geometry.part_to_plate = shift;
    request.objects[0].geometry.part_to_plate = shift;
    for feature in &mut request.features {
        if let m::FeatureMapping::Direct { geometry, .. } = &mut feature.mapping {
            geometry.part_to_plate = shift;
        }
    }
    let source = m::freeze(&workspace.0, request).unwrap();
    let points = vec![d::PointMm([96., 96., 0.2]), d::PointMm([104., 96., 0.2])];
    // Independent stadium cross-section formula, evaluated over an 8 mm path.
    let height = 0.2_f64;
    let area = width * height - (1. - std::f64::consts::PI / 4.) * height.powi(2);
    let path = d::NativePath {
        id: "independent-wall".into(),
        object_id: "model".into(),
        material_id: "example-polymer".into(),
        tool: 0,
        role: d::ExtrusionRole::Model,
        stratum: d::Stratum {
            id: "first".into(),
            top_z_mm: height,
            height_mm: height,
        },
        points,
        memberships: vec![vec![]],
        bead: d::DesiredBead {
            width_mm: width,
            height_mm: height,
            cross_section: d::CrossSection::RoundedRectangle,
        },
        desired_volume_mm3: 8. * area,
    };
    let intent = d::DepositionPlan::new(
        &source,
        BTreeMap::from([(path.id.clone(), path)]),
        vec![],
        &d::Limits::default(),
    )
    .unwrap();
    let schedule =
        d::ScheduledPlan::from_native(&intent, &["independent-wall".into()], &d::Limits::default())
            .unwrap();
    (workspace, schedule)
}

#[test]
fn actual_native_emission_and_reimport_match_direct_physics_and_volume_after_width_change() {
    let mut totals = Vec::new();
    for width in [0.42, 0.46] {
        let (_temp, schedule) = one_wall(width);
        let machine = machine();
        let limits = d::Limits::default();
        let d::ScheduleSource::Native { intent } = &schedule.source else {
            panic!("native")
        };
        let process = l::ProcessOptions {
            operating_policy: Some(
                l::resolve_operating_policy(
                    intent.manufacturing.single().unwrap(),
                    &machine,
                    &limits,
                )
                .unwrap(),
            ),
            ..l::ProcessOptions::default()
        };
        let execution = l::prepare(&schedule, &machine, &process, &limits).unwrap();
        let output = l::emit(&execution, &limits).unwrap();
        let audit = l::audit(
            &execution,
            output.gcode.as_bytes(),
            &output.sidecar,
            &limits,
        )
        .unwrap();
        assert!(audit.nominal_geometry_verified);
        let opts = options();
        let input = x::DirectOptions::default();
        let direct = x::simulate_execution(&execution, &opts, &input).unwrap();
        let reopened = x::simulate_emitted(&execution, &output, &opts, &input).unwrap();
        compare_view(&direct.view, &reopened.view);
        near(
            number(&direct.report["timing"]["known_time_s"]),
            number(&reopened.report["timing"]["known_time_s"]),
            TIME_S,
        );
        near(
            number(&direct.report["volume_accounting"]["commanded_signed_known_mm3"]),
            number(&reopened.report["volume_accounting"]["commanded_signed_known_mm3"]),
            VOLUME_MM3,
        );
        let desired = number(&direct.report["volume_accounting"]["desired_known_mm3"]);
        near(desired, audit.desired_mm3, VOLUME_MM3);
        near(
            number(&reopened.report["volume_accounting"]["desired_known_mm3"]),
            desired,
            VOLUME_MM3,
        );
        totals.push((
            desired,
            number(&direct.report["volume_accounting"]["engine_deposition_commanded_mm3"]),
        ));
        assert_eq!(direct.report["optimizer_eligibility"]["eligible"], false); // real historical unknown macro/runtime scope stays open
        let mut corrupt = output.clone();
        corrupt.gcode = corrupt.gcode.replacen("E0.", "E1.", 1);
        assert!(x::prepare_emitted(&execution, &corrupt, &input).is_err());
    }
    assert!(totals[1].0 > totals[0].0);
    assert!(totals[1].1 > totals[0].1);
}

#[test]
fn captured_m204_effect_drives_1000_acceleration_instead_of_5000_model_default() {
    let (_temp, schedule) = one_wall(0.42);
    let machine = machine();
    let limits = d::Limits::default();
    let d::ScheduleSource::Native { intent } = &schedule.source else {
        panic!("native")
    };
    let process = l::ProcessOptions {
        acceleration_mm_s2: 1000.,
        operating_policy: Some(
            l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
                .unwrap(),
        ),
        ..l::ProcessOptions::default()
    };
    let execution = l::prepare(&schedule, &machine, &process, &limits).unwrap();
    assert!(execution.machine_actions.iter().flat_map(|(_,a)|&a.effects).any(|e|matches!(&e.kind,d::EventKind::State{command,parameters,..} if command=="SET_VELOCITY_LIMIT"&&parameters.get("ACCEL")==Some(&1000.))));
    let p = x::prepare_execution(&execution, &x::DirectOptions::default()).unwrap();
    let machine = MotionMachine {
        default_accel_mm_s2: 5000.,
        max_accel_mm_s2: Some(5000.),
        max_velocity_mm_s: Some(500.),
        ..motion()
    };
    let timed = x::time_prepared(&p, &machine).unwrap();
    let mut checked = 0;
    for row in &timed.moves {
        if row.move_data.kind == Kind::Extrude
            && p.moves()[row.move_data.line - 1].origin.extrusion_role == d::ExtrusionRole::Model
        {
            assert_eq!(row.move_data.accel_mm_s2, Some(1000.));
            let v = row.move_data.feed_mm_s.unwrap();
            let length = row.move_data.length_mm;
            let analytic = if length >= v * v / 1000. {
                length / v + v / 1000.
            } else {
                2. * (length / 1000.).sqrt()
            };
            near(row.duration_s, analytic, 1e-10);
            let wrong = if length >= v * v / 5000. {
                length / v + v / 5000.
            } else {
                2. * (length / 5000.).sqrt()
            };
            assert!((row.duration_s - wrong).abs() > 1e-5);
            checked += 1;
        }
    }
    assert!(checked > 0);
    assert!(!timed.complete);
    assert!(
        timed
            .issues
            .iter()
            .any(|i| i["code"] == "unmodeled_motion_limit")
    );
    assert!(
        p.issues()
            .iter()
            .any(|i| i["code"] == "model_role_defaulted")
    );
}
#[test]
fn feed_factor_and_missing_acceleration_make_timing_explicitly_incomplete() {
    for (text, code) in [
        (PROGRAM.replace("M204 S1000\n", ""), "acceleration_unknown"),
        (
            PROGRAM.replace("M204 S1000\n", "M204 S1000\nM220 S50\n"),
            "unmodeled_feed_factor",
        ),
    ] {
        let p = observed(&text);
        let prepared = x::prepare_observed(&p, &x::DirectOptions::default()).unwrap();
        let t = x::time_prepared(&prepared, &motion()).unwrap();
        assert!(!t.complete);
        assert!(t.issues.iter().any(|i| i["code"] == code));
        let r = x::simulate_observed(&p, &options(), &x::DirectOptions::default()).unwrap();
        assert_eq!(r.report["timing"]["complete"], false);
        assert!(r.report["timing"]["total_time_s"].is_null());
    }
}
#[test]
fn conditions_are_bound_to_first_model_deposition_after_preheat() {
    let p = observed(&PROGRAM.replace(
        "T0\nM140 S55\nM104 S220\n",
        "T0\nM140 S30\nM104 S150\nM141 S0\nM140 S55\nM104 S220\nM141 S40\n",
    ));
    let r = x::simulate_observed(&p, &options(), &x::DirectOptions::default()).unwrap();
    assert_eq!(r.report["conditions"]["bed_c"], 55.);
    assert_eq!(r.report["conditions"]["hotend_c"], 220.);
    assert_eq!(r.report["conditions"]["chamber_setpoint_c"], 40.);
}
#[test]
fn auxiliary_label_cannot_bypass_height_for_a_bound_support_object() {
    let text = PROGRAM
        .replace(
            "; FEATURE: Outer wall",
            "EXCLUDE_OBJECT_START NAME=pin\n; FEATURE: Custom",
        )
        .replace("; HEIGHT:0.2\n", "");
    let opts = d::ImportOptions {
        object_bindings: BTreeMap::from([(
            "pin".into(),
            d::ObjectIdentity {
                id: "pin".into(),
                instance_id: "pin-1".into(),
                role: d::ObjectRole::SacrificialPin,
                geometry_sha256: "a".repeat(64),
            },
        )]),
        ..import_options()
    };
    let p = d::import_reader(text.as_bytes(), &opts).unwrap();
    assert_eq!(
        x::prepare_observed(&p, &x::DirectOptions::default())
            .unwrap_err()
            .code,
        "missing_local_profile"
    );
}
#[test]
fn complete_retained_prusa_reference_runs_through_both_engine_inputs() {
    // Whole retained real donor output on declared FS00 software geometry; this is
    // command/physics equivalence, not a physical measurement or macro qualification.
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fslicer_deposition/prusa-designed-pins.gcode");
    assert_eq!(
        evidence::digest(&file).unwrap(),
        "adb3da46244f55fee59a8b6bb85b5c474ea6682faec04ac0ed33c0f185c2eea1"
    );
    let text = fs::read_to_string(&file).unwrap();
    let (settings, _) = input::gcode_settings(&text);
    let diameter = input::first_number(settings.get("filament_diameter").unwrap()).unwrap();
    let p = d::import_reader(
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
    let opts = SimOptions {
        max_elements: 400_000,
        ..options()
    };
    let a = x::simulate_observed(&p, &opts, &x::DirectOptions::default()).unwrap();
    let b = run::run(&file, &opts).unwrap();
    compare_view(&a.view, &b.view);
    assert!(a.view.len() > 1000);
    assert_eq!(a.report["optimizer_eligibility"]["eligible"], false);
    assert!(a.report["timing"]["total_time_s"].is_null()); // retained unknown startup/end actions
    let source_volume = p
        .events
        .iter()
        .filter_map(|e| e.volumes.deposited_command_mm3)
        .sum::<f64>();
    near(
        number(&a.report["volume_accounting"]["deposited_command_known_mm3"]),
        source_volume,
        1e-8,
    );
}

#[test]
fn multispan_native_diagnostics_are_counted_located_and_reported_once() {
    let (_temp, original) = one_wall(0.42);
    let d::ScheduleSource::Native { intent } = &original.source else {
        panic!("native")
    };
    let mut paths = intent.paths.clone();
    let path = paths.get_mut("independent-wall").unwrap();
    path.points = (0..=128)
        .map(|i| d::PointMm([96. + 8. * i as f64 / 128., 96., 0.2]))
        .collect();
    path.memberships = vec![vec![]; 128];
    let intent = d::DepositionPlan::new(
        intent.manufacturing.single().unwrap(),
        paths,
        intent.dependencies.clone(),
        &d::Limits::default(),
    )
    .unwrap();
    let schedule =
        d::ScheduledPlan::from_native(&intent, &["independent-wall".into()], &d::Limits::default())
            .unwrap();
    let machine = machine();
    let limits = d::Limits::default();
    let process = l::ProcessOptions {
        operating_policy: Some(
            l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
                .unwrap(),
        ),
        ..l::ProcessOptions::default()
    };
    let execution = l::prepare(&schedule, &machine, &process, &limits).unwrap();
    let prepared = x::prepare_execution(&execution, &x::DirectOptions::default()).unwrap();
    let model = prepared
        .moves()
        .iter()
        .filter(|r| {
            r.process.kind == Kind::Extrude && r.origin.extrusion_role == d::ExtrusionRole::Model
        })
        .collect::<Vec<_>>();
    assert_eq!(model.len(), 128);
    let rows = prepared
        .issues()
        .iter()
        .filter(|r| r["code"] == "model_role_defaulted")
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["count"], model.len());
    assert_eq!(
        rows[0]["first_event_id"],
        model.first().unwrap().origin.event_id
    );
    assert_eq!(
        rows[0]["last_event_id"],
        model.last().unwrap().origin.event_id
    );
    let result =
        x::simulate_execution(&execution, &options(), &x::DirectOptions::default()).unwrap();
    assert!(!result.view.is_empty());
    let reasons = result.report["execution_scope"]["reasons"]
        .as_array()
        .unwrap();
    assert_eq!(
        reasons
            .iter()
            .filter(|r| r["code"] == "model_role_defaulted")
            .count(),
        1
    );
    assert_eq!(
        result.report["analysis"]["direct_issues_ref"],
        "#/execution_scope/reasons"
    );
    for location in ["/timing/issues", "/optimizer_eligibility/reasons"] {
        for reference in result.report.pointer(location).unwrap().as_array().unwrap() {
            if let Some(pointer) = reference["reason_ref"].as_str() {
                let full = result
                    .report
                    .pointer(pointer.strip_prefix('#').unwrap())
                    .unwrap();
                assert_eq!(reference["code"], full["code"]);
                assert_eq!(reference["count"], full["count"]);
                assert!(reference.get("reason").is_none());
                assert!(full["count"].as_u64().unwrap() > 0);
            }
        }
    }
}

#[test]
fn captured_m204_pair_overrides_s_and_incomplete_pair_never_defines_acceleration() {
    for (command, expected) in [
        ("M204 S900 P400 T600", Some(400.)),
        ("M204 P600 T400", Some(400.)),
        ("M204 S900 P400", Some(900.)),
        ("M204 P400", None),
    ] {
        let text = PROGRAM.replace("M204 S1000", command);
        let mut opts = import_options();
        opts.dialect = d::Dialect::Qidi;
        let p = d::import_reader(text.as_bytes(), &opts).unwrap();
        let prepared = x::prepare_observed(&p, &x::DirectOptions::default()).unwrap();
        let rows = prepared
            .moves()
            .iter()
            .filter(|r| r.process.kind == Kind::Extrude)
            .collect::<Vec<_>>();
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|r| r.process.accel_mm_s2 == expected));
        let timed = x::time_prepared(&prepared, &motion()).unwrap();
        assert!(!timed.complete); // actual macro also sets unmapped ACCEL_TO_DECEL
        assert!(
            timed
                .issues
                .iter()
                .any(|r| r["code"] == "unmodeled_motion_limit")
        );
    }
}

#[test]
fn unmodeled_motion_state_invalidates_total_timing() {
    let p = observed(&PROGRAM.replace("M204 S1000", "M204 S1000\nM205 X12 Y12"));
    let prepared = x::prepare_observed(&p, &x::DirectOptions::default()).unwrap();
    let timed = x::time_prepared(&prepared, &motion()).unwrap();
    assert!(!timed.complete);
    assert!(timed.issues.iter().any(|r| r["code"] == "unmodeled_state"));
    let result = x::simulate_observed(&p, &options(), &x::DirectOptions::default()).unwrap();
    assert_eq!(result.report["timing"]["complete"], false);
    assert!(result.report["timing"]["total_time_s"].is_null());
    assert_eq!(result.report["optimizer_eligibility"]["eligible"], false);
}

#[test]
fn commanded_bed_and_fan_changes_reach_thermal_field_as_assumptions_across_unknown_wait() {
    let mut results = Vec::new();
    for (bed, fan) in [(55, 0), (85, 0), (55, 255)] {
        // Full prospective Engine, two explicitly profiled strata at the same XY.
        // Unknown wait is retained; the subsequent FIVE known seconds are explicit.
        let text = format!(
            "M83\nG90\nT0\nM140 S55\nM104 S220\nM204 S1000\nM106 S0\n; FEATURE: Outer wall\n; WIDTH:0.42\n; HEIGHT:0.2\n; LAYER_HEIGHT:0.2\nG1 X0 Y0 Z0.2 F1200\nG1 X10 E0.314\nM400\nM140 S{bed}\nM106 S{fan}\nM190 S{bed}\nG4 S5\nG1 X0 Y0 Z0.4 F1200\nG1 X10 E0.314\nM400\n"
        );
        let temp = Temp::new();
        let file = temp.0.join("thermal-boundaries.gcode");
        fs::write(&file, &text).unwrap();
        let opts = SimOptions {
            thermal: "field".into(),
            ..options()
        };
        let result =
            x::simulate_observed(&observed(&text), &opts, &x::DirectOptions::default()).unwrap();
        let legacy = run::run(&file, &opts).unwrap();
        compare_view(&result.view, &legacy.view);
        for report in [&result.report, &legacy.report] {
            assert_eq!(
                report["thermal_boundary_assumptions"]["source"],
                "commanded_targets"
            );
            assert_eq!(
                report["thermal_boundary_assumptions"]["bed_response"],
                "instantaneous_target_model_assumption"
            );
            assert_eq!(
                report["thermal_boundary_assumptions"]["fan_response"],
                "instantaneous_command_model_assumption"
            );
            assert_eq!(
                report["thermal_boundary_assumptions"]["heater_warmup_modeled"],
                false
            );
            assert_eq!(
                report["thermal_boundary_assumptions"]["temperatures_measured"],
                false
            );
            assert!(report["timing"]["total_time_s"].is_null());
            assert!(
                !report["timing"]["unresolved"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(report["optimizer_eligibility"]["eligible"], false);
        }
        let upper = (0..result.view.len())
            .filter(|&i| result.view.z[i] > 0.3)
            .collect::<Vec<_>>();
        assert!(!upper.is_empty());
        results.push(
            upper
                .iter()
                .map(|&i| result.view.substrate_c[i])
                .sum::<f64>()
                / upper.len() as f64,
        );
    }
    assert!(
        results[1] > results[0] + 1e-5,
        "hotter commanded bed must reach substrate: {results:?}"
    );
    assert!(
        results[2] < results[0] - 1e-5,
        "commanded fan must cool substrate: {results:?}"
    );
}

fn diagnostic_reasons(rows: &[Value], code: &str) -> BTreeMap<String, u64> {
    let mut result = BTreeMap::new();
    for row in rows.iter().filter(|row| row["code"] == code) {
        let reason = row["reason"].as_str().unwrap().to_owned();
        assert!(
            result
                .insert(reason, row["count"].as_u64().unwrap())
                .is_none(),
            "Identical reasons must have one aggregate"
        );
    }
    result
}
fn reason_counts<'a>(reasons: impl Iterator<Item = &'a str>) -> BTreeMap<String, u64> {
    let mut result = BTreeMap::new();
    for reason in reasons {
        *result.entry(reason.to_owned()).or_insert(0) += 1;
    }
    result
}

#[test]
fn native_execution_retains_every_distinct_plan_and_machine_unresolved_reason() {
    let (_temp, schedule) = one_wall(0.42);
    let machine = machine();
    let limits = d::Limits::default();
    let d::ScheduleSource::Native { intent } = &schedule.source else {
        panic!("native")
    };
    let process = l::ProcessOptions {
        operating_policy: Some(
            l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
                .unwrap(),
        ),
        ..l::ProcessOptions::default()
    };
    // Use actual captured source expansion, without adding or rehashing invented
    // unresolved fields on an otherwise validated ExecutionPlan.
    let execution = l::prepare(&schedule, &machine, &process, &limits).unwrap();
    let expected_plan = reason_counts(execution.unresolved.iter().map(String::as_str));
    let expected_machine = reason_counts(
        execution
            .machine_actions
            .iter()
            .flat_map(|(_, action)| action.unresolved.iter().map(String::as_str)),
    );
    assert!(
        expected_plan.len() >= 2,
        "Needs genuine distinct unresolved plan items"
    );
    assert!(
        expected_machine.len() >= 2,
        "Needs genuine distinct unresolved machine effects"
    );
    let prepared = x::prepare_execution(&execution, &x::DirectOptions::default()).unwrap();
    assert_eq!(
        diagnostic_reasons(prepared.issues(), "execution_unresolved"),
        expected_plan
    );
    assert_eq!(
        diagnostic_reasons(prepared.issues(), "machine_effect_unresolved"),
        expected_machine
    );
    let result =
        x::simulate_execution(&execution, &options(), &x::DirectOptions::default()).unwrap();
    assert!(!result.view.is_empty());
    let reasons = result.report["execution_scope"]["reasons"]
        .as_array()
        .unwrap();
    assert_eq!(
        diagnostic_reasons(reasons, "execution_unresolved"),
        expected_plan
    );
    assert_eq!(
        diagnostic_reasons(reasons, "machine_effect_unresolved"),
        expected_machine
    );
    assert_eq!(result.report["optimizer_eligibility"]["eligible"], false);
}

#[test]
fn distinct_unknown_commands_survive_aggregation_and_repeated_command_keeps_count() {
    let text = PROGRAM.replace(
        "M400\n",
        "M400\nMYSTERY_A\nMYSTERY_B\nMYSTERY_A\nG1 X10 Y0 Z0.2\n",
    );
    let plan = observed(&text);
    let unknown = plan
        .events
        .iter()
        .filter_map(|event| {
            if let d::EventKind::Opaque {
                command, reason, ..
            } = &event.kind
            {
                Some((event.id.as_str(), command.as_str(), reason.as_str()))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(unknown.len(), 3);
    assert_eq!(unknown[0].1, "MYSTERY_A");
    assert_eq!(unknown[1].1, "MYSTERY_B");
    assert_eq!(unknown[2].1, "MYSTERY_A");
    assert_eq!(unknown[0].2, unknown[1].2); // same parser reason, distinct commands
    let expected = BTreeMap::from([
        (format!("MYSTERY_A: {}", unknown[0].2), 2),
        (format!("MYSTERY_B: {}", unknown[1].2), 1),
    ]);
    let prepared = x::prepare_observed(&plan, &x::DirectOptions::default()).unwrap();
    assert_eq!(
        diagnostic_reasons(prepared.issues(), "opaque_effect"),
        expected
    );
    let repeated = prepared
        .issues()
        .iter()
        .find(|row| {
            row["code"] == "opaque_effect"
                && row["reason"] == format!("MYSTERY_A: {}", unknown[0].2)
        })
        .unwrap();
    assert_eq!(repeated["first_event_id"], unknown[0].0);
    assert_eq!(repeated["last_event_id"], unknown[2].0);
    let result = x::simulate_observed(&plan, &options(), &x::DirectOptions::default()).unwrap();
    assert!(!result.view.is_empty());
    assert_eq!(
        diagnostic_reasons(
            result.report["execution_scope"]["reasons"]
                .as_array()
                .unwrap(),
            "opaque_effect"
        ),
        expected
    );
    assert!(result.report["timing"]["total_time_s"].is_null());
    assert_eq!(result.report["optimizer_eligibility"]["eligible"], false);
    for reference in result.report["optimizer_eligibility"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["code"] == "opaque_effect")
    {
        let pointer = reference["reason_ref"]
            .as_str()
            .unwrap()
            .strip_prefix('#')
            .unwrap();
        let full = result.report.pointer(pointer).unwrap();
        assert_eq!(reference["count"], full["count"]);
        assert!(expected.contains_key(full["reason"].as_str().unwrap()));
    }
}

#[test]
fn direct_and_emitted_origins_keep_actual_layer_and_calling_effect_identity() {
    let (_workspace, original) = one_wall(0.42);
    let d::ScheduleSource::Native { intent } = original.source else {
        panic!("native")
    };
    let mut paths = intent.paths.clone();
    let mut second = paths.values().next().unwrap().clone();
    second.id = "deliberately-not-a-layer-label".into();
    second.stratum.id = "another-arbitrary-stratum-label".into();
    second.stratum.top_z_mm = 0.4;
    for p in &mut second.points {
        p.0[2] = 0.4;
    }
    let first = paths.keys().next().unwrap().clone();
    let second_id = second.id.clone();
    paths.insert(second.id.clone(), second);
    let limits = d::Limits::default();
    let intent = d::DepositionPlan::new(
        intent.manufacturing.single().unwrap(),
        paths,
        vec![],
        &limits,
    )
    .unwrap();
    let schedule = d::ScheduledPlan::from_native(&intent, &[first, second_id], &limits).unwrap();
    let machine = machine();
    let process = l::ProcessOptions {
        operating_policy: Some(
            l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
                .unwrap(),
        ),
        ..l::ProcessOptions::default()
    };
    let execution = l::prepare(&schedule, &machine, &process, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let direct = x::prepare_execution(&execution, &x::DirectOptions::default()).unwrap();
    let emitted = x::prepare_emitted(&execution, &output, &x::DirectOptions::default()).unwrap();
    let mut layers = std::collections::BTreeSet::new();
    let mut effects = 0;
    for prepared in [&direct, &emitted] {
        for row in prepared.moves() {
            let source = execution
                .events
                .iter()
                .find(|e| e.id == row.origin.layer_source_event_id)
                .unwrap();
            assert_eq!(row.origin.layer, source.layer);
            assert_eq!(
                row.origin.layer_source_event_sha256,
                m::canonical_hash(source).unwrap()
            );
            if row.origin.event_id.contains("/effect/") {
                effects += 1;
            }
            if row.process.extrusion_mm > 0. && row.origin.object_id.as_deref() == Some("model") {
                layers.insert(row.origin.layer);
            }
        }
    }
    assert!(
        effects > 0,
        "actual captured machine effects must exercise caller binding"
    );
    assert_eq!(layers, std::collections::BTreeSet::from([1, 2]));
    let mut forged = execution.clone();
    let index = forged
        .origins
        .iter()
        .position(|o| o.phase == l::Phase::Deposition)
        .unwrap();
    forged.events[index].layer += 100;
    forged.sha256 = forged.content_hash().unwrap();
    assert!(x::prepare_execution(&forged, &x::DirectOptions::default()).is_err());
    let mut forged_output = output.clone();
    forged_output
        .sidecar
        .commands
        .iter_mut()
        .find(|c| c.origin.phase == l::Phase::Deposition)
        .unwrap()
        .event
        .layer += 100;
    forged_output.sidecar.sha256 = forged_output.sidecar.content_hash().unwrap();
    assert!(x::prepare_emitted(&execution, &forged_output, &x::DirectOptions::default()).is_err());
}

#[test]
fn audited_emission_retains_native_intent_and_independently_imported_actuator_volume() {
    let (_temp, schedule) = one_wall(0.42);
    let machine = machine();
    let limits = d::Limits::default();
    let d::ScheduleSource::Native { intent } = &schedule.source else {
        panic!("native")
    };
    let process = l::ProcessOptions {
        operating_policy: Some(
            l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
                .unwrap(),
        ),
        ..Default::default()
    };
    let execution = l::prepare(&schedule, &machine, &process, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let audit = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &limits,
    )
    .unwrap();
    let raw = d::import_reader(
        output.gcode.as_bytes(),
        &d::ImportOptions {
            filament_diameter_mm: BTreeMap::from([(0, machine.filament_diameter_mm())]),
            limits: limits.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    // A plain G-code import still has no authority to invent desired matter.
    assert!(raw.events.iter().all(|e| e.volumes.desired_mm3.is_none()
        && e.spans.iter().all(|s| s.volumes.desired_mm3.is_none())));
    let prepared = x::prepare_emitted(&execution, &output, &x::DirectOptions::default()).unwrap();
    assert!(audit.desired_mm3 > 0.);
    near(
        number(&prepared.accounting()["desired_known_mm3"]),
        audit.desired_mm3,
        VOLUME_MM3,
    );
    let mut checked = 0;
    let mut command_rounding_seen = false;
    for mapped in output
        .sidecar
        .commands
        .iter()
        .filter(|m| m.origin.phase == l::Phase::Deposition)
    {
        let imported = raw
            .events
            .iter()
            .find(|e| e.source_line == Some(mapped.line) && e.raw_command.is_some())
            .unwrap();
        assert_eq!(imported.spans.len(), mapped.event.spans.len());
        let rows = prepared
            .moves()
            .iter()
            .filter(|r| r.origin.source_line == Some(mapped.line))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), imported.spans.len());
        for (index, row) in rows.iter().enumerate() {
            let original = &mapped.event.spans[index];
            let parsed = &imported.spans[index];
            assert_eq!(row.origin.span_index, Some(index));
            assert_eq!(row.origin.layer_source_event_id, mapped.event.id);
            assert_eq!(
                row.origin.layer_source_event_sha256,
                m::canonical_hash(&mapped.event).unwrap()
            );
            assert_eq!(row.origin.volumes.desired_mm3, original.volumes.desired_mm3);
            assert_eq!(
                row.origin.volumes.commanded_mm3,
                parsed.volumes.commanded_mm3
            );
            assert_eq!(
                row.origin.volumes.deposited_command_mm3,
                parsed.volumes.deposited_command_mm3
            );
            assert_eq!(row.origin.volumes.simulated_delivered_mm3, None);
            assert_eq!(row.process.start, Some(parsed.start.0));
            assert_eq!(row.process.end, Some(parsed.end.0));
            command_rounding_seen |= original.volumes.commanded_mm3 != parsed.volumes.commanded_mm3;
            checked += 1;
        }
    }
    assert!(checked > 0);
    assert!(
        command_rounding_seen,
        "The independent imported E must retain real emitter rounding, not copy plan volume"
    );
    // Caller-rehashing a sidecar cannot grant changed intent authority.
    let mut forged = output.clone();
    let mapped = forged
        .sidecar
        .commands
        .iter_mut()
        .find(|m| m.origin.phase == l::Phase::Deposition)
        .unwrap();
    mapped.event.volumes.desired_mm3 = Some(mapped.event.volumes.desired_mm3.unwrap() + 0.1);
    mapped.event.spans[0].volumes.desired_mm3 = mapped.event.volumes.desired_mm3;
    forged.sidecar.sha256 = forged.sidecar.content_hash().unwrap();
    assert_eq!(
        x::prepare_emitted(&execution, &forged, &x::DirectOptions::default())
            .unwrap_err()
            .code,
        "lowering_audit"
    );
}

#[test]
fn captured_heater_wait_assumptions_bind_identically_before_and_after_emission() {
    let (_temp, schedule) = one_wall(0.42);
    let machine = machine();
    let limits = d::Limits::default();
    let d::ScheduleSource::Native { intent } = &schedule.source else {
        panic!("native")
    };
    let process = l::ProcessOptions {
        operating_policy: Some(
            l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
                .unwrap(),
        ),
        ..Default::default()
    };
    let execution = l::prepare(&schedule, &machine, &process, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let empty = x::DirectOptions::default();
    let before = x::time_prepared(
        &x::prepare_execution(&execution, &empty).unwrap(),
        &motion(),
    )
    .unwrap();
    let mut bound = x::DirectOptions {
        duration_plan_sha256: Some(execution.sha256.clone()),
        ..Default::default()
    };
    let mut nozzle_waits = 0;
    let mut bed_waits = 0;
    for (index, action) in &execution.machine_actions {
        for (effect_index, effect) in action.effects.iter().enumerate() {
            let seconds = match &effect.kind {
                d::EventKind::Wait { condition } if condition.starts_with("extruder in [") => {
                    nozzle_waits += 1;
                    7.25
                }
                d::EventKind::Temperature {
                    heater, wait: true, ..
                } if heater == "bed" => {
                    bed_waits += 1;
                    11.5
                }
                _ => continue,
            };
            assert!(matches!(
                effect.timing,
                d::Timing::Barrier {
                    duration_s: None,
                    ..
                }
            ));
            assert!(bound.durations.insert(
                format!("{}/effect/{effect_index}", execution.events[*index].id),
                x::DurationResolution {
                    event_sha256: m::canonical_hash(effect).unwrap(),
                    seconds,
                    source: "Explicit analytic scenario for this captured heater wait; not measured warmup".into(),
                },
            ).is_none());
        }
    }
    // Actual captured PRINT_START has repeated M109 waits and a distinct M190.
    // Repeated raw commands must keep their individual causal event bindings.
    assert!(nozzle_waits >= 2 && bed_waits >= 1);
    let duration_sum: f64 = bound.durations.values().map(|r| r.seconds).sum();
    let bound_sha = m::canonical_hash(&bound).unwrap();
    let a = x::prepare_execution(&execution, &bound).unwrap();
    let b = x::prepare_emitted(&execution, &output, &bound).unwrap();
    assert_eq!(a.identity()["options"], b.identity()["options"]);
    assert_eq!(m::canonical_hash(&bound).unwrap(), bound_sha);
    let timed_a = x::time_prepared(&a, &motion()).unwrap();
    let timed_b = x::time_prepared(&b, &motion()).unwrap();
    near(
        timed_a.known_time_s - before.known_time_s,
        duration_sum,
        TIME_S,
    );
    near(timed_a.known_time_s, timed_b.known_time_s, TIME_S);
    assert_eq!(
        timed_a.unresolved.len() + bound.durations.len(),
        before.unresolved.len()
    );
    assert_eq!(timed_a.unresolved.len(), timed_b.unresolved.len());
    for prepared in [&a, &b] {
        let mut seen = 0;
        for row in prepared.moves() {
            // Emitted IDs remain import identities. Resolve assumptions through
            // the independently bound calling event and exact effect suffix.
            let Some((_, suffix)) = row.origin.event_id.rsplit_once("/effect/") else {
                continue;
            };
            let key = format!("{}/effect/{suffix}", row.origin.layer_source_event_id);
            if let Some(resolution) = bound.durations.get(&key) {
                assert_eq!(row.process.kind, Kind::Dwell);
                assert_eq!(row.process.seconds, resolution.seconds);
                seen += 1;
            }
        }
        assert_eq!(seen, bound.durations.len());
    }
    let opts = options();
    let direct = x::simulate_execution(&execution, &opts, &bound).unwrap();
    let emitted = x::simulate_emitted(&execution, &output, &opts, &bound).unwrap();
    compare_view(&direct.view, &emitted.view);
    assert_eq!(m::canonical_hash(&bound).unwrap(), bound_sha);
    for report in [&direct.report, &emitted.report] {
        assert_eq!(report["optimizer_eligibility"]["eligible"], false);
        assert_eq!(report["execution_scope"]["complete"], false);
        assert!(
            !report["execution_scope"]["reasons"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(report["timing"]["total_time_s"].is_null());
        assert_eq!(
            report["thermal_boundary_assumptions"]["heater_warmup_modeled"],
            false
        );
    }
    for defect in ["plan", "event", "unused", "known_dwell"] {
        let mut stale = bound.clone();
        let expected = match defect {
            "plan" => {
                stale.duration_plan_sha256 = Some("0".repeat(64));
                "duration_identity"
            }
            "event" => {
                stale.durations.values_mut().next().unwrap().event_sha256 = "0".repeat(64);
                "duration_identity"
            }
            "unused" => {
                let first = stale.durations.values().next().unwrap().clone();
                stale
                    .durations
                    .insert("nonexistent-source-event".into(), first);
                "unused_duration"
            }
            _ => {
                let (index, action) = execution
                    .machine_actions
                    .iter()
                    .find(|(_, a)| {
                        a.effects
                            .iter()
                            .any(|e| matches!(e.timing, d::Timing::Dwell { .. }))
                    })
                    .unwrap();
                let (j, e) = action
                    .effects
                    .iter()
                    .enumerate()
                    .find(|(_, e)| matches!(e.timing, d::Timing::Dwell { .. }))
                    .unwrap();
                stale.durations.insert(
                    format!("{}/effect/{j}", execution.events[*index].id),
                    x::DurationResolution {
                        event_sha256: m::canonical_hash(e).unwrap(),
                        seconds: 1.,
                        source: "Cannot override a known emitted dwell".into(),
                    },
                );
                "duration_identity"
            }
        };
        assert_eq!(
            x::prepare_execution(&execution, &stale).unwrap_err().code,
            expected,
            "{defect}"
        );
        assert_eq!(
            x::prepare_emitted(&execution, &output, &stale)
                .unwrap_err()
                .code,
            expected,
            "{defect}"
        );
    }
}

/// I9(a) acceptance (d), report only (no gate): the pinned Q2 reference (designed-pins,
/// SHA 0d65e5a6…, byte-identical to assets/fslicer/artifacts/pins-05/…/plate_1.gcode)
/// through the G-code parser and `TimedStepper` under both look-ahead models, against the
/// file's own `M73 P<pct> R<min>` curve. `R` is whole minutes, so every reference remaining
/// time carries ±30 s of quantisation; the modelled total excludes the unknown-duration
/// macros (`PRINT_START`, `PRINT_END`, …), which `TimedStepper` records as timing gaps.
#[test]
fn q2_reference_modelled_time_under_both_lookahead_models_is_reported() {
    let path = options()
        .root
        .join("rust-port/tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode");
    let bytes = fs::read(&path).unwrap();
    assert_eq!(
        evidence::digest_bytes(&bytes),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699"
    );
    let text = String::from_utf8(bytes).unwrap();
    let model = input::load_model(
        &options().root,
        None,
        None,
        &json!({}),
        &json!({}),
        &json!({}),
    )
    .unwrap();
    let m = &model["machine"];
    let machine = MotionMachine {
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
    let m73: Vec<(usize, f64, f64)> = text
        .lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let line = line.trim();
            if !line.starts_with("M73 ") {
                return None;
            }
            let (mut p, mut r) = (None, None);
            for token in line.split_whitespace().skip(1) {
                if let Some(v) = token.strip_prefix('P') {
                    p = v.parse::<f64>().ok();
                } else if let Some(v) = token.strip_prefix('R') {
                    r = v.parse::<f64>().ok();
                }
            }
            Some((i + 1, p?, r?))
        })
        .collect();
    assert_eq!(m73.len(), 92);
    let mut runs = Vec::new();
    for lookahead in [Lookahead::TwoPass, Lookahead::OnePassLegacy] {
        let mut parser = process::Parser::new(0.25, 0.01, 100_000).unwrap();
        let mut stepper = process::TimedStepper::with_lookahead(&machine, lookahead);
        let mut timed = Vec::new();
        for (i, line) in text.lines().enumerate() {
            for item in parser.consume(i + 1, line).unwrap() {
                timed.extend(stepper.push(item));
            }
        }
        timed.extend(stepper.finish());
        let total = stepper.clock();
        assert!(
            total.is_finite() && total > 0.,
            "{lookahead:?}: total {total}"
        );
        assert_eq!(stepper.window_overflows(), 0);
        let gaps: Vec<String> = stepper
            .timing_gaps()
            .iter()
            .map(|g| g.name.clone())
            .collect();
        let motion: Vec<&process::TimedMove> =
            timed.iter().filter(|t| t.profile.is_some()).collect();
        let motion_s: f64 = motion.iter().map(|t| t.duration_s).sum();
        // Dwells resolved from `machine.macro_seconds` (TIMELAPSE_TAKE_FRAME on the Q2 model):
        // QIDI's estimator counts macros as zero time, so the comparison is shown both ways.
        let macro_dwell_s: f64 = timed
            .iter()
            .filter(|t| t.profile.is_none() && t.move_data.macro_name.is_some())
            .map(|t| t.duration_s)
            .sum();
        let commanded_s: f64 = motion
            .iter()
            .map(|t| t.move_data.length_mm / t.move_data.feed_mm_s.unwrap_or(50.))
            .sum();
        // Remaining modelled time at each M73 line, with and without the macro dwells.
        let rows: Vec<(f64, f64, f64, f64)> = m73
            .iter()
            .map(|&(line, p, r)| {
                let at = timed.iter().position(|t| t.move_data.line >= line);
                let elapsed = at.map_or(total, |i| timed[i].started_s);
                let macro_before: f64 = timed[..at.unwrap_or(timed.len())]
                    .iter()
                    .filter(|t| t.profile.is_none() && t.move_data.macro_name.is_some())
                    .map(|t| t.duration_s)
                    .sum();
                let remaining = total - elapsed;
                (
                    p,
                    r * 60.,
                    remaining,
                    remaining - (macro_dwell_s - macro_before),
                )
            })
            .collect();
        runs.push((
            lookahead,
            total,
            motion.len(),
            motion_s,
            commanded_s,
            macro_dwell_s,
            gaps,
            rows,
        ));
    }
    let (two, one) = (&runs[0], &runs[1]);
    assert_eq!(two.2, one.2, "both models time the same motion rows");
    assert_eq!(two.6, one.6, "both models see the same timing gaps");
    assert!(
        (two.5 - one.5).abs() < 1e-9,
        "macro dwells are model-independent"
    );
    println!("I9(a) Q2 reference {}", path.display());
    for (lookahead, total, count, motion_s, commanded_s, macro_dwell_s, gaps, _) in &runs {
        println!(
            "  {lookahead:?}: modelled known time {total:.3} s over {count} motion rows \
             (motion {motion_s:.3} s, commanded sum L/F {commanded_s:.3} s, macro dwells \
             {macro_dwell_s:.3} s, other dwells {:.3} s), {} timing gaps: {}",
            total - motion_s - macro_dwell_s,
            gaps.len(),
            gaps.join(",")
        );
    }
    println!(
        "  pct  M73_R_s  rem_two_pass_s  err_two_pass_s  rem_one_pass_s  err_one_pass_s  \
         rem_two_pass_no_macro_s  err_two_pass_no_macro_s"
    );
    let mut errors = (Vec::new(), Vec::new(), Vec::new());
    for (a, b) in two.7.iter().zip(&one.7) {
        assert_eq!(a.0, b.0);
        errors.0.push(a.2 - a.1);
        errors.1.push(b.2 - b.1);
        errors.2.push(a.3 - a.1);
        println!(
            "  {:>4} {:>8.0} {:>15.3} {:>15.3} {:>15.3} {:>15.3} {:>24.3} {:>24.3}",
            a.0,
            a.1,
            a.2,
            a.2 - a.1,
            b.2,
            b.2 - b.1,
            a.3,
            a.3 - a.1
        );
    }
    for (name, e) in [
        ("two-pass", &mut errors.0),
        ("one-pass", &mut errors.1),
        ("two-pass without macro dwells", &mut errors.2),
    ] {
        let mean = e.iter().sum::<f64>() / e.len() as f64;
        e.sort_by(|x, y| x.total_cmp(y));
        println!(
            "  signed error {name}: min {:.3} s, median {:.3} s, max {:.3} s, mean {mean:.3} s (n={})",
            e[0],
            e[e.len() / 2],
            e[e.len() - 1],
            e.len()
        );
    }
}


#[test]
fn simulation_refuses_an_invalid_checkout_override() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let temp = std::env::temp_dir().join(format!("3dp-invalid-root-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&temp).unwrap();
    let output_dir = temp.join("simulation");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(["simulate", "run"])
        .arg(root.join("tests/fixtures/sim_simple.gcode"))
        .arg("--output").arg(&output_dir)
        .args(["--no-mesh", "--no-dynamics", "--thermal", "lumped", "--json"])
        .env("THREEDP_ROOT", temp.join("missing-checkout"))
        .output().unwrap();
    assert_eq!(result.status.code(), Some(3), "{}", String::from_utf8_lossy(&result.stderr));
    let envelope: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "environment_unavailable");
    assert!(!output_dir.exists());
    std::fs::remove_dir_all(temp).unwrap();
}
