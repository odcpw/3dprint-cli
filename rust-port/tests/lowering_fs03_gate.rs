//! FS03 (I10): the native print gate renders the lowering audit's advisory
//! rows (captured macro runtime effects) as `[advisory]` lines beside, never
//! instead of, its UNMET rows. A real native attempt of the analytical spacer
//! (fixture construction as in tests/capture_native.rs) is sliced offline and
//! rendered; no printer is contacted, no draft is written, and the native
//! print-gate rows (I10b) still block every native package.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, gate_render, lowering as l, manufacturing as m,
    native_schedule as ns, native_slice as n, planar as p, readiness,
};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs03-gate-{}", uuid::Uuid::new_v4()));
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

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// Slice the spacer natively with the given plate kind; returns the retained
/// workspace and the completed attempt directory.
fn native_attempt(plate_kind: Option<l::PlateKind>) -> (Temp, PathBuf) {
    let (temp, frozen) = source();
    let mut route = policy();
    route.process.plate_kind = plate_kind;
    write(&temp.0.join("frozen.json"), &frozen);
    write(&temp.0.join("policy.json"), &route);
    let result = n::run(&n::RunOptions {
        workspace: temp.0.clone(),
        plan: temp.0.join("frozen.json"),
        policy: temp.0.join("policy.json"),
        reference_gcode: root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
    })
    .unwrap();
    assert_eq!(result.payload["pipeline_completed"], true);
    let directory = PathBuf::from(result.payload["attempt"].as_str().unwrap());
    (temp, directory)
}

fn render(directory: &Path) -> gate_render::Rendered {
    gate_render::render(&gate_render::RenderOptions {
        gcode: directory.join("native.gcode"),
        bundle: None,
        out_dir: None,
        printer_filename: Some("fs03-gate-0001-slice-native.gcode".into()),
        remote_metadata: None,
        printer_state: None,
        box_readback: None,
        rehearsal: false,
        force: false,
    })
    .unwrap()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.as_str().unwrap().to_string())
        .collect()
}

/// The declared hot plate: the package's FS03 audit carries the macro
/// barriers as advisory rows and no macro, thermal or plate row among its
/// blocking rows; `3dp gate render` shows each advisory row as `[advisory]`
/// (not UNMET, not a gate row) and stays BLOCKED on the native print-gate rows
/// I10 does not touch. READY is not reached and nothing is drafted.
#[test]
fn native_gate_renders_fs03_macro_rows_as_advisory_and_stays_blocked() {
    let (_temp, directory) = native_attempt(Some(l::PlateKind::Hot));
    let gcode = fs::read_to_string(directory.join("native.gcode")).unwrap();
    assert!(gcode.contains("\nPRINT_START BED=60 HOTEND=220 CHAMBER=0 EXTRUDER=0\n"));
    let audit = read_json(&directory.join("audit.json"));
    let advisory = strings(&audit["advisory"]);
    let unresolved = strings(&audit["unresolved"]);
    assert!(!advisory.is_empty());
    for barrier in ["G28", "Z_TILT_ADJUST"] {
        let row = format!("Unresolved captured runtime macro/geometry effects: {barrier}");
        assert!(advisory.contains(&row), "{row}");
        assert!(!unresolved.contains(&row), "{row}");
    }
    for row in &advisory {
        assert!(l::fs03_advisory_family(row).is_some(), "{row}");
    }
    for row in &unresolved {
        assert_eq!(l::fs03_advisory_family(row), None, "{row}");
        for marker in [
            "plate_kind_undeclared",
            "temperature_",
            "print_start_argument",
        ] {
            assert!(!row.contains(marker), "thermal/plate row blocking: {row}");
        }
    }
    assert_eq!(
        audit["native_process"]["temperature_conformance"]["state"],
        "declared_conformant"
    );
    assert_eq!(
        audit["native_process"]["temperature_conformance"]["declared"]["bed_c"],
        60.
    );
    // Rows that still block this package are named, not demoted.
    assert!(
        unresolved
            .iter()
            .any(|r| r.starts_with("object_exclusion_execution:"))
    );
    assert!(
        unresolved
            .iter()
            .any(|r| r.starts_with("material_process:"))
    );

    let before = readiness::slice_readiness(&directory);
    assert_eq!(before["state"], "blocked");
    let gate = render(&directory);
    // Every advisory row, in order, as an [advisory] line before the trailer.
    let lines: Vec<&str> = gate.text.lines().collect();
    let trailer = lines
        .iter()
        .position(|line| line.starts_with("BLOCKED: unresolved native rows above are UNMET."))
        .expect("BLOCKED trailer");
    assert_eq!(trailer, lines.len() - 1);
    let rendered: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| line.starts_with("  [advisory] "))
        .collect();
    assert_eq!(rendered.len(), advisory.len());
    for (index, (line, row)) in rendered.iter().zip(&advisory).enumerate() {
        assert_eq!(*line, format!("  [advisory] fs03_advisory/{index}: {row}"));
    }
    assert!(
        lines
            .iter()
            .position(|line| line.starts_with("  [advisory] "))
            .unwrap()
            > lines
                .iter()
                .rposition(|line| line.starts_with("  [UNMET] "))
                .unwrap()
    );
    assert_eq!(gate.payload["fs03_advisory"]["rows"], json!(advisory));
    let manifest = read_json(&directory.join("native-package.json"));
    assert_eq!(
        gate.payload["fs03_advisory"]["audit"]["sha256"],
        manifest["members"]["audit.json"]["sha256"]
    );
    // Advisory rows are not gate rows: no gate row carries a macro barrier,
    // and the lowering rows that do block are still UNMET gate rows.
    let gates = gate.payload["gates"].as_array().unwrap();
    for gate_row in gates {
        let detail = gate_row["detail"].as_str().unwrap_or("");
        assert!(
            !detail.contains("Unresolved captured runtime macro/geometry effects"),
            "{detail}"
        );
        assert!(!detail.contains("PRINT_END has runtime"), "{detail}");
    }
    assert!(gates.iter().any(|g| {
        g["ok"] != true
            && g["detail"]
                .as_str()
                .is_some_and(|d| d.contains("object_exclusion_execution:"))
    }));
    // I10b is untouched: the native print-gate rows still block.
    let unmet = strings(&gate.payload["gates_unmet"]);
    for id in [
        "native_estimate",
        "native_material",
        "native_selection_eligibility",
    ] {
        assert!(unmet.iter().any(|u| u == id), "{id} not UNMET: {unmet:?}");
    }
    assert!(
        gate.text
            .contains("  Job setpoints : PRINT_START BED=60 HOTEND=220 CHAMBER=0 EXTRUDER=0")
    );
    assert!(!gate.text.contains("Reply with --yes"));
    assert_eq!(
        fs::read_to_string(directory.join("gate.txt")).unwrap(),
        gate.text
    );
    assert_eq!(gate.payload["draft"]["path"], Value::Null);
    assert!(!directory.join("authorisation.draft.json").exists());
    assert!(!directory.join("authorisation.json").exists());
    assert_eq!(readiness::slice_readiness(&directory), before);
}

/// Without a declared plate kind the same route still publishes a package,
/// its gate shows `plate_kind_undeclared` as an UNMET lowering row and the
/// captured reference arguments as the job setpoints, and the advisory rows
/// are rendered exactly as with the declared plate.
#[test]
fn undeclared_plate_kind_is_an_unmet_native_gate_row_beside_the_advisory_rows() {
    let (_temp, directory) = native_attempt(None);
    let gcode = fs::read_to_string(directory.join("native.gcode")).unwrap();
    assert!(gcode.contains("\nPRINT_START BED=45 HOTEND=220 CHAMBER=0 EXTRUDER=0\n"));
    let audit = read_json(&directory.join("audit.json"));
    let unresolved = strings(&audit["unresolved"]);
    assert!(
        unresolved
            .iter()
            .any(|r| r.starts_with("plate_kind_undeclared:"))
    );
    let gate = render(&directory);
    let gates = gate.payload["gates"].as_array().unwrap();
    assert!(gates.iter().any(|g| {
        g["ok"] != true
            && g["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("native_gate/"))
            && g["detail"]
                .as_str()
                .is_some_and(|d| d.contains("plate_kind_undeclared:"))
    }));
    assert_eq!(
        gate.payload["fs03_advisory"]["rows"], audit["advisory"],
        "advisory rows rendered from the package audit"
    );
    assert!(gate.text.contains("  [advisory] fs03_advisory/0: "));
    assert!(
        gate.text.ends_with(
            "BLOCKED: unresolved native rows above are UNMET. Do not answer this block.\n"
        )
    );
    assert!(!directory.join("authorisation.draft.json").exists());
}
