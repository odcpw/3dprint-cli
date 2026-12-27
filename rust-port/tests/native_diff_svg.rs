//! Measurement tools (`slice-diff`, `layer-svg`, `gcode-summary
//! --filament-profile`) on the retained donor fixtures and on a package
//! produced by the real native route. These tests establish that the tools
//! measure what they claim; they establish no native print quality.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Command,
};
use threedp_rs::native_slice::diff::{self, CoverageOptions, DiffOptions, LiftOptions};
use threedp_rs::native_slice::svg::{self, SvgOptions};
use threedp_rs::{
    deposition as d, evidence, lowering as l, manufacturing as m, native_schedule as ns,
    native_slice as n, planar as p, print_intel,
};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn fixture(name: &str) -> PathBuf {
    root().join("tests/fixtures/fslicer_deposition").join(name)
}
fn filament_profile() -> PathBuf {
    root().join("../profiles/qidi-q2/filament-generic-pla.json")
}

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("i11-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retained failed workspace: {}", self.0.display());
            return;
        }
        fs::remove_dir_all(&self.0).unwrap();
    }
}

/// `; key = value` or `; key : value` header comment, last occurrence wins.
fn header_value(path: &Path, keys: &[&str]) -> Option<f64> {
    let mut found = None;
    for line in BufReader::new(fs::File::open(path).unwrap()).lines() {
        let line = line.unwrap();
        let Some(note) = line.trim().strip_prefix(';') else {
            continue;
        };
        for key in keys {
            if let Some(rest) = note.trim().strip_prefix(key) {
                let rest = rest.trim_start();
                if let Some(value) = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':'))
                    && let Ok(v) = value.trim().parse::<f64>()
                {
                    found = Some(v);
                }
            }
        }
    }
    found
}
fn layer_marker_lines(path: &Path) -> usize {
    BufReader::new(fs::File::open(path).unwrap())
        .lines()
        .filter(|l| {
            let l = l.as_ref().unwrap();
            let note = l.trim().trim_start_matches(';').trim();
            note == "CHANGE_LAYER" || note == "LAYER_CHANGE"
        })
        .count()
}

fn lift(path: &Path) -> diff::Lifted {
    diff::lift(path, &LiftOptions::default()).unwrap()
}

#[test]
fn donor_lifts_match_print_intel_per_role_and_the_header_filament() {
    for (name, total_key) in [
        ("qidi-designed-pins.gcode", "total filament length [mm]"),
        ("prusa-designed-pins.gcode", "filament used [mm]"),
    ] {
        let path = fixture(name);
        let lifted = lift(&path);
        assert_eq!(lifted.source.kind, diff::SourceKind::Gcode);
        assert_eq!(lifted.source.filament_diameter_mm, 1.75);
        assert!(lifted.source.filament_diameter_origin.contains("header"), "{name}");
        assert_eq!(lifted.layer_markers, layer_marker_lines(&path), "{name}");
        assert!(!lifted.layers.is_empty());
        assert!(lifted.layers.len() <= lifted.layer_markers + 1);
        assert!(lifted.roles.contains_key("Outer wall"), "{name}");
        assert!(lifted.roles.contains_key("Bridge"), "{name}: {:?}", lifted.roles.keys());
        // Same path definition as `3dp print-intel`: one straight extruding
        // span after arc subdivision at 1.0 mm / 0.01 mm chord.
        let intel = print_intel::analyse(&path).unwrap();
        let by_role = intel["deposition"]["by_role"].as_object().unwrap();
        assert!(!by_role.is_empty());
        for (role, stats) in by_role {
            let ours = lifted
                .roles
                .get(diff::canonical_role(role))
                .unwrap_or_else(|| panic!("{name}: role {role} missing from the lift"));
            assert_eq!(ours.paths as u64, stats["paths"].as_u64().unwrap(), "{name} {role} paths");
            let length = stats["length_mm"].as_f64().unwrap();
            assert!((ours.length_mm - length).abs() <= 1e-6 * length.max(1.0), "{name} {role} length {} vs {length}", ours.length_mm);
            let e = stats["extrusion_mm"].as_f64().unwrap();
            assert!((ours.filament_mm - e).abs() <= 1e-6 * e.max(1.0), "{name} {role} E {} vs {e}", ours.filament_mm);
        }
        assert_eq!(lifted.roles.len(), by_role.len(), "{name}: same role set");
        let header_mm = header_value(&path, &[total_key]).unwrap();
        let error = (lifted.total.filament_mm - header_mm).abs() / header_mm;
        assert!(error < 0.01, "{name}: lifted E {} vs header {header_mm} ({error:.4})", lifted.total.filament_mm);
        let sum_layers: usize = lifted.layers.iter().map(|l| l.total.paths).sum();
        assert_eq!(sum_layers, lifted.total.paths);
        for layer in &lifted.layers {
            assert_eq!(layer.roles.values().map(|r| r.paths).sum::<usize>(), layer.total.paths);
            assert!(layer.outline.is_none(), "a donor without sections has no outline");
        }
    }
}

#[test]
fn identical_inputs_report_zero_differences() {
    let path = fixture("qidi-designed-pins.gcode");
    let a = lift(&path);
    let b = lift(&path);
    let report = diff::diff(&a, &b, &DiffOptions::default()).unwrap();
    assert!(report.identical);
    assert_eq!(report.differences, 0);
    assert_eq!(report.whole_object.differences, 0);
    assert!(report.ranked_worst_layers.is_empty());
    assert_eq!(report.layers.len(), a.layers.len());
    for layer in &report.layers {
        assert_eq!(layer.differences, 0);
        assert!(layer.total.delta.is_zero());
        for pair in layer.roles.values() {
            assert!(pair.delta.is_zero());
            assert_eq!(pair.a, pair.b);
        }
    }
    for pair in report.whole_object.roles.values() {
        assert_eq!(pair.a, pair.b);
    }
    // The same through the standalone binary, and as a table.
    let output = Command::new(env!("CARGO_BIN_EXE_slice-diff"))
        .arg(&path)
        .arg(&path)
        .args(["--by", "layer"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["schema"], "3dp/slice-diff/1");
    assert_eq!(value["identical"], true);
    assert_eq!(value["differences"], 0);
    let table = Command::new(env!("CARGO_BIN_EXE_slice-diff"))
        .arg(&path)
        .arg(&path)
        .arg("--table")
        .output()
        .unwrap();
    let text = String::from_utf8(table.stdout).unwrap();
    assert!(text.contains("identical: true"), "{text}");
    assert!(text.contains("Outer wall"));
    let refused = Command::new(env!("CARGO_BIN_EXE_slice-diff"))
        .arg(&path)
        .arg(&path)
        .args(["--by", "object"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "invalid_argument");
}

/// Planted negative: turning one bridge extrusion into a travel changes
/// exactly one role row of exactly one layer by exactly that span.
#[test]
fn removing_one_bridge_path_is_reported_as_exactly_that_delta() {
    for name in ["qidi-designed-pins.gcode", "prusa-designed-pins.gcode"] {
        let path = fixture(name);
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let mut in_bridge = false;
        let mut victim = None;
        for (i, line) in lines.iter().enumerate() {
            let note = line.split(';').nth(1).map(str::trim).unwrap_or("");
            if let Some(role) = note.strip_prefix("FEATURE:").or_else(|| note.strip_prefix("TYPE:")) {
                in_bridge = diff::canonical_role(role.trim()) == "Bridge";
            }
            let code = line.split(';').next().unwrap().trim();
            if in_bridge
                && code.starts_with("G1 ")
                && code.contains('X')
                && code.split_whitespace().any(|w| w.starts_with('E') && w[1..].parse::<f64>().is_ok_and(|e| e > 0.0))
            {
                victim = Some(i);
                break;
            }
        }
        let victim = victim.unwrap_or_else(|| panic!("{name}: no straight bridge extrusion"));
        let mut edited = lines.clone();
        let travel: String = lines[victim]
            .split_whitespace()
            .filter(|w| !w.starts_with('E'))
            .collect::<Vec<_>>()
            .join(" ");
        edited[victim] = &travel;
        let temp = Temp::new();
        let copy = temp.0.join(name);
        fs::write(&copy, edited.join("\n") + "\n").unwrap();

        let a = lift(&path);
        let b = lift(&copy);
        let removed: Vec<&diff::Span> = a
            .layers
            .iter()
            .flat_map(|l| l.spans.iter())
            .filter(|s| s.source_line == Some(victim + 1))
            .collect();
        assert_eq!(removed.len(), 1, "{name}: the victim is one straight span");
        let removed = removed[0];
        assert_eq!(removed.role, "Bridge");

        let report = diff::diff(&a, &b, &DiffOptions::default()).unwrap();
        assert!(!report.identical);
        assert_eq!(report.differences, 1, "{name}: exactly one (layer, role) row differs");
        assert_eq!(report.whole_object.differences, 1);
        let bridge = &report.whole_object.roles["Bridge"];
        assert_eq!(bridge.delta.paths, -1);
        assert!((bridge.delta.length_mm + removed.length_mm()).abs() < 1e-6, "{name}: Δlength {} vs span {}", bridge.delta.length_mm, removed.length_mm());
        assert!((bridge.delta.mm3 + removed.mm3).abs() < 1e-9);
        for (role, pair) in &report.whole_object.roles {
            if role != "Bridge" {
                assert!(pair.delta.is_zero(), "{name}: {role} changed: {:?}", pair.delta);
            }
        }
        assert_eq!(report.ranked_worst_layers.len(), 1);
        let worst = &report.ranked_worst_layers[0];
        assert_eq!(worst.delta_paths, -1);
        let changed: Vec<&diff::LayerComparison> = report.layers.iter().filter(|l| l.differences > 0).collect();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].index, worst.index);
        assert!((changed[0].z_mm - removed.z_mm).abs() < 1e-3);
        assert_eq!(changed[0].roles["Bridge"].delta.paths, -1);
        assert_eq!(report.a_layers, report.b_layers);
    }
}

/// gcode-summary: the historical document is unchanged without a profile;
/// with one it reports the computed grams, the header's own figure and the
/// time basis of the donor.
#[test]
fn gcode_summary_reports_profile_filament_and_time_basis_only_with_a_profile() {
    let profile: Value = serde_json::from_slice(&fs::read(filament_profile()).unwrap()).unwrap();
    let density: f64 = profile["filament_density"][0].as_str().unwrap().parse().unwrap();
    let diameter: f64 = profile["filament_diameter"][0].as_str().unwrap().parse().unwrap();
    for (name, basis, total_s, model_s, header_key) in [
        ("qidi-designed-pins.gcode", "total_estimated", 5 * 60 + 27, Some(4 * 60 + 42), "total filament weight [g]"),
        ("prusa-designed-pins.gcode", "model_only", 5 * 60, None, "total filament used [g]"),
    ] {
        let path = fixture(name);
        let plain = Command::new(env!("CARGO_BIN_EXE_gcode-summary")).arg(&path).output().unwrap();
        assert!(plain.status.success());
        let plain: Value = serde_json::from_slice(&plain.stdout).unwrap();
        assert!(plain.get("time_basis").is_none(), "{name}: no profile, no extension");
        assert!(plain.get("filament_g_header").is_none());
        assert_eq!(plain["print_time_s"], json!(total_s));

        let output = Command::new(env!("CARGO_BIN_EXE_gcode-summary"))
            .arg(&path)
            .arg("--filament-profile")
            .arg(filament_profile())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        for (key, value) in plain.as_object().unwrap() {
            if key != "filament_g" {
                assert_eq!(&doc[key], value, "{name}: {key} unchanged by the profile");
            }
        }
        assert_eq!(doc["time_basis"], basis, "{name}");
        assert_eq!(doc["print_time_s"], json!(total_s));
        assert_eq!(doc["print_time_model_s"], model_s.map_or(Value::Null, Value::from));
        assert_eq!(doc["filament_density_g_cm3"].as_f64().unwrap(), density);
        assert_eq!(doc["filament_diameter_mm"].as_f64().unwrap(), diameter);
        let area = std::f64::consts::PI * diameter * diameter / 4.0;
        let e = doc["filament_mm_extruded"].as_f64().unwrap();
        let grams = doc["filament_g"].as_f64().unwrap();
        assert!((grams - e * area * density / 1000.0).abs() < 1e-9, "{name}");
        assert_eq!(doc["filament_commands_without_baseline"], 0);
        let header = header_value(&path, &[header_key]).unwrap();
        assert_eq!(doc["filament_g_header"].as_f64().unwrap(), header, "{name}");
        assert_eq!(doc["filament_g_header_source"], header_key);
        let error = doc["filament_g_header_relative_error"].as_f64().unwrap();
        assert!(error < 0.01, "{name}: computed {grams} vs header {header} ({error:.4})");
        assert!(doc["filament_mm_custom"].as_f64().unwrap() > 0.0, "{name}: the purge line is Custom");
        // The lift and the summary agree on the extruded length to 0.01 %:
        // the summary counts stationary excess extrusion (no span to lift).
        let lifted = lift(&path);
        assert!((lifted.total.filament_mm - e).abs() < 1e-4 * e, "{name}: lift {} vs summary {e}", lifted.total.filament_mm);
    }
    // A profile without a density is refused, never defaulted.
    let temp = Temp::new();
    let broken = temp.0.join("no-density.json");
    fs::write(&broken, r#"{"filament_diameter":["1.75"]}"#).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_gcode-summary"))
        .arg(fixture("qidi-designed-pins.gcode"))
        .arg("--filament-profile")
        .arg(&broken)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("filament_density"));
}

// ---------------------------------------------------------------------------
// A package from the real native route. The workspace recipe duplicates the
// analytical spacer helpers of tests/native_slice.rs (PLAN-AMENDMENTS §6: new
// tests go in new files rather than into that 7,000-line file concurrently).
// ---------------------------------------------------------------------------

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dst.join(e.file_name()))
        } else {
            fs::copy(e.path(), dst.join(e.file_name())).unwrap();
        }
    }
}
fn write(path: &Path, value: &impl serde::Serialize) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}
fn box_stl(hi: [f64; 3]) -> String {
    let lo = [0., 0., 0.];
    let vertices = [
        [lo[0], lo[1], lo[2]],
        [hi[0], lo[1], lo[2]],
        [hi[0], hi[1], lo[2]],
        [lo[0], hi[1], lo[2]],
        [lo[0], lo[1], hi[2]],
        [hi[0], lo[1], hi[2]],
        [hi[0], hi[1], hi[2]],
        [lo[0], hi[1], hi[2]],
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
fn spacer_source(height: f64) -> (Temp, m::FrozenPlan) {
    let temp = Temp::new();
    copy_dir(&root().join("src/manufacturing/example"), &temp.0);
    let mut request: m::PlanRequest =
        serde_json::from_slice(&fs::read(temp.0.join("request.json")).unwrap()).unwrap();
    let text = fs::read_to_string(temp.0.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        text.split("```json\n").nth(1).unwrap().split("```").next().unwrap(),
    )
    .unwrap();
    brief["name"] = json!("analytical-spacer");
    brief["intent"] = json!(format!("A complete 8 by 4 by {height} mm solid spacer; software evidence only."));
    brief["requirements"] = json!([{"id":"solid-spacer","text":"Keep the complete rectangular spacer","kind":"functional","verify":"exact nominal native geometry; physical fit unmeasured"}]);
    brief["interfaces"] = json!([]);
    brief["acceptance"] = json!([]);
    brief["tolerances"]["per_interface"] = json!({});
    for (name, value) in [("x_mm", 8.), ("y_mm", 4.), ("z_mm", height)] {
        brief["envelope"][name]["value"] = json!(value);
    }
    fs::write(
        temp.0.join("brief/brief.md"),
        format!("# Analytic spacer\n\n```json\n{}\n```\n", serde_json::to_string_pretty(&brief).unwrap()),
    )
    .unwrap();
    let brief = evidence::artifact(&temp.0.join("brief/brief.md")).unwrap();
    fs::write(temp.0.join("cad/spacer.stl"), box_stl([8., 4., height])).unwrap();
    let mesh = evidence::artifact(&temp.0.join("cad/spacer.stl")).unwrap();
    let mut cad: Value =
        serde_json::from_slice(&fs::read(temp.0.join("cad/opening.cad-part.json")).unwrap()).unwrap();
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
            selector: m::Selector::Bounds { min_mm: [0., 0., 0.], max_mm: [8., 4., height] },
        },
    }];
    request.design_freedom.clear();
    request.requirements = vec![m::Requirement {
        id: "solid-spacer".into(),
        purpose: "Keep the complete rectangular spacer".into(),
        class: m::RequirementClass::HardGeometry,
        feature_ids: vec!["spacer-volume".into()],
        stage: m::AcceptanceStage::DepositedPath,
        criterion: m::Criterion::Qualitative { criterion: "Keep the complete rectangular spacer".into() },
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
    for name in ["machine-q2-0.4.json", "process-0.16-optimal.json", "filament-generic-pla.json"] {
        fs::copy(repo.join("profiles/qidi-q2").join(name), temp.0.join("profiles").join(name)).unwrap();
    }
    request.machine.profile = evidence::artifact(&temp.0.join("profiles/machine-q2-0.4.json")).unwrap();
    request.process.profile = evidence::artifact(&temp.0.join("profiles/process-0.16-optimal.json")).unwrap();
    request.material.profile = evidence::artifact(&temp.0.join("profiles/filament-generic-pla.json")).unwrap();
    let lr = |profile, pointer: &str| m::LayerValueRef { profile, pointer: pointer.into() };
    request.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: lr(m::LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: lr(m::LayerProfile::Process, "/layer_height"),
        minimum_height: lr(m::LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: lr(m::LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: true,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    request.slabs.count = 8;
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
        envelope: ns::Envelope {
            qualification: ns::Qualification::Controlled { description: "Analytical spacer scheduling software experiment; these dimensions are not a measured Q2 envelope".into() },
            machine_profile_sha256: evidence::artifact(&root().join("../profiles/qidi-q2/machine-q2-0.4.json")).unwrap().sha256,
            components: vec![
                component("nozzle", ns::ComponentKind::Nozzle, [-0.1, -0.1, 0.], [0.1, 0.1, 0.8]),
                component("heater", ns::ComponentKind::Heater, [-0.4, -0.4, 1.], [0.4, 0.4, 2.]),
                component("shroud", ns::ComponentKind::Shroud, [-0.6, -0.6, 2.], [0.6, 0.6, 3.]),
                component("gantry", ns::ComponentKind::Gantry, [-1., -1., 10.], [1., 1., 11.]),
            ],
            static_obstacles: vec![],
            initial_occupied: vec![],
            nozzle_reach: ns::BoxMm { min: [0., 0., 0.], max: [270., 270., 270.] },
            raster_cell_mm: 1.,
            max_raster_cells: 100000,
            clearance_margin_mm: 0.,
            deposited_uncertainty_mm: [0.; 3],
        },
        motion: ns::MotionPolicy {
            deposition_feed_mm_s: 30.,
            path_feed_overrides_mm_s: Default::default(),
            travel_feed_mm_s: 100.,
            minimum_deposition_feed_mm_s: 10.,
            max_axis_feed_mm_s: [100., 100., 15.],
            acceleration_mm_s2: 1000.,
            max_axis_acceleration_mm_s2: [1000., 1000., 500.],
            max_volumetric_mm3_s: 14.,
            square_corner_velocity_mm_s: 5.,
            minimum_cruise_ratio: 0.5,
            minimum_layer_time_s: 0.,
            duration_uncertainty_fraction: 0.,
            retraction: ns::Retraction { minimum_xy_travel_mm: 1., on_layer_change: true, length_mm: 0.8, retract_feed_mm_s: 30., recover_feed_mm_s: 30. },
            max_width_change_without_stop_mm: 0.1,
        },
        initial_position: d::PointMm([158., 2.5, 1.]),
        cooling_park: d::PointMm([150., 50., 2.]),
        lift_heights_mm: vec![1., 2.],
        avoidance_xy_mm: vec![],
        protected_surfaces: vec![],
        travel_crossing_cost_s: 0.,
        max_attempts: 1,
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
fn run_options(temp: &Temp, frozen: &m::FrozenPlan) -> n::RunOptions {
    let bytes = format!(" \n{}\n\n", serde_json::to_string(frozen).unwrap());
    fs::write(temp.0.join("frozen-input.json"), bytes).unwrap();
    write(&temp.0.join("native-policy.json"), &policy());
    fs::copy(fixture("qidi-designed-pins.gcode"), temp.0.join("reference.gcode")).unwrap();
    n::RunOptions {
        workspace: temp.0.clone(),
        plan: temp.0.join("frozen-input.json"),
        policy: temp.0.join("native-policy.json"),
        reference_gcode: temp.0.join("reference.gcode"),
    }
}

#[test]
fn analytical_spacer_package_renders_every_layer_and_diffs_to_itself() {
    let (temp, frozen) = spacer_source(0.68);
    let options = run_options(&temp, &frozen);
    let outcome = n::run(&options).unwrap();
    assert_eq!(outcome.payload["pipeline_completed"], true, "{:?}", outcome.payload);
    let package = PathBuf::from(outcome.payload["attempt"].as_str().unwrap());
    assert!(package.join("native.gcode").is_file());
    assert!(package.join("sections.json").is_file(), "the retained FS04 sections give the outline");
    let outlines = diff::read_sections(&package.join("sections.json"), &d::Limits::default()).unwrap();
    assert!(outlines.len() >= 2, "0.2 + n × 0.16 mm slabs");
    for outline in outlines.values() {
        assert!((outline.area_mm2 - 32.0).abs() < 1e-6, "8 × 4 mm section: {}", outline.area_mm2);
        assert_eq!(outline.regions.len(), 1);
        assert!(outline.regions[0].holes.is_empty());
    }

    let lifted = lift(&package);
    assert_eq!(lifted.source.kind, diff::SourceKind::NativePackage);
    assert!(lifted.source.filament_diameter_origin.starts_with("execution.json"), "native.gcode has no header; the package binds the diameter");
    assert_eq!(lifted.source.filament_diameter_mm, 1.75);
    assert_eq!(lifted.layers.len(), outlines.len(), "every slab deposits and every deposition layer has its outline");
    for layer in &lifted.layers {
        assert!(layer.outline.is_some(), "layer {} z {}", layer.index, layer.z_mm);
        assert!(layer.total.paths > 0);
        for (role, stats) in &layer.roles {
            // The verbatim PRINT_START purge strokes carry no role or width.
            if role != "Unknown" {
                assert_eq!(stats.width_unknown_paths, 0, "native {role} paths carry WIDTH/HEIGHT");
            }
        }
    }
    assert!(lifted.roles.contains_key("Outer wall"));
    assert!(lifted.roles.keys().any(|r| r == "Bottom surface" || r == "Top surface" || r == "Internal solid infill"), "{:?}", lifted.roles.keys());

    // Every layer measured on a 15 µm raster: a solid spacer's fill covers
    // most of its outline; the numbers are recorded, not asserted as quality.
    let mut worst_under: f64 = 0.0;
    for layer in &lifted.layers {
        let c = diff::coverage(layer, &CoverageOptions::default()).unwrap().expect("outline present");
        assert!((c.outline_area_mm2 - 32.0).abs() < 1e-6);
        assert!((c.boundary_area_mm2 - 32.0).abs() < 0.05, "raster area {}", c.boundary_area_mm2);
        assert!((0.0..=1.0).contains(&c.underfill_fraction));
        assert!(c.overfill_fraction >= 0.0);
        let unknown = layer.roles.get("Unknown").map_or(0, |r| r.paths);
        assert_eq!(c.spans_without_width, unknown, "only the purge strokes lack a width");
        assert_eq!(c.spans_rasterised + c.spans_without_width, layer.total.paths);
        assert!((c.covered_inside_mm2 + c.underfill_mm2 - c.boundary_area_mm2).abs() < 1e-9);
        eprintln!("layer {} z {:.3}: underfill {:.2}% overfill {:.2}%", layer.index, layer.z_mm, c.underfill_fraction * 100.0, c.overfill_fraction * 100.0);
        worst_under = worst_under.max(c.underfill_fraction);
    }
    assert!(worst_under < 0.5, "a solid spacer is not mostly empty: {worst_under}");

    // The standalone renderer: one file per layer, outline under the paths,
    // role colours, coverage overlay and an index.
    let out = temp.0.join("svg");
    let output = Command::new(env!("CARGO_BIN_EXE_layer-svg"))
        .arg(&package)
        .arg("--out")
        .arg(&out)
        .arg("--coverage")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    let index: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(index["schema"], "3dp/layer-svg-index/1");
    assert_eq!(index["rendered"], index["total_layers"]);
    assert_eq!(index["rendered"].as_u64().unwrap() as usize, lifted.layers.len());
    assert_eq!(index["coverage_cell_um"], json!(diff::DEFAULT_RASTER_CELL_UM));
    assert_eq!(index["diagnostics"], json!([]));
    let on_disk: Value = serde_json::from_slice(&fs::read(out.join("index.json")).unwrap()).unwrap();
    assert_eq!(on_disk, index);
    for (i, entry) in index["layers"].as_array().unwrap().iter().enumerate() {
        assert_eq!(entry["index"], json!(i));
        assert_eq!(entry["file"], format!("layer_{i:04}.svg"));
        assert_eq!(entry["outline"], true);
        assert!(entry["underfill_fraction"].is_number());
        let text = fs::read_to_string(out.join(entry["file"].as_str().unwrap())).unwrap();
        assert!(text.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        let outline_at = text.find("id=\"outline\"").unwrap();
        let first_path = text.find("class=\"").unwrap();
        assert!(outline_at < first_path);
        assert!(text.contains("stroke=\"#1b5fb0\""), "outer wall colour");
        assert!(text.contains("id=\"underfill\"") && text.contains("id=\"overfill\""));
        assert!(text.contains(&format!("layer {i} z")));
        for role in entry["roles"].as_array().unwrap() {
            assert!(text.contains(&format!("class=\"{}\"", role.as_str().unwrap().replace(' ', "_"))));
        }
    }
    // Opt-in retention of the rendered pages and the package for the
    // measurement record (never a fixture for any test).
    if let Ok(dir) = std::env::var("I11_EXPORT_DIR") {
        let dir = PathBuf::from(dir);
        copy_dir(&out, &dir.join("analytical-spacer-svg"));
        copy_dir(&package, &dir.join("analytical-spacer-package"));
    }
    // Selection and library entry point agree with the binary.
    let selected = svg::render_all(&lifted, &temp.0.join("svg-sel"), Some(&[0]), &SvgOptions::default()).unwrap();
    assert_eq!(selected.rendered, 1);
    assert_eq!(selected.total_layers, lifted.layers.len());
    assert!(temp.0.join("svg-sel/layer_0000.svg").is_file());
    assert!(!temp.0.join("svg-sel/layer_0001.svg").exists());

    // Package against itself, with coverage on both sides.
    let output = Command::new(env!("CARGO_BIN_EXE_slice-diff"))
        .arg(&package)
        .arg(&package)
        .args(["--by", "layer", "--coverage"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["identical"], true);
    assert_eq!(report["differences"], 0);
    for layer in report["layers"].as_array().unwrap() {
        assert!(layer["coverage_a"]["underfill_fraction"].is_number());
        assert_eq!(layer["coverage_a"], layer["coverage_b"]);
    }
    // Package against a donor of a different part: layers align by Z, and the
    // donor side has no computable coverage.
    let donor = lift(&fixture("qidi-designed-pins.gcode"));
    let mixed = diff::diff(&lifted, &donor, &DiffOptions { coverage: Some(CoverageOptions::default()), worst: 3 }).unwrap();
    assert!(!mixed.identical);
    assert!(mixed.differences > 0);
    assert_eq!(mixed.a_layers, lifted.layers.len());
    assert_eq!(mixed.b_layers, donor.layers.len());
    assert!(mixed.layers.iter().all(|l| l.coverage_b.is_none()));
    assert!(mixed.layers.iter().filter(|l| l.a_layer.is_some()).all(|l| l.coverage_a.is_some()));
    assert!(mixed.ranked_worst_layers.len() <= 3);
}
