//! FS03 lowering contract (I10-partial): templated PRINT_START arguments from
//! the declared filament profile and plate kind, the blocking temperature
//! audit (L-24 ordering, emitted == declared), advisory macro barriers and the
//! reference-pin input. Offline software checks only: nothing here contacts
//! a printer, and READY rows here authorise no print.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use threedp_rs::{deposition as d, evidence, lowering as l, manufacturing as m, readiness};

const Q2_REFERENCE_SHA256: &str =
    "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699";
const GENERIC_PLA_SHA256: &str = "5ffce880a0febc4c6628a848f7fd580a28f76727adeb302119607215e3c91bc9";

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs03-thermal-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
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
fn crate_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}
fn reference() -> PathBuf {
    crate_root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode")
}
fn machine() -> l::MachineProfile {
    l::MachineProfile::captured_q2_pinned(
        &reference(),
        &l::ReferencePin::default(),
        &d::Limits::default(),
    )
    .unwrap()
}

/// One 8 mm wall on the plate, bound to the captured Q2 profiles: the same
/// construction as tests/lowering_independent.rs `one_wall`.
fn one_wall() -> (Workspace, d::ScheduledPlan) {
    one_wall_with_material(|_| {})
}
/// The same wall bound to an edited copy of the generic PLA profile (written
/// into the workspace and hash-bound by the frozen request) when `edit`
/// changes it; otherwise the captured profile itself.
fn one_wall_with_material(edit: impl Fn(&mut Value)) -> (Workspace, d::ScheduledPlan) {
    let workspace = Workspace::new();
    copy_tree(
        &crate_root().join("src/manufacturing/example"),
        &workspace.0,
    );
    let mut request: m::PlanRequest =
        serde_json::from_slice(&fs::read(workspace.0.join("request.json")).unwrap()).unwrap();
    let repository = crate_root().parent().unwrap();
    request.machine.profile =
        evidence::artifact(&repository.join("profiles/qidi-q2/machine-q2-0.4.json")).unwrap();
    request.process.profile =
        evidence::artifact(&repository.join("profiles/qidi-q2/process-0.16-optimal.json")).unwrap();
    let generic = repository.join("profiles/qidi-q2/filament-generic-pla.json");
    let original: Value = serde_json::from_slice(&fs::read(&generic).unwrap()).unwrap();
    let mut material = original.clone();
    edit(&mut material);
    if material == original {
        request.material.profile = evidence::artifact(&generic).unwrap();
        assert_eq!(request.material.profile.sha256, GENERIC_PLA_SHA256);
    } else {
        let edited = workspace.0.join("filament-edited.json");
        fs::write(&edited, serde_json::to_vec_pretty(&material).unwrap()).unwrap();
        request.material.profile = evidence::artifact(&edited).unwrap();
        assert_ne!(request.material.profile.sha256, GENERIC_PLA_SHA256);
    }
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
    let width = 0.42;
    let height = 0.2_f64;
    let area = width * height - (1. - std::f64::consts::PI / 4.) * height.powi(2);
    let path = d::NativePath {
        id: "wall".into(),
        object_id: "model".into(),
        material_id: "example-polymer".into(),
        tool: 0,
        role: d::ExtrusionRole::Model,
        stratum: d::Stratum {
            id: "first".into(),
            top_z_mm: height,
            height_mm: height,
        },
        points: vec![d::PointMm([96., 96., 0.2]), d::PointMm([104., 96., 0.2])],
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
        d::ScheduledPlan::from_native(&intent, &["wall".into()], &d::Limits::default()).unwrap();
    (workspace, schedule)
}

fn options(plate_kind: Option<l::PlateKind>) -> l::ProcessOptions {
    l::ProcessOptions {
        plate_kind,
        ..l::ProcessOptions::default()
    }
}
fn prepared(plate_kind: Option<l::PlateKind>) -> (Workspace, l::ExecutionPlan) {
    let (workspace, schedule) = one_wall();
    let plan = l::prepare(
        &schedule,
        &machine(),
        &options(plate_kind),
        &d::Limits::default(),
    )
    .unwrap();
    (workspace, plan)
}
fn checked(plan: &l::ExecutionPlan) -> (l::LoweredOutput, l::AuditReport) {
    let limits = d::Limits::default();
    let out = l::emit(plan, &limits).unwrap();
    let report = l::audit(plan, out.gcode.as_bytes(), &out.sidecar, &limits).unwrap();
    (out, report)
}
fn rebind(o: &mut l::LoweredOutput) {
    o.sidecar.gcode_sha256 = evidence::digest_bytes(o.gcode.as_bytes());
    o.sidecar.sha256 = o.sidecar.content_hash().unwrap();
}
fn planted(plan: &l::ExecutionPlan, out: &l::LoweredOutput, from: &str, to: &str) -> String {
    assert!(out.gcode.contains(from), "fixture lacks {from}");
    let mut altered = out.clone();
    altered.gcode = altered.gcode.replacen(from, to, 1);
    rebind(&mut altered);
    let full = l::audit(
        plan,
        altered.gcode.as_bytes(),
        &altered.sidecar,
        &d::Limits::default(),
    )
    .unwrap_err();
    let standalone = l::audit_temperatures(plan, altered.gcode.as_bytes()).unwrap_err();
    assert_eq!(
        full.code, standalone.code,
        "full audit {} / standalone {}",
        full.message, standalone.message
    );
    full.code
}
fn startup_lines(out: &l::LoweredOutput) -> Vec<String> {
    out.sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Startup)
        .map(|c| out.gcode.lines().nth(c.line - 1).unwrap().to_string())
        .collect()
}
fn check<'a>(report: &'a l::AuditReport, id: &str) -> &'a Value {
    report.machine_comparison["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("missing comparison row {id}"))
}
/// The advisory family (the FS03 inventory in prepare.rs / audit.rs):
/// exactly the captured macro runtime effects and their inventory. Every
/// advisory row must match one of these; no blocking row may.
const MACRO_ROW_MARKERS: &[&str] = &[
    "Captured PRINT_START/PRINT_END and Box binary-extension effects",
    "Captured runtime inputs are explicit offline assumptions",
    "PRINT_START actions expanded from captured source",
    "PRINT_END has runtime idle-timeout/offset/Box branches",
    "Unresolved captured runtime macro/geometry effects:",
    "Missing installed extension semantics:",
    "Missing machine implementation:",
    "machine_inventory/unresolved_template_calls:",
    "BED_MESH_CLEAR installed firmware behavior",
    "BEEP conditional runtime assumption",
    "set_zoffset assumes historical",
    "save_zoffset",
];
/// The two unconditional pre-I10 rows every package carries; not checks,
/// kept blocking under PLAN-AMENDMENTS §5 "nothing else is demoted".
const UNCONDITIONAL_BLOCKING_ROW_PREFIXES: &[&str] =
    &["material_process:", "object_exclusion_execution:"];
fn is_macro_row(row: &str) -> bool {
    MACRO_ROW_MARKERS.iter().any(|marker| row.contains(marker))
}
/// A blocking row's identity: its `prefix:` (operating_policy/x,
/// reference_difference/x, material_process, ...) without the free text.
fn row_id(row: &str) -> String {
    row.split(':').next().unwrap().trim().to_string()
}
fn blocking_ids(rows: &[String]) -> std::collections::BTreeSet<String> {
    rows.iter().map(|row| row_id(row)).collect()
}

#[test]
fn declared_hot_plate_templates_the_start_arguments_and_reports_the_captured_difference() {
    let (_w, plan) = prepared(Some(l::PlateKind::Hot));
    let a = &plan.startup_arguments;
    assert_eq!(a.source, l::StartupArgumentSource::DeclaredProfile);
    assert_eq!(a.plate_kind, Some(l::PlateKind::Hot));
    assert_eq!(a.material_id, "example-polymer");
    assert_eq!(a.material_profile_sha256, GENERIC_PLA_SHA256);
    assert_eq!(
        (a.bed_c, a.hotend_c, a.chamber_c, a.extruder),
        (60., 220., 0., 0)
    );
    assert_eq!(a.profile_pointers["bed"], "/hot_plate_temp_initial_layer/0");
    assert_eq!(
        a.profile_pointers["nozzle"],
        "/nozzle_temperature_initial_layer/0"
    );
    assert_eq!(a.profile_pointers["chamber"], "/chamber_temperatures/0");
    assert_eq!(a.profile_pointers["bed_other_layers"], "/hot_plate_temp/0");
    assert_eq!(
        a.profile_pointers["nozzle_other_layers"],
        "/nozzle_temperature/0"
    );
    // Generic PLA names the same target for the first and later layers, so
    // the file's single startup setpoint is the declared schedule.
    assert_eq!((a.other_layers_bed_c, a.other_layers_hotend_c), (60., 220.));
    assert!(a.layer_schedule_differences.is_empty());
    let c = &a.captured_reference;
    assert_eq!(c.reference_sha256, Q2_REFERENCE_SHA256);
    assert_eq!(c.reference_line, 23);
    assert_eq!(c.raw, "PRINT_START BED=45 HOTEND=220 CHAMBER=0 EXTRUDER=0");
    assert_eq!((c.bed_c, c.hotend_c, c.chamber_c), (45., 220., 0.));
    // U4 §3: the captured envelope's BED=45 differs from hot_plate_temp 60;
    // the declared value is emitted and the difference is a report row.
    assert_eq!(a.reference_differences.len(), 1);
    let difference = &a.reference_differences[0];
    assert!(difference.starts_with(
        "print_start_arguments/BED: declared 60 from /hot_plate_temp_initial_layer/0"
    ));
    assert!(difference.contains("captured FS00 reference 45 at reference line 23"));
    assert_eq!(a.sha256.len(), 64);

    let (out, report) = checked(&plan);
    let startup = startup_lines(&out);
    let thermal: Vec<_> = startup
        .iter()
        .filter(|s| {
            s.starts_with("PRINT_START")
                || s.starts_with("M140 ")
                || s.starts_with("M104 ")
                || s.starts_with("M141 ")
        })
        .map(String::as_str)
        .collect();
    assert_eq!(
        thermal,
        vec![
            "PRINT_START BED=60 HOTEND=220 CHAMBER=0 EXTRUDER=0",
            "M140 S60",
            "M104 S220",
            "M141 S0",
        ]
    );
    // Every other fixed startup line is the captured reference byte for byte.
    let reference: Vec<_> = machine()
        .startup()
        .into_iter()
        .map(|(_, s)| s)
        .filter(|s| {
            !s.starts_with("EXCLUDE_OBJECT_DEFINE ")
                && !s.starts_with("M73 ")
                && !s.starts_with("SET_PRINT_STATS_INFO TOTAL_LAYER=")
        })
        .collect();
    let fixed: Vec<_> = startup
        .iter()
        .filter(|s| {
            !s.starts_with("EXCLUDE_OBJECT_DEFINE ")
                && !s.starts_with("SET_PRINT_STATS_INFO TOTAL_LAYER=")
        })
        .cloned()
        .collect();
    assert_eq!(fixed.len(), reference.len());
    let mut templated = 0;
    for (f, r) in fixed.iter().zip(&reference) {
        if f != r {
            templated += 1;
            assert!(
                thermal.contains(&f.as_str()),
                "unexpected startup change {f}"
            );
        }
    }
    assert_eq!(
        templated, 2,
        "PRINT_START and M140 change; M104/M141 equal the reference"
    );

    // The blocking temperature audit: declared-conformant, six explicit
    // heater commands (three declared targets, three end-template zeros).
    let thermal_report = &report.native_process["temperature_conformance"];
    assert_eq!(thermal_report["state"], "declared_conformant");
    assert_eq!(thermal_report["declared"]["bed_c"], 60.);
    assert_eq!(thermal_report["print_start"]["arguments"]["BED"], 60.);
    let rows = thermal_report["temperature_commands"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (
                r["command"].as_str().unwrap(),
                r["region"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![
            ("M140 S60", "after_print_start"),
            ("M104 S220", "after_print_start"),
            ("M141 S0", "after_print_start"),
            ("M141 S0", "ending_shutdown"),
            ("M140 S0", "ending_shutdown"),
            ("M104 S0", "ending_shutdown"),
        ]
    );
    // The captured PRINT_START body expands with the declared bed target.
    let (_, start) = plan
        .machine_actions
        .iter()
        .find(|(_, a)| a.command.starts_with("PRINT_START "))
        .unwrap();
    assert!(start.effects.iter().any(|e| matches!(
        e.kind,
        d::EventKind::Temperature { ref heater, target_c: 60., wait: true, .. } if heater == "bed"
    )));
    // REPORT row: emitted against declared and the captured reference.
    let row = check(&report, "print_start_arguments");
    assert_eq!(row["state"], "declared_differs_from_captured_reference");
    assert_eq!(row["emitted"]["arguments"]["BED"], 60.);
    assert_eq!(row["declared"]["bed_c"], 60.);
    assert_eq!(row["captured_reference"]["bed_c"], 45.);
    assert_eq!(row["differences"].as_array().unwrap().len(), 1);
    let policy = check(&report, "temperature_policy");
    assert_eq!(policy["state"], "source_rule_conformant");
    assert_eq!(policy["qualification"]["declared_bed_c"], 60.);
    assert_eq!(policy["qualification"]["captured_reference_bed_c"], 45.);
    assert_eq!(
        policy["qualification"]["declared_bed_equals_captured"],
        false
    );
    assert_eq!(
        policy["qualification"]["native_startup_command"],
        "M140 S60"
    );
    // Nothing thermal or macro-related blocks; the difference is reported.
    assert!(
        !report
            .unresolved
            .iter()
            .any(|s| s.starts_with("plate_kind_undeclared:"))
    );
    assert!(
        !report
            .unresolved
            .iter()
            .any(|s| s.contains("temperature_policy"))
    );
    assert!(
        !report
            .unresolved
            .iter()
            .any(|s| s.contains("print_start_arguments"))
    );
    assert_eq!(out, l::emit(&plan, &d::Limits::default()).unwrap());
    let saved = _w.0.join("hot-plate-execution.json");
    fs::write(&saved, serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
    assert_eq!(
        l::ExecutionPlan::read(&saved, &d::Limits::default()).unwrap(),
        plan
    );
}

#[test]
fn cool_plate_reproduces_the_captured_reference_arguments_byte_for_byte() {
    let (_w, cool) = prepared(Some(l::PlateKind::Cool));
    let (_u, undeclared) = prepared(None);
    let (cool_out, cool_report) = checked(&cool);
    let (undeclared_out, _) = checked(&undeclared);
    assert_eq!(startup_lines(&cool_out), startup_lines(&undeclared_out));
    assert!(
        startup_lines(&cool_out)
            .contains(&"PRINT_START BED=45 HOTEND=220 CHAMBER=0 EXTRUDER=0".to_string())
    );
    let a = &cool.startup_arguments;
    assert_eq!(a.source, l::StartupArgumentSource::DeclaredProfile);
    assert_eq!(
        a.profile_pointers["bed"],
        "/cool_plate_temp_initial_layer/0"
    );
    assert_eq!((a.bed_c, a.hotend_c, a.chamber_c), (45., 220., 0.));
    assert!(a.reference_differences.is_empty());
    let row = check(&cool_report, "print_start_arguments");
    assert_eq!(row["state"], "declared_equals_captured_reference");
    assert!(
        !cool_report
            .unresolved
            .iter()
            .any(|s| s.starts_with("plate_kind_undeclared:"))
    );
    assert_eq!(
        check(&cool_report, "temperature_policy")["state"],
        "source_rule_conformant"
    );
    // Textured is a distinct declared kind with its own profile key.
    let (_t, textured) = prepared(Some(l::PlateKind::Textured));
    assert_eq!(
        textured.startup_arguments.profile_pointers["bed"],
        "/textured_plate_temp_initial_layer/0"
    );
    assert_eq!(textured.startup_arguments.bed_c, 60.);
}

/// A declared profile whose later-layer targets differ from its first-layer
/// targets: native lowering emits no layer-change heater command, so the file
/// would hold the first-layer value on every layer. That is a blocking
/// `temperature_layer_schedule` row per heater, never a silent carry; the
/// startup arguments are still the declared first-layer values and the byte
/// audit still passes them.
#[test]
fn other_layer_targets_that_differ_from_the_first_layer_block_the_package() {
    let limits = d::Limits::default();
    let edited = |profile: &mut Value| {
        profile["hot_plate_temp"] = json!(["65"]);
        profile["nozzle_temperature"] = json!(["215"]);
    };
    let (_w, schedule) = one_wall_with_material(edited);
    let plan = l::prepare(
        &schedule,
        &machine(),
        &options(Some(l::PlateKind::Hot)),
        &limits,
    )
    .unwrap();
    let a = &plan.startup_arguments;
    assert_eq!((a.bed_c, a.hotend_c), (60., 220.));
    assert_eq!((a.other_layers_bed_c, a.other_layers_hotend_c), (65., 215.));
    assert_eq!(a.layer_schedule_differences.len(), 2);
    let rows: Vec<_> = plan
        .unresolved
        .iter()
        .filter(|s| s.starts_with("temperature_layer_schedule:"))
        .collect();
    assert_eq!(rows.len(), 2, "{:?}", plan.unresolved);
    assert!(rows[0].contains("declared bed target 65 from /hot_plate_temp/0"));
    assert!(rows[0].contains("start target 60 from /hot_plate_temp_initial_layer/0"));
    assert!(rows[1].contains("declared nozzle target 215 from /nozzle_temperature/0"));
    assert!(rows[1].contains("start target 220 from /nozzle_temperature_initial_layer/0"));
    assert!(
        !plan
            .advisory
            .iter()
            .any(|s| s.starts_with("temperature_layer_schedule:"))
    );
    let (out, report) = checked(&plan);
    assert!(
        out.gcode
            .contains("\nPRINT_START BED=60 HOTEND=220 CHAMBER=0 EXTRUDER=0\n")
    );
    assert_eq!(
        report.native_process["temperature_conformance"]["state"],
        "declared_conformant"
    );
    assert_eq!(
        report.native_process["temperature_conformance"]["layer_schedule_differences"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(!report.complete);
    assert_eq!(
        report
            .unresolved
            .iter()
            .filter(|s| s.starts_with("temperature_layer_schedule:"))
            .count(),
        2
    );
    // The cool plate of the same edited profile keeps 45/45 for the bed, so
    // only the nozzle schedule blocks.
    let cool = l::prepare(
        &schedule,
        &machine(),
        &options(Some(l::PlateKind::Cool)),
        &limits,
    )
    .unwrap();
    let cool_rows: Vec<_> = cool
        .unresolved
        .iter()
        .filter(|s| s.starts_with("temperature_layer_schedule:"))
        .collect();
    assert_eq!(cool_rows.len(), 1);
    assert!(cool_rows[0].contains("declared nozzle target 215"));
    // With no plate kind nothing is read from the profile: the captured
    // reference arguments are carried and plate_kind_undeclared blocks.
    let undeclared = l::prepare(&schedule, &machine(), &options(None), &limits).unwrap();
    assert!(
        undeclared
            .startup_arguments
            .layer_schedule_differences
            .is_empty()
    );
    assert!(
        undeclared
            .unresolved
            .iter()
            .any(|s| s.starts_with("plate_kind_undeclared:"))
    );
}

#[test]
fn undeclared_plate_kind_carries_the_captured_arguments_and_blocks_selection() {
    let (w, plan) = prepared(None);
    let a = &plan.startup_arguments;
    assert_eq!(a.source, l::StartupArgumentSource::CapturedReference);
    assert_eq!(a.plate_kind, None);
    assert!(a.profile_pointers.is_empty());
    assert_eq!((a.bed_c, a.hotend_c, a.chamber_c), (45., 220., 0.));
    let blocker = plan
        .unresolved
        .iter()
        .find(|s| s.starts_with("plate_kind_undeclared:"))
        .expect("blocking plate_kind_undeclared row");
    assert!(blocker.contains("BED=45 HOTEND=220 CHAMBER=0"));
    assert!(blocker.contains("3dp-ayt"));
    assert!(
        !plan
            .advisory
            .iter()
            .any(|s| s.starts_with("plate_kind_undeclared:"))
    );
    // The package is produced, audited and persisted; it is never eligible.
    let (out, report) = checked(&plan);
    assert!(report.nominal_geometry_verified);
    assert!(!report.complete);
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.starts_with("plate_kind_undeclared:"))
    );
    assert_eq!(
        check(&report, "print_start_arguments")["state"],
        "captured_reference_carried_plate_kind_undeclared"
    );
    assert_eq!(
        report.native_process["temperature_conformance"]["state"],
        "declared_conformant"
    );
    let limits = d::Limits::default();
    fs::create_dir(w.0.join("print")).unwrap();
    let dir = w.0.join("print/0001-native");
    let published = l::publish(&dir, &plan, &out, &limits).unwrap();
    assert_eq!(published["selection_eligible"], false);
    let reopened = l::read_package(&dir, &limits).unwrap();
    assert_eq!(reopened.audit, report);
    assert!(
        reopened
            .execution
            .unresolved
            .iter()
            .any(|s| s.starts_with("plate_kind_undeclared:"))
    );
    let state = readiness::slice_readiness(&dir);
    assert_eq!(state["state"], "blocked");
    let machine_row = state["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "native_machine")
        .unwrap();
    assert_ne!(machine_row["ok"], true);
    assert!(
        machine_row["detail"]
            .as_str()
            .unwrap()
            .contains("plate_kind_undeclared:")
    );
    // A policy file without the field still parses (no default is invented).
    let mut policy = serde_json::to_value(&plan.options).unwrap();
    policy.as_object_mut().unwrap().remove("plate_kind");
    let parsed: l::ProcessOptions = serde_json::from_value(policy).unwrap();
    assert_eq!(parsed.plate_kind, None);
    assert_eq!(parsed, plan.options);
    let named: l::ProcessOptions =
        serde_json::from_value(json!({"deposition_feed_mm_s":30.,"travel_feed_mm_s":100.,
            "acceleration_mm_s2":1000.,"firmware_pressure_advance":0.034,
            "planner_pressure_compensation":false,"travel_clearance_mm":1.,"plate_kind":"hot"}))
        .unwrap();
    assert_eq!(named.plate_kind, Some(l::PlateKind::Hot));
}

#[test]
fn print_start_and_heater_targets_that_differ_from_the_declared_profile_are_blocked() {
    let (_w, plan) = prepared(Some(l::PlateKind::Hot));
    let (out, _) = checked(&plan);
    // PRINT_START BED= against the declared hot-plate profile.
    assert_eq!(
        planted(&plan, &out, "PRINT_START BED=60 ", "PRINT_START BED=45 "),
        "print_start_argument_mismatch"
    );
    assert_eq!(
        planted(&plan, &out, "HOTEND=220 ", "HOTEND=230 "),
        "print_start_argument_mismatch"
    );
    assert_eq!(
        planted(&plan, &out, "CHAMBER=0 EXTRUDER=0", "CHAMBER=40 EXTRUDER=0"),
        "print_start_argument_mismatch"
    );
    assert_eq!(
        planted(&plan, &out, "CHAMBER=0 EXTRUDER=0", "EXTRUDER=0"),
        "print_start_argument_mismatch"
    );
    // Explicit heater commands after PRINT_START must be the declared values.
    assert_eq!(
        planted(&plan, &out, "M140 S60\n", "M140 S45\n"),
        "temperature_mismatch"
    );
    assert_eq!(
        planted(&plan, &out, "M104 S220\n", "M104 S225\n"),
        "temperature_mismatch"
    );
    assert_eq!(
        planted(&plan, &out, "M141 S0\n", "M141 S35\n"),
        "temperature_mismatch"
    );
    // End-template targets are shutdown zeros.
    assert_eq!(
        planted(&plan, &out, "M140 S0\n", "M140 S60\n"),
        "temperature_mismatch"
    );
    // A tampered declaration against the exact emitted bytes is caught by the
    // standalone rule (the plan itself is refused by validate as usual).
    let mut tampered = plan.clone();
    tampered.startup_arguments.bed_c = 45.;
    assert_eq!(
        l::audit_temperatures(&tampered, out.gcode.as_bytes())
            .unwrap_err()
            .code,
        "print_start_argument_mismatch"
    );
    tampered.sha256 = tampered.content_hash().unwrap();
    assert_eq!(
        tampered.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
    // The declared profile itself is bound by hash: a changed material file
    // cannot feed different targets into a plan that names the old one.
    let (_c, cool) = prepared(Some(l::PlateKind::Cool));
    let (cool_out, _) = checked(&cool);
    assert_eq!(
        planted(
            &cool,
            &cool_out,
            "PRINT_START BED=45 ",
            "PRINT_START BED=60 "
        ),
        "print_start_argument_mismatch"
    );
}

#[test]
fn a_heater_command_before_print_start_is_blocked() {
    let (_w, plan) = prepared(Some(l::PlateKind::Hot));
    let (out, _) = checked(&plan);
    for command in ["M140 S60", "M104 S220", "M190 S60", "M109 S220", "M141 S0"] {
        assert_eq!(
            planted(
                &plan,
                &out,
                "PRINT_START BED=60",
                &format!("{command}\nPRINT_START BED=60")
            ),
            "temperature_before_print_start",
            "{command}"
        );
    }
    // Removing PRINT_START altogether leaves nothing to own the temperatures.
    let mut altered = out.clone();
    altered.gcode = altered.gcode.replacen(
        "PRINT_START BED=60 HOTEND=220 CHAMBER=0 EXTRUDER=0\n",
        "",
        1,
    );
    rebind(&mut altered);
    assert_eq!(
        l::audit_temperatures(&plan, altered.gcode.as_bytes())
            .unwrap_err()
            .code,
        "temperature_before_print_start"
    );
    assert!(
        l::audit(
            &plan,
            altered.gcode.as_bytes(),
            &altered.sidecar,
            &d::Limits::default()
        )
        .is_err()
    );
}

#[test]
fn macro_barriers_are_advisory_opaque_events_and_nothing_else_is_demoted() {
    let (_w, plan) = prepared(Some(l::PlateKind::Hot));
    let (out, report) = checked(&plan);
    // The macro text is in the file verbatim.
    assert!(
        out.gcode
            .contains("\nPRINT_START BED=60 HOTEND=220 CHAMBER=0 EXTRUDER=0\n")
    );
    assert!(out.gcode.contains("\nPRINT_END\n"));
    // Its runtime-effect barriers are opaque events with declared timing
    // uncertainty, and their rows are advisory on the plan and the audit.
    let (_, start) = plan
        .machine_actions
        .iter()
        .find(|(_, a)| a.command.starts_with("PRINT_START "))
        .unwrap();
    for barrier in ["G28", "Z_TILT_ADJUST"] {
        let effect = start
            .effects
            .iter()
            .find(|e| e.raw_command.as_deref() == Some(barrier))
            .unwrap_or_else(|| panic!("{barrier} effect"));
        assert!(matches!(&effect.kind, d::EventKind::Opaque { command, .. } if command == barrier));
        assert!(matches!(
            effect.timing,
            d::Timing::Barrier {
                duration_s: None,
                ..
            }
        ));
        assert!(effect.execution_uncertain);
        let reason = format!("Unresolved captured runtime macro/geometry effects: {barrier}");
        assert!(start.unresolved.contains(&reason));
        assert!(plan.advisory.contains(&reason));
        assert!(!plan.unresolved.contains(&reason));
        assert!(report.advisory.contains(&reason));
        assert!(!report.unresolved.contains(&reason));
    }
    assert!(
        plan.advisory
            .iter()
            .any(|s| s.contains("Box binary-extension"))
    );
    assert!(
        plan.advisory
            .iter()
            .any(|s| s.contains("PRINT_END has runtime"))
    );
    assert!(
        plan.advisory
            .iter()
            .any(|s| s.starts_with("Missing machine implementation:"))
    );
    assert_eq!(report.advisory, plan.advisory);
    // Exactly the macro family is advisory. Every blocking row on the
    // declared fixture is named here: the two unconditional pre-I10 rows and
    // the reference differences of default options (no fan, retraction or
    // z-hop policy, so feed/acceleration/reset cannot be qualified either,
    // and the body/terminal machine actions differ from the donor). Nothing
    // macro, thermal or plate-related blocks; nothing outside this set does.
    assert!(!plan.advisory.is_empty());
    for row in &plan.advisory {
        assert!(
            is_macro_row(row),
            "non-macro row demoted to advisory: {row}"
        );
    }
    for row in &report.unresolved {
        assert!(!is_macro_row(row), "macro row still blocking: {row}");
    }
    let expected: std::collections::BTreeSet<String> = [
        "material_process",
        "object_exclusion_execution",
        "reference_difference/fan_policy",
        "reference_difference/retraction_policy",
        "reference_difference/feed_policy",
        "reference_difference/acceleration_policy",
        "reference_difference/extrusion_reset_policy",
        "reference_difference/body_machine_actions",
        "reference_difference/terminal_body_actions",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(
        blocking_ids(&report.unresolved),
        expected,
        "blocking rows on the declared default-options fixture: {:?}",
        report.unresolved
    );
    assert!(!report.complete);
    for prefix in UNCONDITIONAL_BLOCKING_ROW_PREFIXES {
        assert!(report.unresolved.iter().any(|s| s.starts_with(prefix)));
        assert!(!report.advisory.iter().any(|s| s.starts_with(prefix)));
    }
    // The inventory travels with every audit report and matches the code.
    let severity = &report.native_process["fs03_row_severity"];
    assert_eq!(severity, &l::fs03_row_severity());
    let codes = |key: &str| {
        severity[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["code"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let blocking = codes("blocking");
    let advisory = codes("advisory");
    for code in [
        "geometry_mismatch",
        "state_reset",
        "out_of_bounds|reference_difference/motion_bounds",
        "print_start_argument_mismatch|temperature_mismatch|temperature_before_print_start",
        "plate_kind_undeclared",
        "material_process (bound)|object_exclusion_execution",
    ] {
        assert!(blocking.iter().any(|c| c == code), "{code} not blocking");
    }
    // The advisory table is explicit row prefixes, one per family; the
    // capture-integrity inventory findings are blocking.
    assert_eq!(advisory.len(), 11);
    for prefix in [
        "Unresolved captured runtime macro/geometry effects: ",
        "PRINT_END has runtime idle-timeout/offset/Box branches;",
        "Captured runtime inputs are explicit offline assumptions",
        "machine_inventory/unresolved_template_calls: ",
    ] {
        assert!(advisory.iter().any(|c| c == prefix), "{prefix}");
    }
    assert!(
        blocking
            .iter()
            .any(|c| c == "machine_inventory/inventory_findings")
    );
    assert!(blocking.iter().any(|c| c == "temperature_layer_schedule"));
    assert!(!advisory.iter().any(|c| c.contains("object_exclusion")));
    assert!(!advisory.iter().any(|c| c.contains("material_process")));
    assert!(!advisory.iter().any(|c| c.contains("inventory_findings")));
    // Every advisory row of the fixture belongs to a named family, and the
    // classifier is fail-closed on anything it does not name.
    for row in &plan.advisory {
        assert!(l::fs03_advisory_family(row).is_some(), "{row}");
    }
    for row in &report.unresolved {
        assert_eq!(l::fs03_advisory_family(row), None, "{row}");
    }
    for unnamed in [
        "Existing vendor firmware blocker",
        "machine_inventory/inventory_findings: {\"code\":\"inventory_budget_exceeded\"}",
        "unresolved captured runtime macro/geometry effects: G28",
    ] {
        assert_eq!(l::fs03_advisory_family(unnamed), None, "{unnamed}");
    }
    assert_eq!(l::FS03_BLOCKING_AUDIT.len(), blocking.len());
    assert_eq!(l::FS03_ADVISORY_ROWS.len(), advisory.len());
    // Editing the advisory list is still a plan change.
    let mut changed = plan.clone();
    changed.advisory.clear();
    changed.sha256 = changed.content_hash().unwrap();
    assert_eq!(
        changed.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
}

#[test]
fn reference_pin_is_an_input_with_the_reviewed_default() {
    let limits = d::Limits::default();
    let pin = l::ReferencePin::default();
    assert_eq!(pin.sha256, Q2_REFERENCE_SHA256);
    assert_eq!(pin.origin, l::ReferencePinOrigin::ReviewedDefault);
    let by_default = l::MachineProfile::captured_q2_pinned(&reference(), &pin, &limits).unwrap();
    let by_literal =
        l::MachineProfile::captured_q2(&reference(), Q2_REFERENCE_SHA256, &limits).unwrap();
    assert_eq!(by_default, by_literal);
    let declared = l::ReferencePin::declared(Q2_REFERENCE_SHA256);
    assert_eq!(declared.origin, l::ReferencePinOrigin::ProfileInput);
    assert_eq!(
        l::MachineProfile::captured_q2_pinned(&reference(), &declared, &limits).unwrap(),
        by_default
    );
    // A declared pin that does not match the file is stale; a pin that
    // matches a different file is a new configuration needing a reviewed
    // adapter, not a silently accepted reference.
    assert_eq!(
        l::MachineProfile::captured_q2_pinned(
            &reference(),
            &l::ReferencePin::declared(&"0".repeat(64)),
            &limits
        )
        .unwrap_err()
        .code,
        "stale_hash"
    );
    let other = crate_root().join("tests/fixtures/fslicer_deposition/prusa-designed-pins.gcode");
    let other_sha = evidence::digest_bytes(&fs::read(&other).unwrap());
    assert_ne!(other_sha, Q2_REFERENCE_SHA256);
    assert_eq!(
        l::MachineProfile::captured_q2_pinned(
            &other,
            &l::ReferencePin::declared(&other_sha),
            &limits
        )
        .unwrap_err()
        .code,
        "machine_mismatch"
    );
}

/// I10 acceptance (a) as it stands today. The real Q2 reference lowering with
/// the plate kind declared and the temperatures matching carries no macro,
/// thermal or plate row among its blocking rows: the FS03 gate state is
/// decided only by named operating/reference rows. READY (`complete`, record
/// `ok`, `3dp assess slice` pass) is NOT reached on either fixture, and this
/// test pins exactly why. With default options the donor's fan and
/// retraction policies are absent. With the bound operating policy (fans,
/// retraction, cooling: both then source-rule conformant) the donor's z-hop
/// is unimplemented (operating_policy/z_hop), the terminal actions/lift are
/// unqualified and the terminal body actions differ from the donor; the two
/// unconditional pre-I10 rows stay blocking. Readiness renders that list
/// verbatim, `doc validate` mirrors it, and `3dp gate render` still refuses a
/// lowering bundle (it is not a native attempt: no gate.txt, no draft). The
/// native attempt's gate, with these macro rows rendered as `[advisory]`
/// lines, is tests/lowering_fs03_gate.rs.
#[test]
fn declared_reference_lowering_blocks_only_on_named_operating_rows_and_the_print_gate_is_untouched()
{
    let limits = d::Limits::default();
    let thermal_markers = [
        "plate_kind_undeclared",
        "temperature_mismatch",
        "print_start_argument",
        "temperature_before",
    ];
    let allowed = |id: &str| {
        id == "material_process"
            || id == "object_exclusion_execution"
            || id.starts_with("operating_policy/")
            || id.starts_with("reference_difference/")
    };

    // (1) Default options, plate kind hot: published, blocked, not eligible;
    // the blocking rows are the named reference differences of a package
    // without fan/retraction policy plus the two unconditional rows.
    let (w, plan) = prepared(Some(l::PlateKind::Hot));
    let (out, report) = checked(&plan);
    assert!(!report.complete);
    let ids = blocking_ids(&report.unresolved);
    for id in &ids {
        assert!(allowed(id), "unexpected blocking row {id}");
    }
    for row in &report.unresolved {
        assert!(!is_macro_row(row), "macro row blocking: {row}");
        for marker in thermal_markers {
            assert!(!row.contains(marker), "thermal row blocking: {row}");
        }
    }
    fs::create_dir(w.0.join("print")).unwrap();
    let dir = w.0.join("print/0001-native");
    let published = l::publish(&dir, &plan, &out, &limits).unwrap();
    assert_eq!(published["selection_eligible"], false);
    let record: Value =
        serde_json::from_slice(&fs::read(dir.join("slice-record.json")).unwrap()).unwrap();
    assert_eq!(record["ok"], false);
    assert_eq!(record["gates"][0]["id"], "native_output");
    assert_eq!(record["gates"][0]["detail"], json!(report.unresolved));
    // The advisory rows and the declared arguments travel with the package.
    let audit: Value = serde_json::from_slice(&fs::read(dir.join("audit.json")).unwrap()).unwrap();
    assert_eq!(audit["complete"], false);
    assert_eq!(audit["unresolved"], json!(report.unresolved));
    assert_eq!(audit["advisory"], json!(report.advisory));
    assert!(
        audit["advisory"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap().contains("Z_TILT_ADJUST"))
    );
    assert_eq!(
        audit["native_process"]["temperature_conformance"]["declared"]["plate_kind"],
        "hot"
    );
    assert_eq!(
        audit["native_process"]["temperature_conformance"]["declared"]["bed_c"],
        60.
    );
    assert_eq!(
        audit["native_process"]["fs03_row_severity"],
        l::fs03_row_severity()
    );
    let execution: Value =
        serde_json::from_slice(&fs::read(dir.join("execution.json")).unwrap()).unwrap();
    assert_eq!(execution["startup_arguments"]["plate_kind"], "hot");
    assert_eq!(execution["startup_arguments"]["source"], "declared_profile");
    assert_eq!(
        execution["startup_arguments"]["material_id"],
        "example-polymer"
    );
    // Readiness renders exactly the blocking list; `3dp assess slice` agrees.
    let state = readiness::slice_readiness(&dir);
    let checks = state["checks"].as_array().unwrap();
    let row = |id: &str| checks.iter().find(|c| c["id"] == id).unwrap();
    assert_eq!(row("native_geometry")["ok"], true);
    let machine_row = row("native_machine");
    assert_ne!(machine_row["ok"], true);
    assert_eq!(machine_row["detail"], report.unresolved.join("; "));
    assert_eq!(state["state"], "blocked");
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(["assess", "slice"])
        .arg(&dir)
        .output()
        .unwrap();
    assert_ne!(output.status.code(), Some(0), "{output:?}");
    let payload: Value = serde_json::from_slice(&output.stdout).unwrap();
    // The 3dp/1 envelope merges the readiness result at its top level.
    assert_eq!(payload["ok"], false, "{payload}");
    assert_eq!(payload["state"], "blocked", "{payload}");
    let assessed_machine = payload["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "native_machine")
        .unwrap();
    assert_eq!(assessed_machine["detail"], report.unresolved.join("; "));
    // `doc validate` on the native bundle: geometry ok, machine not, the same
    // unresolved list.
    let validated = threedp_rs::docs_slice::validate(&dir.join("summary.json"), true).unwrap();
    assert_eq!(validated.gates[0]["id"], "native_geometry");
    assert_eq!(validated.gates[0]["ok"], true);
    assert_eq!(validated.gates[1]["id"], "native_machine");
    assert_eq!(validated.gates[1]["ok"], false);
    assert_eq!(validated.unresolved, report.unresolved);
    // The print gate: a lowering package is not routed to the native gate
    // path (no native-package.json, not a *-slice-native attempt) and the
    // slice-bundle path refuses its schema. No gate.txt, no draft.
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(["gate", "render"])
        .arg(dir.join("native.gcode"))
        .args(["--printer-filename", "fs03-thermal-0001.gcode", "--json"])
        .output()
        .unwrap();
    assert_ne!(output.status.code(), Some(0));
    let payload: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["error"]["code"], "wrong_schema", "{payload}");
    assert!(!dir.join("gate.txt").exists());
    assert!(!dir.join("authorisation.draft.json").exists());

    // (2) The bound operating policy (fans, retraction, cooling) with the
    // plate kind declared: fan and retraction rows become source-rule
    // conformant; what still blocks is the donor's z-hop (unimplemented),
    // the terminal actions/lift and the terminal body actions, plus the two
    // unconditional rows. Every blocking row is one of those by name.
    let (_w2, schedule) = one_wall();
    let d::ScheduleSource::Native { intent } = &schedule.source else {
        panic!("native source")
    };
    let machine = machine();
    let policy =
        l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
            .unwrap();
    let plan2 = l::prepare(
        &schedule,
        &machine,
        &l::ProcessOptions {
            operating_policy: Some(policy),
            retraction_mode: l::RetractionMode::PathBackedWipe,
            cooling_mode: l::CoolingMode::ProfileSlowdown,
            plate_kind: Some(l::PlateKind::Hot),
            ..l::ProcessOptions::default()
        },
        &limits,
    )
    .unwrap();
    let (out2, report2) = checked(&plan2);
    assert!(
        out2.gcode
            .contains("\nPRINT_START BED=60 HOTEND=220 CHAMBER=0 EXTRUDER=0\n")
    );
    eprintln!(
        "operating fixture blocking rows:\n{}",
        report2.unresolved.join("\n")
    );
    for key in ["fan_groups", "retraction"] {
        assert_eq!(
            report2.native_process["operating_conformance"][key]["state"],
            "source_rule_conformant"
        );
    }
    let ids2 = blocking_ids(&report2.unresolved);
    for id in &ids2 {
        assert!(allowed(id), "unexpected blocking row {id}");
    }
    for must in [
        "material_process",
        "object_exclusion_execution",
        "operating_policy/z_hop",
        "operating_policy/terminal_actions",
        "reference_difference/terminal_body_actions",
    ] {
        assert!(ids2.contains(must), "{must} missing: {ids2:?}");
    }
    for cleared in [
        "reference_difference/fan_policy",
        "reference_difference/retraction_policy",
    ] {
        assert!(
            !ids2.contains(cleared),
            "{cleared} still blocking: {ids2:?}"
        );
    }
    for row in &report2.unresolved {
        assert!(!is_macro_row(row), "macro row blocking: {row}");
        for marker in thermal_markers {
            assert!(!row.contains(marker), "thermal row blocking: {row}");
        }
    }
    assert!(!report2.complete);
    assert_eq!(
        report2.native_process["temperature_conformance"]["state"],
        "declared_conformant"
    );

    // (3) Without the plate kind the same package is blocked by
    // plate_kind_undeclared on top of the rows above, never eligible.
    let (w3, plan3) = prepared(None);
    let (out3, report3) = checked(&plan3);
    assert!(!report3.complete);
    let ids3 = blocking_ids(&report3.unresolved);
    assert!(ids3.contains("plate_kind_undeclared"));
    assert_eq!(
        ids3.iter()
            .filter(|id| *id != "plate_kind_undeclared")
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        ids
    );
    fs::create_dir(w3.0.join("print")).unwrap();
    let dir3 = w3.0.join("print/0001-native");
    let published3 = l::publish(&dir3, &plan3, &out3, &limits).unwrap();
    assert_eq!(published3["selection_eligible"], false);
    assert_eq!(readiness::slice_readiness(&dir3)["state"], "blocked");
}
