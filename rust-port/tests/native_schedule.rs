//! Actual nominal native beads bound to the retained FS00 two-object geometry.
//! These analytic paths exercise geometry, not a slicer/firmware/physical print.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::walls;
use threedp_rs::{
    deposition as d, evidence, manufacturing as m, native_foundation as f, native_schedule as n,
    planar as p,
};

struct Case {
    dir: PathBuf,
    frozen: m::FrozenPlan,
}
impl Case {
    fn retain<T: serde::Serialize>(&self, name: &str, value: &T) {
        let mut writer = std::io::BufWriter::new(fs::File::create(self.dir.join(name)).unwrap());
        serde_json::to_writer(&mut writer, value).unwrap();
        std::io::Write::flush(&mut writer).unwrap();
    }
    fn retain_lowering(
        &self,
        execution: &threedp_rs::lowering::ExecutionPlan,
        output: &threedp_rs::lowering::LoweredOutput,
    ) {
        self.retain("actual-execution.json", execution);
        self.retain("actual-sidecar.json", &output.sidecar);
        fs::write(self.dir.join("actual.gcode"), &output.gcode).unwrap();
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "retained failed FS07 source fixture: {}",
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
fn fixture(declared_gap: f64) -> Case {
    let dir = std::env::temp_dir().join(format!("fs07-schedule-{}", uuid::Uuid::new_v4()));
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
    Case {
        frozen: m::freeze(&dir, r).unwrap(),
        dir,
    }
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

fn member(id: &str) -> d::FeatureMembership {
    d::FeatureMembership {
        feature_id: id.into(),
        start_fraction: 0.,
        end_fraction: 1.,
    }
}
fn path(
    id: &str,
    object: &str,
    x0: f64,
    x1: f64,
    y: f64,
    z: f64,
    height: f64,
    width: f64,
) -> d::NativePath {
    let members = if object == "model" {
        vec![member("contact-bottom")]
    } else if z == 5.8 {
        vec![member("pin-tip")]
    } else {
        vec![]
    };
    d::NativePath {
        id: id.into(),
        object_id: object.into(),
        material_id: "example-polymer".into(),
        tool: 0,
        role: d::ExtrusionRole::Model,
        stratum: d::Stratum {
            id: format!("z-{z}"),
            top_z_mm: z,
            height_mm: height,
        },
        points: vec![d::PointMm([x0, y, z]), d::PointMm([x1, y, z])],
        bead: d::DesiredBead {
            width_mm: width,
            height_mm: height,
            cross_section: d::CrossSection::RoundedRectangle,
        },
        desired_volume_mm3: (x1 - x0).abs()
            * (height * (width - height) + std::f64::consts::PI * height * height / 4.),
        memberships: vec![members],
    }
}
fn paths(taper: bool) -> Vec<d::NativePath> {
    let mut paths = Vec::new();
    // Original FS00 native fixed slab policy: .20 then .16 to 5.80. These are
    // actual positive-length beads, not stored footprints or rooted flags.
    for i in 0..=35 {
        let z = (20 + 16 * i) as f64 / 100.;
        let width = if taper {
            0.8 - 0.1 * i as f64 / 35.
        } else {
            0.8
        };
        paths.push(path(
            &format!("pin-{i:02}"),
            "designed_pins",
            112.4,
            113.6,
            104.,
            z,
            if i == 0 { 0.2 } else { 0.16 },
            width,
        ));
    }
    let mut model = path("bottom", "model", 112.6, 113.4, 104., 6.24, 0.2, 0.4);
    // Gap must use bead height .20, not this independent .16 stratum metadata.
    model.stratum.height_mm = 0.16;
    paths.push(model);
    paths
}
fn plan(c: &Case, paths: Vec<d::NativePath>) -> d::DepositionPlan {
    d::DepositionPlan::new(
        &c.frozen,
        paths.into_iter().map(|p| (p.id.clone(), p)).collect(),
        vec![],
        &d::Limits::default(),
    )
    .unwrap()
}
fn classify(p: &d::DepositionPlan) -> f::FoundationReport {
    f::classify(
        p,
        &["bottom".into()],
        &p::AccuracyPolicy::default(),
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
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
fn captured_machine() -> threedp_rs::lowering::MachineProfile {
    threedp_rs::lowering::MachineProfile::captured_q2(
        &root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap()
}
fn profile(machine_hash: &str) -> n::ScheduleProfile {
    n::ScheduleProfile {
        operating_policy: None,
        bridge_process: None,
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
        startup_occupancy: Some(
            n::startup_occupancy(&captured_machine(), &d::Limits::default()).unwrap(),
        ),
        nozzle_tip_contact_component: None,
        designed_tip_contact_max_z_mm: 0.,
        initial_position: d::PointMm([158., 2.5, 1.]),
        cooling_park: d::PointMm([150., 90., 15.]),
        lift_heights_mm: vec![1., 5., 12.],
        avoidance_xy_mm: vec![[90., 90.]],
        protected_surfaces: vec![],
        travel_crossing_cost_s: 0.01,
        max_attempts: 3,
    }
}
fn obstacle(id: &str, min: [f64; 3], max: [f64; 3]) -> n::Obstacle {
    n::Obstacle {
        id: id.into(),
        bounds: bx(min, max),
        uncertainty_mm: [0.; 3],
    }
}
fn checked(
    e: &n::Envelope,
    prior: &[n::Obstacle],
    a: [f64; 3],
    z: [f64; 3],
) -> Vec<n::ClearanceWitness> {
    n::check_motion(
        e,
        prior,
        &[],
        d::PointMm(a),
        d::PointMm(z),
        true,
        &mut budget(),
    )
    .unwrap()
}
#[test]
fn full_head_detects_shroud_over_pin_and_raster_cannot_erase_between_cell_obstacle() {
    let p = profile(&"a".repeat(64));
    let pin = obstacle("tall-pin", [12.8, 9.8, 0.], [13.2, 10.2, 6.]);
    let checks = checked(&p.envelope, &[pin], [10., 8., 1.], [10., 12., 1.]);
    assert!(
        checks
            .iter()
            .find(|c| c.component == "nozzle")
            .unwrap()
            .clear
    );
    assert!(
        !checks
            .iter()
            .find(|c| c.component == "shroud")
            .unwrap()
            .clear
    );
    let needle = obstacle(
        "between-cell",
        [20.9999, 10.9999, 0.],
        [21.0001, 11.0001, 2.],
    );
    let checks = checked(&p.envelope, &[needle], [19., 11., 1.], [23., 11., 1.]);
    assert!(
        !checks
            .iter()
            .find(|c| c.component == "nozzle")
            .unwrap()
            .clear
    );
    assert_eq!(
        checks.iter().find(|c| !c.clear).unwrap().method,
        "continuous_minkowski_box_sweep"
    );
}
#[test]
fn complete_vertical_ascent_descent_and_gantry_tracking_are_checked() {
    let mut p = profile(&"b".repeat(64));
    let shelf = obstacle("above-ascent", [9., 9., 5.], [11., 11., 6.]);
    for (a, z) in [
        ([10., 10., 1.], [10., 10., 8.]),
        ([10., 10., 8.], [10., 10., 1.]),
    ] {
        let c = checked(&p.envelope, std::slice::from_ref(&shelf), a, z);
        assert!(c.iter().any(|w| !w.clear));
    }
    p.envelope.components[3].frame.follows_nozzle_axis = [false, true, true];
    p.envelope.components[3].frame.translation_mm = [10., 0., 0.];
    p.envelope
        .static_obstacles
        .push(obstacle("gantry-stop", [9., 9., 10.5], [11., 11., 12.]));
    let c = checked(&p.envelope, &[], [150., 10., 1.], [151., 10., 1.]);
    assert!(!c.iter().find(|c| c.component == "gantry").unwrap().clear);
    assert!(c.iter().find(|c| c.component == "nozzle").unwrap().clear);
}
#[test]
fn interval_sweep_preserves_small_real_penetration_at_large_coordinates_and_exact_tip_contact() {
    let local = bx([0., 0., 0.], [0.1, 1., 1.]);
    let obstacle = bx([999999., 0., 0.], [1000000., 1., 1.]);
    assert!(n::swept_box_intersects(
        &local,
        [999998.9, 0., 0.],
        [999998.9, 0., 0.],
        &obstacle
    ));
    // Entry and exit separated by a representable sliver must not collapse to
    // an empty time interval after quotient rounding.
    let wall = bx([1., 1., 0.], [1.000000000000001, 1.000000000000001, 1.]);
    let small = bx([0., 0., 0.], [f64::EPSILON, f64::EPSILON, 1.]);
    assert!(n::swept_box_intersects(
        &small,
        [0., 0., 0.],
        [2., 2., 0.],
        &wall
    ));
    assert!(n::swept_box_intersects(
        &small,
        [2., 2., 0.],
        [0., 0., 0.],
        &wall
    ));
    let nozzle = bx([-0.2, -0.2, 0.], [0.2, 0.2, 1.]);
    let bead = bx([0., 0., 0.], [1., 1., 0.2]);
    assert!(!n::swept_box_intersects(
        &nozzle,
        [0.5, 0.5, 0.2],
        [0.7, 0.5, 0.2],
        &bead
    ));
    assert!(n::swept_box_intersects(
        &nozzle,
        [0.5, 0.5, 0.2_f64.next_down()],
        [0.7, 0.5, 0.2_f64.next_down()],
        &bead
    ));
}
#[test]
fn raster_clear_results_agree_with_independent_rational_axis_sweeps() {
    let p = profile(&"c".repeat(64));
    // Coordinates are exact eighths. Independent analytical axis-overlap oracle,
    // no calls to the scheduler's sweep formula or grid implementation.
    for x in 0..30 {
        let pin = obstacle(
            "rational-pin",
            [x as f64, 8., 0.],
            [x as f64 + 0.125, 8.125, 6.],
        );
        for y in [4., 8., 12., 20.] {
            let a = [5., y, 1.];
            let z = [15., y, 1.];
            let checks = checked(&p.envelope, std::slice::from_ref(&pin), a, z);
            for (component, witness) in p.envelope.components.iter().zip(&checks) {
                let local = &component.local_bounds;
                let intersects = 15. + local.max[0] > pin.bounds.min[0]
                    && 5. + local.min[0] < pin.bounds.max[0]
                    && y + local.max[1] > pin.bounds.min[1]
                    && y + local.min[1] < pin.bounds.max[1]
                    && 1. + local.max[2] > pin.bounds.min[2]
                    && 1. + local.min[2] < pin.bounds.max[2];
                if witness.clear {
                    assert!(
                        !intersects,
                        "false clear for component {} x{x} y{y}",
                        component.id
                    );
                }
                if witness.method == "outward_complete_height_raster" {
                    assert!(witness.clear && !intersects);
                }
            }
        }
    }
}
#[test]
fn real_source_bound_pin_contact_schedule_preserves_dependencies_identity_and_complete_incumbent_on_budget_stop()
 {
    let c = fixture(0.24);
    let intent = plan(&c, paths(false));
    let foundation = classify(&intent);
    let before = serde_json::to_vec(&intent).unwrap();
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.max_attempts = 1;
    let result = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert_eq!(result.stop, n::StopReason::Budget);
    let best = result
        .best
        .expect("complete supported pin/contact schedule before attempt budget stop");
    assert_eq!(result.candidate_sha256, c.frozen.candidate_sha256());
    assert_eq!(best.candidate_sha256, c.frozen.candidate_sha256());
    assert_eq!(best.schedule.events.len(), intent.paths.len());
    let positions: BTreeMap<_, _> = best
        .schedule
        .events
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.clone(), i))
        .collect();
    for dependency in &foundation.dependencies {
        assert!(positions[&dependency.before] < positions[&dependency.after]);
    }
    assert!(
        best.clearance
            .iter()
            .all(|m| m.witnesses.iter().all(|w| w.clear))
    );
    assert!(
        best.unresolved
            .iter()
            .any(|s| s.starts_with("contact_process_pending"))
    );
    n::verify(&best, &d::Limits::default(), &mut budget()).unwrap();
    assert_eq!(serde_json::to_vec(&intent).unwrap(), before);
    let mut cancelled = budget();
    cancelled.cancel();
    let stopped = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut cancelled,
    )
    .unwrap();
    assert_eq!(stopped.stop, n::StopReason::Budget);
    assert!(stopped.best.is_none());
    assert_eq!(stopped.candidate_sha256, best.candidate_sha256);
    let repeat = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert_eq!(repeat.best.unwrap(), best);
}
#[test]
fn real_three_attempt_search_keeps_one_incumbent_under_original_source_budget() {
    let c = fixture(0.24);
    let intent = plan(&c, paths(false));
    let foundation = classify(&intent);
    let original = serde_json::to_vec(&intent).unwrap();
    let policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    assert_eq!(policy.max_attempts, 3);
    let resources = intent.manufacturing.resources();
    assert_eq!(resources.memory_bytes, 64 * 1024 * 1024);
    let limits = d::Limits::default();
    let result = n::schedule(
        &intent,
        &foundation,
        &policy,
        &limits,
        &mut p::WorkBudget::new(resources).unwrap(),
    )
    .unwrap();
    assert_eq!(
        result.stop,
        n::StopReason::DeclaredAlternativesComplete,
        "{:?}",
        result.diagnostics
    );
    assert!(result.diagnostics.is_empty());
    let best = result
        .best
        .as_ref()
        .expect("all three real candidates leave a complete incumbent");
    assert_eq!(best.schedule.events.len(), intent.paths.len());
    assert!(best.search_attempt < 3);
    assert!(
        best.clearance
            .iter()
            .all(|motion| motion.witnesses.iter().all(|w| w.clear))
    );
    n::verify(best, &limits, &mut p::WorkBudget::new(resources).unwrap()).unwrap();
    let repeat = n::schedule(
        &intent,
        &foundation,
        &policy,
        &limits,
        &mut p::WorkBudget::new(resources).unwrap(),
    )
    .unwrap();
    assert_eq!(repeat, result);
    assert_eq!(serde_json::to_vec(&intent).unwrap(), original);
    // Cancellation must not free a fictional incumbent or publish a partial one.
    let mut cancelled = p::WorkBudget::new(resources).unwrap();
    cancelled.cancel();
    let stopped = n::schedule(&intent, &foundation, &policy, &limits, &mut cancelled).unwrap();
    assert_eq!(stopped.stop, n::StopReason::Budget);
    assert!(stopped.best.is_none());
    assert_eq!(stopped.candidate_sha256, best.candidate_sha256);
    assert_eq!(serde_json::to_vec(&intent).unwrap(), original);
}
#[test]
fn incomplete_q2_envelope_never_becomes_qualified_by_rehashing() {
    let c = fixture(0.24);
    let intent = plan(&c, paths(false));
    let foundation = classify(&intent);
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.envelope.qualification = n::Qualification::Unverified {
        reasons: vec!["Q2 sock/covers/frame not measured; photo scenario not qualification".into()],
    };
    let result = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert_eq!(result.stop, n::StopReason::Unqualified);
    let candidate = result
        .best
        .expect("unverified Q2 candidate keeps truthful qualification");
    assert!(matches!(
        candidate.profile.envelope.qualification,
        n::Qualification::Unverified { .. }
    ));
    assert!(
        candidate
            .clearance
            .iter()
            .flat_map(|c| &c.witnesses)
            .all(|w| matches!(w.qualification, n::Qualification::Unverified { .. }))
    );
    assert!(
        candidate
            .unresolved
            .iter()
            .any(|s| s.starts_with("unverified_envelope:"))
    );
    n::verify(&candidate, &d::Limits::default(), &mut budget()).unwrap();
}

fn self_fixture() -> Case {
    let mut c = fixture(0.24);
    let repo = root().parent().unwrap().to_path_buf();
    let source =
        evidence::artifact(&repo.join("assets/fslicer/fixtures/overhang-45deg.stl"))
            .unwrap();
    assert_eq!(
        source.sha256,
        "73094da97fc33e1a5b33491a10b2f8741cd6c63584f01c1f1d3e7e82944c5089"
    );
    let corpus: Value = serde_json::from_slice(
        &fs::read(repo.join("assets/fslicer/corpus-v3.json")).unwrap(),
    )
    .unwrap();
    let case = corpus["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "overhang-45deg")
        .unwrap();
    assert_eq!(case["input"]["sha256"], source.sha256);
    fs::copy(&source.path, c.dir.join("cad/overhang-45deg.stl")).unwrap();
    let mut transform = m::IDENTITY;
    transform[0][3] = 100.;
    transform[1][3] = 100.;
    let geometry = m::Geometry {
        artifact: evidence::artifact(&c.dir.join("cad/overhang-45deg.stl")).unwrap(),
        units: "mm".into(),
        source_to_part: m::IDENTITY,
        part_to_plate: transform,
    };
    let raw = fs::read_to_string(c.dir.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        raw.split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    let text = "Retain the FS00 overhang-45deg source geometry.";
    brief["name"] = json!("overhang-45deg-foundation");
    brief["intent"] = json!("Nominal foundation on retained geometry; no physical qualification.");
    brief["requirements"] = json!([{"id":"overhang-intent","text":text,"kind":"functional","verify":"nominal geometry only"}]);
    for (axis, value) in [("x_mm", 20.), ("y_mm", 8.), ("z_mm", 8.)] {
        brief["envelope"][axis]["value"] = json!(value);
    }
    fs::write(
        c.dir.join("brief/brief.md"),
        format!(
            "# Retained FS00 overhang\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief = evidence::artifact(&c.dir.join("brief/brief.md")).unwrap();
    let cad_path = c.dir.join("cad/opening.cad-part.json");
    let mut cad: Value = serde_json::from_slice(&fs::read(&cad_path).unwrap()).unwrap();
    cad["brief"] = json!(brief);
    cad["source"] = json!(source);
    cad["notes"] = json!(
        "Retained corpus STL imported unchanged into an analytic software workspace; no CAD regeneration or physical validation."
    );
    cad["exports"] = json!([{"format":"stl","object_name":"model","file":geometry.artifact}]);
    write(&cad_path, &cad);
    let mut request = c.frozen.request().declaration().clone();
    request.source = m::WorkspaceSource::Engineered {
        brief: brief.clone(),
        cad: evidence::artifact(&cad_path).unwrap(),
        export_index: 0,
    };
    request.finished_target.geometry = geometry.clone();
    request.objects.truncate(1);
    request.objects[0].geometry = geometry.clone();
    request.features = vec![m::Feature {
        id: "model-volume".into(),
        object_id: "model".into(),
        description:
            "Whole retained mesh bounds for nominal path attribution, not support coverage".into(),
        lineage: vec![source.sha256],
        mapping: m::FeatureMapping::Direct {
            geometry,
            selector: m::Selector::Bounds {
                min_mm: [-8., 0., 0.],
                max_mm: [12., 8., 8.],
            },
        },
    }];
    let req = &mut request.requirements[0];
    req.id = "overhang-intent".into();
    req.purpose = text.into();
    req.feature_ids = vec!["model-volume".into()];
    req.criterion = m::Criterion::Qualitative {
        criterion: text.into(),
    };
    req.evidence_method = "nominal geometry only".into();
    req.origin.document = brief;
    request.slabs.count = 60;
    c.frozen = m::freeze(&c.dir, request).unwrap();
    c
}

#[test]
fn retained_full_overhang_schedules_all_50_source_layers_and_emits_exact_checked_routes() {
    let mut c = self_fixture();
    let accuracy = p::AccuracyPolicy::default();
    // The retained source is globally inward. Keep that original refusal and
    // target; a deliberately authored fresh orientation-only candidate provides
    // the positive source-to-deposition test. No input vertex or profile moves.
    assert_eq!(
        p::section_plan(&c.frozen, &accuracy, &mut budget())
            .unwrap_err()
            .code,
        "contour_orientation"
    );
    let original_target = c.frozen.request().declaration().finished_target.clone();
    let original_object = c.frozen.candidate().objects()[0].clone();
    let candidate =
        p::prepare_inward_convex_shell_candidate(&original_object, &accuracy, &mut budget())
            .unwrap();
    p::verify_orientation_candidate(&candidate.record, &candidate.stl, &mut budget()).unwrap();
    assert_eq!(candidate.record.triangle_count, 12);
    assert_eq!(candidate.record.maximum_vertex_displacement_mm, 0.);
    let candidate_path = c.dir.join("cad/overhang-explicit-orientation.stl");
    fs::write(&candidate_path, &candidate.stl).unwrap();
    let record_path = c.dir.join("cad/overhang-explicit-orientation.json");
    write(&record_path, &json!(candidate.record));
    let old_cad_path = c.dir.join("cad/opening.cad-part.json");
    let mut new_cad: Value = serde_json::from_slice(&fs::read(&old_cad_path).unwrap()).unwrap();
    new_cad["source"] = json!(evidence::artifact(&record_path).unwrap());
    new_cad["notes"] = json!(
        "Explicit inward convex-shell orientation candidate. Original target and source remain unchanged; source facet i maps to candidate facet i with vertex order [0,2,1]. No positional geometry change."
    );
    new_cad["exports"][0]["file"] = json!(evidence::artifact(&candidate_path).unwrap());
    let new_cad_path = c.dir.join("cad/overhang-orientation.cad-part.json");
    write(&new_cad_path, &new_cad);
    let mut declaration = c.frozen.request().declaration().clone();
    if let m::WorkspaceSource::Engineered { cad, .. } = &mut declaration.source {
        *cad = evidence::artifact(&new_cad_path).unwrap();
    } else {
        panic!("engineered source");
    }
    declaration.objects[0].geometry.artifact = evidence::artifact(&candidate_path).unwrap();
    if let m::FeatureMapping::Direct { geometry, .. } = &mut declaration.features[0].mapping {
        *geometry = declaration.objects[0].geometry.clone();
    } else {
        panic!("exact bounds selector");
    }
    declaration.features[0]
        .lineage
        .push(evidence::artifact(&record_path).unwrap().sha256);
    c.frozen = m::freeze(&c.dir, declaration).unwrap();
    assert_eq!(
        c.frozen.request().declaration().finished_target,
        original_target
    );
    let original_mesh = p::load_object(&original_object, &[], &accuracy, &mut budget()).unwrap();
    let candidate_mesh = p::load_object(
        &c.frozen.candidate().objects()[0],
        &[],
        &accuracy,
        &mut budget(),
    )
    .unwrap();
    for (old, new) in original_mesh
        .triangles()
        .iter()
        .zip(candidate_mesh.triangles())
    {
        let old = old.map(|i| original_mesh.vertices()[i]);
        assert_eq!(
            new.map(|i| candidate_mesh.vertices()[i]),
            [old[0], old[2], old[1]]
        );
    }
    let sections = p::section_plan(&c.frozen, &accuracy, &mut budget()).unwrap();
    assert!(sections.layer_policy.is_some());
    assert_eq!(sections.objects.len(), 1);
    let q = p::Quantizer::new(&accuracy).unwrap();
    assert_eq!(q.mm(sections.slabs.last().unwrap().top), 8.);
    assert_eq!(sections.slabs.len(), 50);
    let policy = walls::WallPolicy {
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
        accuracy: accuracy.clone(),
    };
    let generated = walls::generate_walls(
        &c.frozen,
        &sections,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(
        generated.unresolved.is_empty(),
        "{:?}",
        generated.unresolved
    );
    let intent = generated
        .deposition
        .as_ref()
        .expect("complete actual FS05 native intent");
    assert_eq!(generated.layers.len(), sections.slabs.len());
    assert_eq!(intent.paths.len(), 50);
    assert!(
        intent
            .objects
            .iter()
            .all(|o| o.role == d::ObjectRole::FinishedModel)
    );
    assert!(
        intent
            .paths
            .values()
            .all(|p| p.points.first() == p.points.last() && p.points.len() >= 5)
    );
    let before = serde_json::to_vec(intent).unwrap();
    let ids: Vec<_> = intent.paths.keys().cloned().collect();
    let r = f::classify(
        intent,
        &ids,
        &accuracy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(r.pins.is_empty());
    assert_eq!(r.model_roots.len(), 50);
    assert_eq!(
        r.models
            .iter()
            .filter(|m| matches!(m.classification, f::FoundationClass::BedFounded))
            .count(),
        1
    );
    assert_eq!(
        r.models
            .iter()
            .filter(|m| matches!(m.classification, f::FoundationClass::SelfSupported { .. }))
            .count(),
        49
    );
    assert!(r.models.iter().all(|m| !matches!(
        m.classification,
        f::FoundationClass::Unsupported { .. }
            | f::FoundationClass::ContactFoundedPendingProcess { .. }
    )));
    assert!(
        r.models
            .iter()
            .filter_map(|m| {
                if let f::FoundationClass::SelfSupported { overlap } = &m.classification {
                    Some(overlap)
                } else {
                    None
                }
            })
            .flat_map(|p| &p.spans)
            .all(|s| s.minimum_width_fraction >= 0.5)
    );
    assert!(
        r.models
            .iter()
            .filter_map(|m| {
                if let f::FoundationClass::SelfSupported { overlap } = &m.classification {
                    Some(overlap)
                } else {
                    None
                }
            })
            .flat_map(|p| &p.spans)
            .any(|s| s.method == f::WidthProofMethod::SweptDiskDiameterBound)
    );
    assert_eq!(
        r.desired_volume_mm3,
        intent
            .paths
            .values()
            .map(|p| p.desired_volume_mm3)
            .sum::<f64>()
    );
    assert_eq!(serde_json::to_vec(intent).unwrap(), before);
    let mut order: Vec<_> = intent.paths.values().collect();
    order.sort_by(|a, b| {
        a.stratum
            .top_z_mm
            .total_cmp(&b.stratum.top_z_mm)
            .then(a.id.cmp(&b.id))
    });
    for pair in order.windows(2) {
        assert!(
            r.dependencies
                .iter()
                .any(|d| d.before == pair[0].id && d.after == pair[1].id)
        );
    }
    let mut policy = profile(
        &intent
            .manufacturing
            .single()
            .unwrap()
            .request()
            .declaration()
            .machine
            .profile
            .sha256,
    );
    policy.max_attempts = 1;
    policy.motion.minimum_layer_time_s = 2.;
    let machine = captured_machine();
    let (mut options, policy) = threedp_rs::lowering::resolve_schedule_process(
        intent,
        &r,
        &[],
        &[],
        &machine,
        &threedp_rs::lowering::ProcessOptions::default(),
        &policy,
        &d::Limits::default(),
    )
    .unwrap();
    let result = n::schedule(intent, &r, &policy, &d::Limits::default(), &mut budget()).unwrap();
    let best = result
        .best
        .expect("every actual retained layer must schedule completely");
    assert_eq!(best.schedule.events.len(), 50);
    assert_eq!(
        best.layers
            .iter()
            .filter(|t| t.minimum_time_required)
            .count(),
        49
    );
    assert!(!best.layers.last().unwrap().minimum_time_required);
    assert_eq!(best.layers.last().unwrap().wait_s, 0.);
    let final_deposition = best
        .events
        .iter()
        .rposition(|e| e.volumes.desired_mm3.is_some_and(|v| v > 0.))
        .unwrap();
    assert!(
        best.events[final_deposition + 1..]
            .iter()
            .all(|e| !matches!(e.timing, d::Timing::Dwell { .. })
                && !matches!(e.kind, d::EventKind::Extruder { .. }))
    );
    for event in &best.schedule.events {
        assert_eq!(event.spans[0].start, intent.paths[&event.id].points[0]);
    }
    assert!(
        best.layers
            .iter()
            .filter(|t| t.minimum_time_required)
            .all(|t| t.modeled_lower_bound_s + t.wait_s >= 2.)
    );
    assert!(
        best.clearance
            .iter()
            .all(|t| t.witnesses.len() == 4 && t.witnesses.iter().all(|w| w.clear))
    );
    c.retain("actual-native-schedule.json", &best);
    // Independently check the streamed construction hash on the ACTUAL newly
    // generated full50 product, before lowering. Scope the oracle clone so it
    // dies before the unchanged lowering gate; no budget/assertion is enlarged.
    {
        let mut unhashed = best.clone();
        unhashed.sha256.clear();
        assert_eq!(best.sha256, m::canonical_hash(&unhashed).unwrap());
    }
    options.native_schedule = Some(Box::new(best.clone()));
    let execution =
        threedp_rs::lowering::prepare(&best.schedule, &machine, &options, &d::Limits::default())
            .unwrap();
    let native: Vec<_> = execution
        .events
        .iter()
        .filter(|e| e.id.starts_with("fs07-"))
        .collect();
    assert_eq!(native.len(), best.events.len());
    for (emitted, expected) in native.iter().zip(&best.events) {
        assert_eq!(emitted.id, expected.id);
        assert_eq!(emitted.feed_mm_s, expected.feed_mm_s);
        assert_eq!(
            emitted
                .spans
                .iter()
                .map(|s| (s.start, s.end))
                .collect::<Vec<_>>(),
            expected
                .spans
                .iter()
                .map(|s| (s.start, s.end))
                .collect::<Vec<_>>()
        );
    }
    let output = threedp_rs::lowering::emit(&execution, &d::Limits::default()).unwrap();
    c.retain_lowering(&execution, &output);
    assert!(output.gcode.contains("M400"));
    let audit = threedp_rs::lowering::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &d::Limits::default(),
    )
    .unwrap();
    assert!(audit.nominal_geometry_verified);
    assert!(
        audit.native_process["operating_conformance"]["clearance"]["checked_emitted_motions"]
            .as_u64()
            .unwrap()
            > 200
    );
    assert!(
        !audit.complete,
        "controlled envelope and unresolved startup/end never authorize a physical print"
    );
    assert_eq!(serde_json::to_vec(intent).unwrap(), before);
}

#[test]
fn small_islands_retraction_threshold_cooling_bounds_and_protected_routes_are_concrete() {
    let c = fixture(0.24);
    let intent = plan(&c, paths(false));
    let foundation = classify(&intent);
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.max_attempts = 1;
    policy.motion.minimum_layer_time_s = 0.;
    policy.motion.retraction.on_layer_change = false;
    policy.motion.retraction.minimum_xy_travel_mm = 2000.;
    let without = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
    .best
    .unwrap();
    assert!(
        !without
            .events
            .iter()
            .any(|e| matches!(e.kind, d::EventKind::Extruder { .. }))
    );
    policy.motion.minimum_layer_time_s = 3.;
    policy.motion.retraction.minimum_xy_travel_mm = 1.;
    // Required protected top surface forces a checked detour/lift; a long
    // direct XY crossing cannot be blessed solely by its endpoint clearance.
    policy
        .protected_surfaces
        .push(obstacle("visible-top", [130., 45., 0.], [145., 70., 10.]));
    let with = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
    .best
    .unwrap();
    let retract = with
        .events
        .iter()
        .filter(|e| matches!(e.kind,d::EventKind::Extruder {filament_delta_mm:Some(v),..} if v<0.))
        .count();
    let recover = with
        .events
        .iter()
        .filter(|e| matches!(e.kind,d::EventKind::Extruder {filament_delta_mm:Some(v),..} if v>0.))
        .count();
    assert!(retract > 0);
    assert_eq!(
        retract, recover,
        "final layer has no additional cooling hold"
    );
    let mut held = 0.;
    let mut waits = 0;
    for event in &with.events {
        if let d::EventKind::Extruder {
            filament_delta_mm: Some(delta),
            ..
        } = event.kind
        {
            held -= delta;
        }
        assert!(held >= 0.);
        if matches!(event.timing, d::Timing::Dwell { .. }) {
            assert!(held > 0.);
            waits += 1;
        }
        if event.volumes.desired_mm3.is_some_and(|v| v > 0.) {
            assert_eq!(held, 0.);
        }
    }
    assert!(waits > 0);
    assert!(
        with.layers
            .iter()
            .filter(|t| t.minimum_time_required)
            .all(|t| t.modeled_lower_bound_s + t.wait_s >= 3.)
    );
    assert_ne!(with.sha256, without.sha256);
    for motion in &with.events {
        for span in &motion.spans {
            let length = (0..3)
                .map(|k| (span.end.0[k] - span.start.0[k]).powi(2))
                .sum::<f64>()
                .sqrt();
            for k in 0..3 {
                assert!(
                    motion.feed_mm_s.unwrap() * (span.end.0[k] - span.start.0[k]).abs() / length
                        <= policy.motion.max_axis_feed_mm_s[k]
                );
            }
        }
    }
    assert!(
        with.clearance
            .iter()
            .flat_map(|m| &m.witnesses)
            .all(|w| w.clear)
    );
    let mut impossible = policy.clone();
    impossible.envelope.static_obstacles.push(obstacle(
        "whole-workspace",
        [0., 0., 0.],
        [200., 200., 100.],
    ));
    let result = n::schedule(
        &intent,
        &foundation,
        &impossible,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(result.best.is_none());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|s| s.contains("no_feasible_path"))
    );
}
#[test]
fn actual_layer_at_nearest_duration_boundary_uses_shared_conservative_cooling_bound() {
    use threedp_rs::{lowering as l, sim_engine::process};
    let c = fixture(0.24);
    let intent = plan(&c, paths(false));
    let original = serde_json::to_vec(&intent).unwrap();
    let foundation = classify(&intent);
    let limits = d::Limits::default();
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.max_attempts = 1;
    assert_eq!(policy.motion.minimum_layer_time_s, 0.);
    assert_eq!(policy.motion.duration_uncertainty_fraction, 0.1);
    let baseline = n::schedule(&intent, &foundation, &policy, &limits, &mut budget())
        .unwrap()
        .best
        .unwrap();
    let motion = process::MotionMachine {
        square_corner_velocity_mm_s: policy.motion.square_corner_velocity_mm_s,
        default_accel_mm_s2: policy.motion.acceleration_mm_s2,
        max_accel_mm_s2: Some(policy.motion.acceleration_mm_s2),
        max_velocity_mm_s: None,
        minimum_cruise_ratio: policy.motion.minimum_cruise_ratio,
        macro_seconds: Default::default(),
    };
    let baseline_timing =
        n::time_native_layers(&baseline, &motion, &limits, &mut budget()).unwrap();
    assert!(baseline_timing.complete && baseline_timing.partition_complete);
    let first = &baseline.layers[0];
    assert!(first.minimum_time_required);
    assert_eq!(first.wait_s, 0.);
    // The old admission accepted this exact binary64 threshold without park
    // or dwell. The independent, actual FS09 projector already disproves it:
    // its outward bound is strictly shorter, with no tolerance involved.
    let nearest = first.nominal_motion_s * (1. - policy.motion.duration_uncertainty_fraction);
    assert!(baseline_timing.layers[0].modeled_lower_bound_s.unwrap() < nearest);
    assert_eq!(
        first.modeled_lower_bound_s,
        baseline_timing.layers[0].modeled_lower_bound_s.unwrap()
    );
    policy.motion.minimum_layer_time_s = nearest;
    let corrected = n::schedule(&intent, &foundation, &policy, &limits, &mut budget())
        .unwrap()
        .best
        .unwrap();
    let corrected_timing =
        n::time_native_layers(&corrected, &motion, &limits, &mut budget()).unwrap();
    c.retain("actual-cooling-bound-schedule.json", &corrected);
    c.retain("actual-cooling-bound-timing.json", &corrected_timing);
    assert!(corrected_timing.complete && corrected_timing.partition_complete);
    assert_eq!(corrected.schedule.events.len(), intent.paths.len());
    assert_eq!(corrected.candidate_sha256, c.frozen.candidate_sha256());
    for (planned, measured) in corrected.layers.iter().zip(&corrected_timing.layers) {
        assert_eq!(planned.wait_s, measured.known_dwell_s);
        assert!((planned.nominal_motion_s - measured.known_motion_s).abs() < 1e-9);
        if planned.minimum_time_required {
            assert!(measured.modeled_lower_bound_s.unwrap() >= nearest);
        }
    }
    // The first layer must now reach the actually checked park; changing a
    // retained bound alone cannot repair this old false cooling admission.
    assert!(corrected.events.iter().any(|event| {
        event.layer == 1
            && event.volumes.desired_mm3 == Some(0.)
            && event
                .spans
                .iter()
                .any(|span| span.end == policy.cooling_park)
    }));
    assert!(
        corrected
            .clearance
            .iter()
            .all(|m| m.witnesses.iter().all(|w| w.clear))
    );
    assert!(!corrected.layers.last().unwrap().minimum_time_required);
    assert_eq!(corrected.layers.last().unwrap().wait_s, 0.);
    assert!(
        corrected
            .unresolved
            .iter()
            .any(|reason| { reason.starts_with("deposited_geometry_uncertainty_unqualified:") })
    );
    let options = l::ProcessOptions {
        native_schedule: Some(Box::new(corrected.clone())),
        ..Default::default()
    };
    let execution =
        l::prepare(&corrected.schedule, &captured_machine(), &options, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    c.retain_lowering(&execution, &output);
    let audit = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &limits,
    )
    .unwrap();
    let clearance = &audit.native_process["operating_conformance"]["clearance"];
    let emitted_layers = clearance["layers"].as_array().unwrap();
    assert_eq!(emitted_layers.len(), corrected.layers.len());
    for layer in emitted_layers {
        if layer["minimum_time_required"] == true {
            assert!(layer["modeled_lower_bound_s"].as_f64().unwrap() >= nearest);
        }
    }
    assert!(audit.nominal_geometry_verified);
    assert!(
        !audit.complete,
        "Nominal cooling is not physical qualification"
    );
    assert_eq!(serde_json::to_vec(&intent).unwrap(), original);
}

#[test]
fn large_coordinate_entry_exit_and_all_axes_use_an_independent_exact_binary_oracle() {
    // Inputs in this case are exact multiples of 2^-56. Scaling by 2^80
    // preserves them within i128 (<2^100). No scheduler arithmetic is used.
    fn exact(x: f64) -> i128 {
        (x * 2_f64.powi(80)) as i128
    }
    let start = 999998.9;
    let radius = 0.1;
    let face = 999999.;
    assert!(exact(start) + exact(radius) > exact(face));
    for k in 0..3 {
        let mut min = [0.; 3];
        let mut max = [1.; 3];
        max[k] = radius;
        let local = bx(min, max);
        min[k] = face;
        max[k] = 1e6;
        let obstacle = bx(min, max);
        let mut a = [0.; 3];
        let mut z = [0.; 3];
        a[k] = start - 10.;
        z[k] = start;
        assert!(n::swept_box_intersects(&local, a, z, &obstacle));
        assert!(n::swept_box_intersects(&local, z, a, &obstacle));
        // Far-face mirror exercises subtraction of local MIN, not MAX.
        let mut min = [0.; 3];
        let mut max = [1.; 3];
        min[k] = -radius;
        max[k] = 0.;
        let local = bx(min, max);
        let mut min = [0.; 3];
        let mut max = [1.; 3];
        min[k] = -1e6;
        max[k] = -face;
        let obstacle = bx(min, max);
        a[k] = -start;
        z[k] = -start + 10.;
        assert!(n::swept_box_intersects(&local, a, z, &obstacle));
    }
    let head = bx([-0.1, -0.1, 0.], [0.1, 0.1, 1.]);
    let prior = bx([0., 0., 0.], [1., 1., 0.3]);
    assert!(!n::swept_box_intersects(
        &head,
        [0.5, 0.5, 0.3],
        [0.7, 0.5, 0.3],
        &prior
    ));
}
#[test]
fn material_uncertainty_and_outward_cell_quotients_are_not_silently_ignored() {
    let mut policy = profile(&"a".repeat(64));
    policy.envelope.nozzle_reach = bx([0., 0., 0.], [1e6, 1e6, 1e6]);
    policy.envelope.raster_cell_mm = 0.1;
    let prior = obstacle("cell-edge", [999999., 10., 0.], [999999.125, 11., 1.]);
    let c = checked(
        &policy.envelope,
        &[prior],
        [999998.9, 10.5, 0.3],
        [999998.9, 10.6, 0.3],
    );
    assert!(!c.iter().find(|c| c.component == "nozzle").unwrap().clear);
    let prior = obstacle("nominal-top", [10., 10., 0.], [11., 11., 0.3]);
    policy.envelope.raster_cell_mm = 2.;
    let c = checked(
        &policy.envelope,
        std::slice::from_ref(&prior),
        [10.5, 10.5, 0.3],
        [10.7, 10.5, 0.3],
    );
    assert!(c.iter().all(|c| c.clear));
    let mut uncertain = prior;
    uncertain.uncertainty_mm[2] = 0.01;
    let c = checked(
        &policy.envelope,
        &[uncertain],
        [10.5, 10.5, 0.3],
        [10.7, 10.5, 0.3],
    );
    assert!(c.iter().any(|c| !c.clear));
    assert!(
        c.iter()
            .all(|c| matches!(c.qualification, n::Qualification::Controlled { .. }))
    );
}

#[test]
fn final_rounded_route_is_rechecked_and_submicron_penetration_is_not_excused_by_formatter_tolerance()
 {
    use threedp_rs::lowering as l;
    let c = fixture(0.24);
    let intent = plan(&c, paths(false));
    let foundation = classify(&intent);
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.max_attempts = 1;
    policy.envelope.components[0].local_bounds = bx([-0.5, -0.5, 0.], [0.5, 0.5, 2.]);
    policy.envelope.static_obstacles.push(obstacle(
        "submicron-stop",
        [114.1000002, 103.9, 0.],
        [114.100001, 104.1, 0.4],
    ));
    let best = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
    .best
    .unwrap();
    let machine = l::MachineProfile::captured_q2(
        &root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap();
    let options = l::ProcessOptions {
        native_schedule: Some(Box::new(best.clone())),
        ..Default::default()
    };
    let execution = l::prepare(&best.schedule, &machine, &options, &d::Limits::default()).unwrap();
    let output = l::emit(&execution, &d::Limits::default()).unwrap();
    c.retain_lowering(&execution, &output);
    let accepted = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &d::Limits::default(),
    )
    .unwrap();
    assert!(accepted.nominal_geometry_verified);
    let command = output
        .sidecar
        .commands
        .iter()
        .find(|c| c.origin.phase == l::Phase::Deposition)
        .unwrap();
    let mut lines = output.gcode.lines().map(String::from).collect::<Vec<_>>();
    assert!(lines[command.line - 1].contains("X113.600000 "));
    lines[command.line - 1] = lines[command.line - 1].replace("X113.600000 ", "X113.6000003 ");
    let changed = lines.join("\n") + "\n";
    let mut sidecar = output.sidecar.clone();
    sidecar.gcode_sha256 = evidence::digest_bytes(changed.as_bytes());
    sidecar.sha256 = sidecar.content_hash().unwrap();
    let error = l::audit(
        &execution,
        changed.as_bytes(),
        &sidecar,
        &d::Limits::default(),
    )
    .unwrap_err();
    assert_eq!(
        error.code, "emitted_clearance_collision",
        "actual final XYZ within the old formatting tolerance still penetrates: {error}"
    );
}

#[test]
fn native_retraction_cannot_exceed_captured_extruder_limits_without_an_operating_policy() {
    use threedp_rs::lowering as l;
    let c = fixture(0.24);
    let intent = plan(&c, paths(false));
    let foundation = classify(&intent);
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.max_attempts = 1;
    let machine = l::MachineProfile::captured_q2(
        &root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap();
    let captured = |key: &str| {
        machine.capture["config"]["extruder"][key]
            .as_str()
            .unwrap()
            .parse::<f64>()
            .unwrap()
    };
    // Establish the complete source-bound pin route and actual lowered pair first.
    let schedule = |profile: &n::ScheduleProfile| {
        n::schedule(
            &intent,
            &foundation,
            profile,
            &d::Limits::default(),
            &mut budget(),
        )
        .unwrap()
        .best
        .expect("complete controlled pin schedule")
    };
    let lower = |best: n::NativeSchedule| {
        let options = l::ProcessOptions {
            native_schedule: Some(Box::new(best.clone())),
            ..Default::default()
        };
        assert!(options.operating_policy.is_none());
        l::prepare(&best.schedule, &machine, &options, &d::Limits::default())
    };
    let positive = lower(schedule(&policy)).unwrap();
    assert!(positive.events.iter().any(
        |e| matches!(e.kind, d::EventKind::Extruder { filament_delta_mm: Some(v), .. } if v < 0.)
    ));
    for field in 0..3 {
        let mut excessive = policy.clone();
        match field {
            0 => excessive.motion.retraction.length_mm = captured("max_extrude_only_distance") + 1.,
            1 => {
                excessive.motion.retraction.retract_feed_mm_s =
                    captured("max_extrude_only_velocity") + 1.
            }
            _ => {
                excessive.motion.retraction.recover_feed_mm_s =
                    captured("max_extrude_only_velocity") + 1.
            }
        }
        assert_eq!(
            lower(schedule(&excessive)).unwrap_err().code,
            "native_extruder_limit"
        );
    }
}

#[test]
fn source_bound_startup_prime_is_retained_without_inventing_a_bead_width() {
    use threedp_rs::lowering as l;
    let machine = captured_machine();
    let startup = n::startup_occupancy(&machine, &d::Limits::default()).unwrap();
    assert_eq!(startup.machine_snapshot_sha256, machine.snapshot_sha256);
    assert_eq!(startup.reference_sha256, machine.reference_sha256);
    assert_eq!(startup.positive_events.len(), 12);
    assert!(
        startup
            .positive_events
            .iter()
            .all(|e| e.volumes.commanded_mm3.is_some_and(|v| v > 0.))
    );
    assert!(
        startup.obstacles.is_empty(),
        "retained prime has E but no declared bead dimensions"
    );
    assert_eq!(
        startup
            .unresolved
            .iter()
            .filter(|r| r.starts_with("startup_occupied_geometry_unknown:"))
            .count(),
        12
    );
    let c = fixture(0.24);
    let intent = plan(&c, paths(false));
    let foundation = classify(&intent);
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.max_attempts = 1;
    let encoded = serde_json::to_string(&policy).unwrap();
    assert!(!encoded.contains("reference_gcode"));
    assert!(
        encoded.len() < machine.reference_gcode.len(),
        "startup binding must retain only derived prefix evidence"
    );
    let best = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
    .best
    .unwrap();
    assert!(
        best.unresolved
            .iter()
            .any(|r| r.starts_with("startup_occupied_geometry_unknown:"))
    );
    assert_eq!(best.scope_disclosures.len(), 2);
    assert!(
        best.unresolved
            .iter()
            .any(|reason| reason.starts_with("deposited_geometry_uncertainty_unqualified:")),
        "nominal material scope cannot qualify a caller-declared zero allowance"
    );
    assert!(matches!(
        best.scope_disclosures[0],
        n::ScopeDisclosure::NominalMotionAndCooling { .. }
    ));
    assert!(
        best.unresolved.iter().any(|r| r.contains("no measured Q2")),
        "physical qualification remains a hard unresolved fact"
    );
    let options = l::ProcessOptions {
        native_schedule: Some(Box::new(best.clone())),
        ..Default::default()
    };
    let execution = l::prepare(&best.schedule, &machine, &options, &d::Limits::default()).unwrap();
    let output = l::emit(&execution, &d::Limits::default()).unwrap();
    c.retain_lowering(&execution, &output);
    let audit = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &d::Limits::default(),
    )
    .unwrap();
    let occupied = &audit.native_process["operating_conformance"]["clearance"]["startup_occupancy"];
    assert_eq!(occupied["positive_events"].as_array().unwrap().len(), 12);
    assert!(!audit.complete);
    policy.startup_occupancy = None;
    let missing = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
    .best
    .unwrap();
    let options = l::ProcessOptions {
        native_schedule: Some(Box::new(missing.clone())),
        ..Default::default()
    };
    assert_eq!(
        l::prepare(&missing.schedule, &machine, &options, &d::Limits::default())
            .unwrap_err()
            .code,
        "native_startup_binding"
    );
    policy.startup_occupancy = Some(startup.clone());
    policy
        .startup_occupancy
        .as_mut()
        .unwrap()
        .machine_snapshot_sha256
        .replace_range(
            0..1,
            if startup.machine_snapshot_sha256.starts_with('f') {
                "0"
            } else {
                "f"
            },
        );
    let wrong_source = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
    .best
    .unwrap();
    let options = l::ProcessOptions {
        native_schedule: Some(Box::new(wrong_source.clone())),
        ..Default::default()
    };
    assert_eq!(
        l::prepare(
            &wrong_source.schedule,
            &machine,
            &options,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "native_startup_binding",
        "lowering must rederive source identity, not trust internally consistent events"
    );
    let mut forged = machine;
    forged.reference_gcode = forged
        .reference_gcode
        .replace("G0 X128 E8 F740.474", "G0 X128 E0 F740.474");
    assert!(n::startup_occupancy(&forged, &d::Limits::default()).is_err());
}

#[test]
fn designed_tip_contact_with_declared_uncertainty_never_exempts_shroud_or_foreign_beads() {
    let c = fixture(0.24);
    // Preserve the complete source-bound support chain and required tip/model
    // coverage. Add an adjacent bed bead inside the same retained pin solid.
    // The nominal beads have a .01mm XY gap; their declared uncertainty reaches
    // the flat tip, requiring explicit bounded contact on vertical access.
    let mut all = paths(false);
    all[0].id = "a".into();
    all.push(path(
        "b",
        "designed_pins",
        113.2,
        113.6,
        104.61,
        0.2,
        0.2,
        0.4,
    ));
    let intent = plan(&c, all);
    let foundation = classify(&intent);
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.max_attempts = 1;
    policy.motion.minimum_layer_time_s = 3.;
    policy.envelope.clearance_margin_mm = 0.005;
    policy.envelope.deposited_uncertainty_mm = [0.01; 3];
    policy.envelope.components[0].uncertainty_mm = [0.01; 3];
    let run = |policy: &n::ScheduleProfile| {
        n::schedule(
            &intent,
            &foundation,
            policy,
            &d::Limits::default(),
            &mut budget(),
        )
        .unwrap()
    };
    assert!(run(&policy).best.is_none(), "no implicit contact waiver");
    policy.nozzle_tip_contact_component = Some("nozzle".into());
    policy.designed_tip_contact_max_z_mm = 0.04;
    let good = run(&policy)
        .best
        .expect("two adjacent planned beads with explicit designed tip contact");
    assert_eq!(good.schedule.events.len(), 38);
    assert!(
        good.unresolved
            .iter()
            .any(|reason| reason.starts_with("deposited_geometry_uncertainty_unqualified:")),
        "nonzero controlled allowance is algorithm evidence, not measured material provenance"
    );
    assert!(good.clearance.iter().any(|c| c.start.0[0] == c.end.0[0]
        && c.start.0[1] == c.end.0[1]
        && c.start.0[2] == 0.2
        && c.end.0[2] > 0.2));
    assert!(good.clearance.iter().any(|c| c.start.0[0] == c.end.0[0]
        && c.start.0[1] == c.end.0[1]
        && c.start.0[2] > 0.2
        && c.end.0[2] == 0.2));
    assert!(
        good.clearance
            .iter()
            .flat_map(|c| &c.witnesses)
            .any(|w| w.method == "bounded_designed_nozzle_tip_contact_current_stratum")
    );
    n::verify(&good, &d::Limits::default(), &mut budget()).unwrap();
    let mut insufficient = policy.clone();
    insufficient.designed_tip_contact_max_z_mm = 0.02;
    assert!(
        run(&insufficient).best.is_none(),
        "one bounded allowance cannot independently waive both faces"
    );
    let mut lifted = policy.clone();
    lifted.envelope.deposited_uncertainty_mm[2] = 0.1;
    assert!(
        run(&lifted).best.is_none(),
        "residual lifted material must collide with nozzle side"
    );
    let mut excessive_allowance = policy.clone();
    excessive_allowance.designed_tip_contact_max_z_mm = 0.21;
    assert_eq!(
        n::schedule(
            &intent,
            &foundation,
            &excessive_allowance,
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "invalid_designed_contact"
    );
    let mut low_shroud = policy.clone();
    low_shroud.envelope.components[2].local_bounds = bx([-4., -3., 0.], [4., 3., 8.]);
    assert!(
        run(&low_shroud).best.is_none(),
        "shroud must retain all uncertainty"
    );
    let mut penetrating_tip = policy.clone();
    penetrating_tip.envelope.components[0].local_bounds.min[2] = -0.001;
    assert!(
        run(&penetrating_tip).best.is_none(),
        "nominal penetration is never designed tangency"
    );
    let mut foreign = policy.clone();
    let mut other = obstacle("a/span/0", [112.3, 103.9, 0.], [112.5, 104.1, 0.2]);
    other.uncertainty_mm = [0.01; 3];
    foreign.envelope.initial_occupied.push(other);
    assert!(
        run(&foreign).best.is_none(),
        "obstacle ID cannot fabricate native same-object contact provenance"
    );
}

#[test]
fn emitted_diagonal_axis_cap_uses_actual_rounded_xyz_and_f() {
    use threedp_rs::lowering as l;
    let c = fixture(0.24);
    let mut all = paths(false);
    // Translate the COMPLETE pin/contact chain inside its retained solids.
    // Shifting only the bottom slab leaves the upper full pin footprint without
    // support at one edge. The common submicron shift preserves exact support,
    // selected contact geometry/gap, widths and desired volume, while every
    // source path remains off the emitter's six-decimal coordinate grid.
    for path in &mut all {
        for point in &mut path.points {
            point.0[0] += 0.00000049;
            point.0[1] += 0.00000049;
        }
    }
    let intent = plan(&c, all);
    let foundation = classify(&intent);
    assert!(
        foundation
            .pins
            .iter()
            .all(|pin| !matches!(pin.root, f::PinRoot::Unsupported { .. })),
        "complete translated pin footprints must remain rooted: {foundation:?}"
    );
    assert!(
        foundation
            .model_roots
            .iter()
            .all(|model| !matches!(model.root, f::ModelRoot::Unsupported { .. })),
        "translated contact must remain source-bound: {foundation:?}"
    );
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.max_attempts = 1;
    policy.motion.max_axis_feed_mm_s = [8., 11., 2.];
    let best = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
    .best
    .unwrap();
    let machine = captured_machine();
    let options = l::ProcessOptions {
        native_schedule: Some(Box::new(best.clone())),
        ..Default::default()
    };
    let execution = l::prepare(&best.schedule, &machine, &options, &d::Limits::default()).unwrap();
    let output = l::emit(&execution, &d::Limits::default()).unwrap();
    c.retain_lowering(&execution, &output);
    let audit = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &d::Limits::default(),
    )
    .unwrap();
    assert!(audit.nominal_geometry_verified);
    let reopened = d::import_reader(
        output.gcode.as_bytes(),
        &d::ImportOptions {
            filament_diameter_mm: BTreeMap::from([(0, machine.filament_diameter_mm())]),
            ..Default::default()
        },
    )
    .unwrap();
    let scheduled_ids: std::collections::BTreeSet<_> =
        best.events.iter().map(|event| event.id.as_str()).collect();
    let mut changed_coordinates = false;
    let mut diagonal = false;
    for command in output
        .sidecar
        .commands
        .iter()
        .filter(|command| scheduled_ids.contains(command.event_id.as_str()))
    {
        let actual = reopened
            .events
            .iter()
            .find(|event| event.source_line == Some(command.line))
            .unwrap();
        for span in &actual.spans {
            let delta: [f64; 3] = std::array::from_fn(|k| span.end.0[k] - span.start.0[k]);
            let length = delta.iter().map(|v| v * v).sum::<f64>().sqrt();
            diagonal |= delta.iter().filter(|v| **v != 0.).count() > 1;
            for k in 0..3 {
                assert!(
                    actual.feed_mm_s.unwrap() * delta[k].abs() / length
                        <= policy.motion.max_axis_feed_mm_s[k],
                    "actual emitted axis {k} exceeds its bound on line {}",
                    command.line
                );
            }
        }
        changed_coordinates |= actual
            .spans
            .iter()
            .zip(&command.event.spans)
            .any(|(actual, source)| actual.start != source.start || actual.end != source.end);
    }
    assert!(
        changed_coordinates && diagonal,
        "test must exercise actual formatter rounding and diagonal motion"
    );

    assert!(
        audit.native_process["operating_conformance"]["clearance"]["checked_emitted_motions"]
            .as_u64()
            .unwrap()
            >= 2
    );
}

#[test]
fn source_bound_layer_projection_preserves_cooling_and_excludes_actual_ending_effects() {
    use threedp_rs::{
        lowering as l,
        sim_engine::{direct, process},
    };
    let c = fixture(0.24);
    let intent = plan(&c, paths(false));
    let foundation = classify(&intent);
    let mut policy = profile(&c.frozen.request().declaration().machine.profile.sha256);
    policy.max_attempts = 1;
    policy.motion.minimum_layer_time_s = 3.;
    let best = n::schedule(
        &intent,
        &foundation,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
    .best
    .unwrap();
    let acceleration = policy
        .motion
        .max_axis_acceleration_mm_s2
        .iter()
        .copied()
        .fold(policy.motion.acceleration_mm_s2, f64::min);
    let motion = process::MotionMachine {
        square_corner_velocity_mm_s: policy.motion.square_corner_velocity_mm_s,
        default_accel_mm_s2: acceleration,
        max_accel_mm_s2: Some(acceleration),
        max_velocity_mm_s: None,
        minimum_cruise_ratio: policy.motion.minimum_cruise_ratio,
        macro_seconds: Default::default(),
    };
    let nominal =
        n::time_native_layers(&best, &motion, &d::Limits::default(), &mut budget()).unwrap();
    assert!(nominal.complete && nominal.partition_complete);
    assert_eq!(nominal.layers.len(), best.layers.len());
    assert!(nominal.layers.iter().any(|layer| layer.known_dwell_s > 0.));
    for layer in &nominal.layers {
        assert!(
            (layer.total_time_s.unwrap() - layer.scheduled_motion_s - layer.scheduled_wait_s).abs()
                < 1e-9
        );
        assert_eq!(layer.known_dwell_s, layer.scheduled_wait_s);
        if layer.minimum_time_required {
            assert!(layer.modeled_lower_bound_s.unwrap() >= layer.minimum_layer_time_s);
        }
    }
    assert!(!nominal.layers.last().unwrap().minimum_time_required);
    assert_eq!(nominal.layers.last().unwrap().known_dwell_s, 0.);
    assert!(
        nominal.partition_lower_s <= nominal.known_time_s
            && nominal.known_time_s <= nominal.partition_upper_s
    );
    assert!((nominal.known_time_s - best.nominal_duration_s).abs() < 1e-9);
    let machine = captured_machine();
    let options = l::ProcessOptions {
        native_schedule: Some(Box::new(best.clone())),
        ..Default::default()
    };
    let execution = l::prepare(&best.schedule, &machine, &options, &d::Limits::default()).unwrap();
    let output = l::emit(&execution, &d::Limits::default()).unwrap();
    c.retain_lowering(&execution, &output);
    // Marker insertion cannot change even the relative order of controls:
    // the width-change M400, held cooling retraction and G4 waits are part of
    // the immutable checked physical schedule, alongside every XYZ/F motion.
    let actual = execution
        .events
        .iter()
        .filter(|event| event.id.starts_with("fs07-"))
        .collect::<Vec<_>>();
    assert_eq!(actual.len(), best.events.len());
    for (actual, expected) in actual.iter().zip(&best.events) {
        assert_eq!(actual.id, expected.id);
        assert_eq!(actual.kind, expected.kind);
        assert_eq!(actual.timing, expected.timing);
        assert_eq!(actual.layer, expected.layer);
        assert_eq!(actual.feed_mm_s, expected.feed_mm_s);
        assert_eq!(
            actual
                .spans
                .iter()
                .map(|span| (span.start, span.end))
                .collect::<Vec<_>>(),
            expected
                .spans
                .iter()
                .map(|span| (span.start, span.end))
                .collect::<Vec<_>>()
        );
    }
    let deposition_index = |id: &str| {
        execution
            .origins
            .iter()
            .position(|origin| {
                origin.phase == l::Phase::Deposition
                    && origin.native_path.as_deref() == Some(id)
                    && origin.native_span == Some(0)
            })
            .unwrap()
    };
    let start_index = |id: &str| {
        execution
            .events
            .iter()
            .zip(&execution.origins)
            .position(|(event, origin)| {
                origin.phase == l::Phase::ObjectBoundary
                    && origin.native_path.as_deref() == Some(id)
                    && event
                        .raw_command
                        .as_ref()
                        .is_some_and(|raw| raw.starts_with("EXCLUDE_OBJECT_START "))
            })
            .unwrap()
    };
    // First and ordinary later layers still include their final incoming
    // travel/recovery suffix. The later layer follows an actual cooling dwell.
    for id in ["pin-00", "pin-01"] {
        let start = start_index(id);
        let deposition = deposition_index(id);
        assert!(start + 1 < deposition);
        assert!(
            execution.origins[start + 1..deposition]
                .iter()
                .all(|origin| { matches!(origin.phase, l::Phase::Travel | l::Phase::Recover) })
        );
        assert!(
            execution.origins[start + 1..deposition]
                .iter()
                .any(|origin| origin.phase == l::Phase::Travel)
        );
    }
    // This real source-bound width transition needs M400 after recovery.
    // START belongs AFTER that stop, immediately before deposition; moving
    // the stop before travel would silently change the checked chronology.
    assert!(
        intent.paths["pin-35"].bead.width_mm - intent.paths["bottom"].bead.width_mm
            > policy.motion.max_width_change_without_stop_mm
    );
    let bottom = deposition_index("bottom");
    assert_eq!(start_index("bottom"), bottom - 1);
    assert_eq!(
        execution.events[bottom - 2].raw_command.as_deref(),
        Some("M400")
    );
    assert!(matches!(
        execution.events[bottom - 2].timing,
        d::Timing::Barrier { .. }
    ));
    assert_eq!(execution.origins[bottom - 3].phase, l::Phase::Recover);
    let direct = direct::prepare_execution(&execution, &direct::DirectOptions::default()).unwrap();
    let emitted =
        direct::prepare_emitted(&execution, &output, &direct::DirectOptions::default()).unwrap();
    let d = n::time_execution_layers(&execution, &direct, &motion, &mut budget()).unwrap();
    let e = n::time_execution_layers(&execution, &emitted, &motion, &mut budget()).unwrap();
    for report in [&d, &e] {
        assert!(report.partition_complete);
        assert!(
            !report.complete,
            "actual unresolved machine chronology cannot become a complete layer-time claim"
        );
        assert!(
            report
                .layers
                .iter()
                .all(|layer| layer.total_time_s.is_none() && layer.modeled_lower_bound_s.is_none())
        );
        assert!(!report.unresolved.is_empty() || !report.issues.is_empty());
        assert!(
            report.ending_known_s > 0.,
            "retained actual ending effects must exercise the exclusion"
        );
        assert!(
            report.partition_lower_s <= report.known_time_s
                && report.known_time_s <= report.partition_upper_s
        );
        assert_eq!(report.unattributed_known_s, 0.);
        for layer in &report.layers {
            for (id, hash) in &layer.source_events {
                let index = execution
                    .events
                    .iter()
                    .position(|event| event.id == *id)
                    .unwrap();
                assert!(!matches!(
                    execution.origins[index].phase,
                    l::Phase::Startup | l::Phase::Reset | l::Phase::Ending
                ));
                assert_eq!(m::canonical_hash(&execution.events[index]).unwrap(), *hash);
            }
        }
        let summed = report
            .layers
            .iter()
            .map(|layer| layer.known_motion_s + layer.known_dwell_s)
            .sum::<f64>()
            + report.startup_known_s
            + report.reset_known_s
            + report.ending_known_s
            + report.layer_zero_known_s;
        assert!((summed - report.known_time_s).abs() < 1e-9);
    }
    for (a, b) in d.layers.iter().zip(&e.layers) {
        assert_eq!(a.layer, b.layer);
        assert_eq!(a.source_events, b.source_events);
        assert!((a.known_motion_s - b.known_motion_s).abs() < 1e-9);
        assert_eq!(a.known_dwell_s, b.known_dwell_s);
    }
    // Actual captured ending effects are never credited to the final deposited
    // layer. Their existing source phase is hash-bound independently of layer.
    assert!(
        (d.layers.last().unwrap().known_motion_s - nominal.layers.last().unwrap().known_motion_s)
            .abs()
            < 1e-9
    );
    let ending_id = &d
        .non_body_source_events
        .iter()
        .find(|(_, _, phase)| *phase == l::Phase::Ending)
        .unwrap()
        .0;
    let ending_index = execution
        .events
        .iter()
        .position(|event| event.id == *ending_id)
        .unwrap();
    let mut stale_phase = execution.clone();
    stale_phase.origins[ending_index].phase = l::Phase::Layer;
    assert_eq!(
        n::time_execution_layers(&stale_phase, &direct, &motion, &mut budget())
            .unwrap_err()
            .code,
        "layer_timing_source"
    );
    let mut stale_event = execution.clone();
    let event_index = execution
        .events
        .iter()
        .position(|event| event.id == d.layers[0].source_events[0].0)
        .unwrap();
    stale_event.events[event_index].layer += 100;
    assert_eq!(
        n::time_execution_layers(&stale_event, &direct, &motion, &mut budget())
            .unwrap_err()
            .code,
        "layer_timing_source"
    );
    let mut different = policy.clone();
    different.motion.deposition_feed_mm_s *= 0.9;
    let other = n::schedule(
        &intent,
        &foundation,
        &different,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
    .best
    .unwrap();
    let mut stale_schedule = execution.clone();
    stale_schedule.options.native_schedule = Some(Box::new(other));
    assert_eq!(
        n::time_execution_layers(&stale_schedule, &direct, &motion, &mut budget())
            .unwrap_err()
            .code,
        "layer_timing_source"
    );
}

#[test]
fn same_z_auxiliary_to_pin_width_stop_keeps_exact_route_and_source_provenance() {
    use threedp_rs::{fill, lowering as l};
    let mut c = fixture(0.24);
    // This new section-generating case needs the COMPLETE retained source:
    // model top 8.04 = .20 + 49*.16. The base path-only fixture inherited
    // count=10 from the unrelated 2 mm example, covering only 1.64 mm under
    // the captured profile. Keep every source byte, bead and resource bound.
    let original = c.frozen.request().declaration().clone();
    assert_eq!(original.slabs.count, 10);
    let mut complete = original.clone();
    complete.slabs.count = 50;
    c.frozen = m::freeze(&c.dir, complete).unwrap();
    let mut unchanged = c.frozen.request().declaration().clone();
    unchanged.slabs.count = original.slabs.count;
    assert_eq!(
        unchanged, original,
        "Only this case's source-layer count may change"
    );
    c.retain("actual-frozen-source.json", &c.frozen);
    {
        let accuracy = p::AccuracyPolicy::default();
        let sections = p::section_plan(&c.frozen, &accuracy, &mut budget()).unwrap();
        let q = p::Quantizer::new(&accuracy).unwrap();
        assert_eq!(sections.slabs.len(), 50);
        assert_eq!(sections.slabs.first().unwrap().bottom, q.tick(0.).unwrap());
        assert_eq!(sections.slabs.last().unwrap().top, q.tick(8.04).unwrap());
        let resolved = sections.layer_policy.as_ref().unwrap();
        assert_eq!(resolved.first_height_mm, 0.2);
        assert_eq!(resolved.regular_height_mm, 0.16);
        for (object_id, source_top) in [("model", 8.04), ("designed_pins", 5.8)] {
            let extent = sections
                .source_extents
                .iter()
                .find(|extent| extent.object_id == object_id)
                .unwrap();
            assert_eq!(extent.top_mm, source_top);
            let object = original
                .objects
                .iter()
                .find(|object| object.id == object_id)
                .unwrap();
            assert_eq!(extent.source_sha256, object.geometry.artifact.sha256);
        }
    }
    let limits = d::Limits::default();
    let consumers = plan(&c, paths(false));
    // A real separately generated .42 mm skirt precedes the actual .8 mm pin
    // on the same first slab. Its replay-admitted auxiliary identity and all
    // 36 actual pin strata remain separate from the retained model contact.
    let generated = fill::generate_auxiliary(
        &c.frozen,
        &consumers,
        &fill::AuxiliaryPolicy {
            kind: fill::AuxiliaryKind::Skirt,
            source_object_ids: vec!["designed_pins".into()],
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            separation_mm: 2.,
            loops: 1,
            spacing_mm: 0.42,
            bed_clearance_mm: 0.2,
            arc_tolerance_mm: 0.001,
            tool: 0,
            accuracy: p::AccuracyPolicy::default(),
        },
        &limits,
        &mut budget(),
    )
    .unwrap();
    let intent =
        d::DepositionPlan::new_with_auxiliary(&consumers, &generated, &limits, &mut budget())
            .unwrap();
    let foundation = classify(&intent);
    let mut settings = profile(&c.frozen.request().declaration().machine.profile.sha256);
    settings.max_attempts = 1;
    settings.nozzle_tip_contact_component = Some("nozzle".into());
    let best = n::schedule(&intent, &foundation, &settings, &limits, &mut budget())
        .unwrap()
        .best
        .unwrap();
    c.retain("actual-native-schedule.json", &best);
    let incoming = best
        .schedule
        .events
        .iter()
        .position(|event| event.id == "pin-00")
        .unwrap();
    assert!(incoming > 0);
    let previous = &best.schedule.events[incoming - 1];
    let next = &best.schedule.events[incoming];
    assert_eq!(previous.extrusion_role, d::ExtrusionRole::Auxiliary);
    assert_ne!(previous.object_id, next.object_id);
    assert_eq!(
        previous.stratum.as_ref().unwrap().top_z_mm,
        next.stratum.as_ref().unwrap().top_z_mm
    );
    assert!(
        (intent.paths[&previous.id].bead.width_mm - intent.paths[&next.id].bead.width_mm).abs()
            > best.profile.motion.max_width_change_without_stop_mm
    );
    let options = l::ProcessOptions {
        native_schedule: Some(Box::new(best.clone())),
        ..Default::default()
    };
    let execution = l::prepare(&best.schedule, &captured_machine(), &options, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    c.retain_lowering(&execution, &output);
    let outgoing = execution
        .origins
        .iter()
        .rposition(|origin| {
            origin.phase == l::Phase::Deposition
                && origin.native_path.as_deref() == Some(previous.id.as_str())
        })
        .unwrap();
    let incoming = execution
        .origins
        .iter()
        .position(|origin| {
            origin.phase == l::Phase::Deposition && origin.native_path.as_deref() == Some("pin-00")
        })
        .unwrap();
    assert_eq!(
        execution.origins[outgoing + 1].phase,
        l::Phase::ObjectBoundary
    );
    assert_eq!(
        execution.origins[outgoing + 2].phase,
        l::Phase::ObjectBoundary
    );
    assert!(
        execution.events[outgoing + 1]
            .raw_command
            .as_deref()
            .unwrap()
            .starts_with("EXCLUDE_OBJECT_END ")
    );
    assert!(
        execution.events[outgoing + 2]
            .raw_command
            .as_deref()
            .unwrap()
            .starts_with("EXCLUDE_OBJECT_START ")
    );
    assert_eq!(
        execution.origins[outgoing + 2].native_path.as_deref(),
        Some("pin-00")
    );
    assert!(
        execution.origins[outgoing + 3..incoming - 1]
            .iter()
            .all(|origin| {
                matches!(
                    origin.phase,
                    l::Phase::Travel | l::Phase::Retract | l::Phase::Recover
                )
            })
    );
    assert!(
        execution.origins[outgoing + 3..incoming - 1]
            .iter()
            .any(|origin| origin.phase == l::Phase::Travel)
    );
    assert_eq!(
        execution.events[incoming - 1].raw_command.as_deref(),
        Some("M400")
    );
    assert!(matches!(
        execution.events[incoming - 1].timing,
        d::Timing::Barrier {
            duration_s: Some(0.),
            ..
        }
    ));
    let actual = execution
        .events
        .iter()
        .filter(|event| event.id.starts_with("fs07-"))
        .collect::<Vec<_>>();
    assert_eq!(actual.len(), best.events.len());
    for (actual, expected) in actual.iter().zip(&best.events) {
        assert_eq!(actual.id, expected.id);
        assert_eq!(actual.kind, expected.kind);
        assert_eq!(actual.feed_mm_s, expected.feed_mm_s);
        assert_eq!(actual.timing, expected.timing);
        assert_eq!(
            actual
                .spans
                .iter()
                .map(|span| (span.start, span.end))
                .collect::<Vec<_>>(),
            expected
                .spans
                .iter()
                .map(|span| (span.start, span.end))
                .collect::<Vec<_>>()
        );
    }
    let report = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &limits,
    )
    .unwrap();
    assert!(report.nominal_geometry_verified);
    assert!(
        !report.complete,
        "object attribution cannot qualify unknown machine execution"
    );
    assert!(
        report
            .unresolved
            .iter()
            .any(|reason| reason.contains("object_exclusion_execution"))
    );
    assert!(
        report
            .unresolved
            .iter()
            .any(|reason| reason.contains("startup_occupied_geometry_unknown"))
    );
    // Public refusal of an actual modified capture is intentionally earlier
    // than object-range checking. The private unit test also invokes derivation
    // directly, proving the M400 override guard itself instead of this hash gate.
    let mut overridden = execution.clone();
    assert!(
        overridden.machine.capture["config"]
            .get("gcode_macro M400")
            .is_none()
    );
    overridden.machine.capture["config"]["gcode_macro M400"] = json!({
        "rename_existing": "M400_BASE",
        "gcode": "G1 X15 F600\nM400_BASE"
    });
    overridden.sha256 = overridden.content_hash().unwrap();
    assert_eq!(
        l::audit(
            &overridden,
            output.gcode.as_bytes(),
            &output.sidecar,
            &limits
        )
        .unwrap_err()
        .code,
        "machine_mismatch"
    );
    drop(overridden);

    // Independently generate a real schedule whose .38 width change is below
    // its declared threshold, rather than merely omitting a proof by hand.
    let mut below_policy = settings.clone();
    below_policy.motion.max_width_change_without_stop_mm = 1.;
    let below = n::schedule(&intent, &foundation, &below_policy, &limits, &mut budget())
        .unwrap()
        .best
        .unwrap();
    let native_incoming = below
        .origins
        .iter()
        .position(|origin| origin.path_id == "pin-00" && origin.span_index == Some(0))
        .unwrap();
    assert_ne!(
        below.events[native_incoming - 1].raw_command.as_deref(),
        Some("M400")
    );
    let below_options = l::ProcessOptions {
        native_schedule: Some(Box::new(below.clone())),
        ..Default::default()
    };
    let mut planted = l::prepare(
        &below.schedule,
        &captured_machine(),
        &below_options,
        &limits,
    )
    .unwrap();
    let actual_incoming = planted
        .origins
        .iter()
        .position(|origin| {
            origin.phase == l::Phase::Deposition && origin.native_path.as_deref() == Some("pin-00")
        })
        .unwrap();
    assert_eq!(
        planted.origins[actual_incoming - 1].phase,
        l::Phase::Recover
    );
    let mut unneeded_stop = execution.events[incoming - 1].clone();
    unneeded_stop.id = "fs07-planted-unneeded-width-stop".into();
    let bound = planted.options.native_schedule.as_mut().unwrap();
    bound.events.insert(native_incoming, unneeded_stop.clone());
    bound.origins.insert(
        native_incoming,
        n::EventOrigin {
            path_id: "pin-00".into(),
            span_index: None,
        },
    );
    planted.events.insert(actual_incoming, unneeded_stop);
    planted
        .origins
        .insert(actual_incoming, execution.origins[incoming - 1].clone());
    planted.sha256 = planted.content_hash().unwrap();
    assert_eq!(
        l::audit(&planted, output.gcode.as_bytes(), &output.sidecar, &limits)
            .unwrap_err()
            .code,
        "schedule_mismatch"
    );

    // Rehashing the outer plan cannot promote a stale width-stop policy: the
    // bound native actions must still replay under their exact original policy.
    let mut stale = execution.clone();
    stale
        .options
        .native_schedule
        .as_mut()
        .unwrap()
        .profile
        .motion
        .max_width_change_without_stop_mm = 1.;
    stale.sha256 = stale.content_hash().unwrap();
    assert_eq!(
        l::audit(&stale, output.gcode.as_bytes(), &output.sidecar, &limits)
            .unwrap_err()
            .code,
        "schedule_mismatch"
    );
}
