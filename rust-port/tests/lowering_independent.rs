//! Independent checks of the exact captured machine and emitted native commands.
//! These are offline software checks, never current firmware or physical proof.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use threedp_rs::{deposition as d, evidence, lowering as l, manufacturing as m};

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs03-independent-{}", uuid::Uuid::new_v4()));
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

fn one_wall(width: f64) -> (Workspace, d::ScheduledPlan) {
    let workspace = Workspace::new();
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
fn path_backed_wipe_reverses_a_corner_without_adding_model_material() {
    let (_workspace, base) = one_wall(0.42);
    let d::ScheduleSource::Native { intent } = &base.source else {
        panic!("native source")
    };
    let prototype = intent.paths.values().next().unwrap();
    let area = 0.42 * 0.2 - (1. - std::f64::consts::PI / 4.) * 0.04;
    let mut corner = prototype.clone();
    corner.id = "corner".into();
    corner.points = vec![
        d::PointMm([96., 96., 0.2]),
        d::PointMm([101., 96., 0.2]),
        d::PointMm([101., 96.6, 0.2]),
    ];
    corner.memberships = vec![vec![], vec![]];
    corner.desired_volume_mm3 = 5.6 * area;
    let mut next = prototype.clone();
    next.id = "next".into();
    next.points = vec![d::PointMm([103., 99., 0.2]), d::PointMm([103., 100., 0.2])];
    next.desired_volume_mm3 = area;
    let limits = d::Limits::default();
    let source = d::DepositionPlan::new(
        intent.manufacturing.single().unwrap(),
        BTreeMap::from([(corner.id.clone(), corner), (next.id.clone(), next)]),
        vec![],
        &limits,
    )
    .unwrap();
    let schedule =
        d::ScheduledPlan::from_native(&source, &["corner".into(), "next".into()], &limits).unwrap();
    let machine = machine();
    let options = l::ProcessOptions {
        operating_policy: Some(
            l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
                .unwrap(),
        ),
        retraction_mode: l::RetractionMode::PathBackedWipe,
        ..l::ProcessOptions::default()
    };
    let execution = l::prepare(&schedule, &machine, &options, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let all_wipes: Vec<_> = output
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Wipe)
        .collect();
    assert_eq!(all_wipes.len(), 3);
    let wipes: Vec<_> = all_wipes
        .iter()
        .copied()
        .filter(|c| c.origin.native_path.as_deref() == Some("corner"))
        .collect();
    let terminal = all_wipes
        .iter()
        .find(|c| c.origin.native_path.as_deref() == Some("next"))
        .unwrap();
    assert_eq!(terminal.event.spans[0].start.0, [103., 100., 0.2]);
    assert_eq!(terminal.event.spans[0].end.0, [103., 99., 0.2]);
    assert_eq!(terminal.event.volumes.desired_mm3, Some(0.));
    assert_eq!(terminal.event.volumes.deposited_command_mm3, Some(0.));
    // Two millimetres backwards crosses the corner: 0.6 mm down, 1.4 mm left.
    assert_eq!(wipes.len(), 2);
    let expected = [
        ([101., 96.6, 0.2], [101., 96., 0.2]),
        ([101., 96., 0.2], [99.6, 96., 0.2]),
    ];
    let mut wipe_filament = 0.;
    for (command, (start, end)) in wipes.iter().zip(expected) {
        assert_eq!(command.origin.native_path.as_deref(), Some("corner"));
        assert_eq!(command.event.volumes.desired_mm3, Some(0.));
        assert_eq!(command.event.volumes.deposited_command_mm3, Some(0.));
        assert_eq!(command.event.spans.len(), 1);
        let span = &command.event.spans[0];
        for axis in 0..3 {
            assert!((span.start.0[axis] - start[axis]).abs() < 1e-10);
            assert!((span.end.0[axis] - end[axis]).abs() < 1e-10);
        }
        wipe_filament += command.event.volumes.commanded_mm3.unwrap()
            / (std::f64::consts::PI * (1.75_f64 / 2.).powi(2));
    }
    assert!((wipe_filament + 0.76).abs() < 1e-10);
    let report = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &limits,
    )
    .unwrap();
    assert!(report.nominal_geometry_verified);
    assert!((report.desired_mm3 - 6.6 * area).abs() < 1e-10);
    assert!((report.deposited_command_mm3 - 0.98 * 6.6 * area).abs() < 1e-8);
    assert!(
        !report.complete,
        "wipe conformance cannot resolve firmware uncertainty"
    );
    assert!(report.simulated_delivered_mm3.is_none());
    let mut changed = execution.clone();
    let i = wipes[0].event_index;
    changed.events[i].spans[0].end.0[0] += 0.2;
    changed.sha256 = changed.content_hash().unwrap();
    assert!(
        changed.validate(&limits).is_err(),
        "rehashing must not authorize an altered wipe trajectory"
    );
}

#[test]
fn closed_wall_wipe_follows_ring_start_and_keeps_pre_cooling_feed() {
    let (_workspace, base) = one_wall(0.42);
    let d::ScheduleSource::Native { intent } = &base.source else {
        panic!("native source")
    };
    let prototype = intent.paths.values().next().unwrap();
    let area = 0.42 * 0.2 - (1. - std::f64::consts::PI / 4.) * 0.04;
    let mut ring = prototype.clone();
    ring.id = "closed-wall".into();
    ring.points = vec![
        d::PointMm([96., 96., 0.2]),
        d::PointMm([100., 96., 0.2]),
        d::PointMm([100., 93., 0.2]),
        d::PointMm([96., 93., 0.2]),
        d::PointMm([96., 96., 0.2]),
    ];
    ring.memberships = vec![vec![]; 4];
    ring.desired_volume_mm3 = 14. * area;
    let mut next = prototype.clone();
    next.id = "after-wall".into();
    next.points = vec![d::PointMm([102., 96., 0.2]), d::PointMm([104., 96., 0.2])];
    next.desired_volume_mm3 = 2. * area;
    let limits = d::Limits::default();
    let source = d::DepositionPlan::new(
        intent.manufacturing.single().unwrap(),
        BTreeMap::from([(ring.id.clone(), ring), (next.id.clone(), next)]),
        vec![],
        &limits,
    )
    .unwrap();
    let schedule = d::ScheduledPlan::from_native(
        &source,
        &["closed-wall".into(), "after-wall".into()],
        &limits,
    )
    .unwrap();
    let machine = machine();
    let options = l::ProcessOptions {
        deposition_feed_mm_s: 50.,
        operating_policy: Some(
            l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
                .unwrap(),
        ),
        retraction_mode: l::RetractionMode::PathBackedWipe,
        cooling_mode: l::CoolingMode::ProfileSlowdown,
        ..l::ProcessOptions::default()
    };
    let execution = l::prepare(&schedule, &machine, &options, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let all_wipes: Vec<_> = output
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Wipe)
        .collect();
    assert_eq!(all_wipes.len(), 2);
    let wipe: Vec<_> = all_wipes
        .iter()
        .copied()
        .filter(|c| c.origin.native_path.as_deref() == Some("closed-wall"))
        .collect();
    let terminal = all_wipes
        .iter()
        .find(|c| c.origin.native_path.as_deref() == Some("after-wall"))
        .unwrap();
    assert_eq!(terminal.event.spans[0].start.0, [104., 96., 0.2]);
    assert_eq!(terminal.event.spans[0].end.0, [102., 96., 0.2]);
    assert_eq!(terminal.event.feed_mm_s, Some(50.));
    assert_eq!(terminal.event.volumes.desired_mm3, Some(0.));
    assert_eq!(terminal.event.volumes.deposited_command_mm3, Some(0.));
    let last_deposition = output
        .sidecar
        .commands
        .iter()
        .rposition(|c| c.origin.phase == l::Phase::Deposition)
        .unwrap();
    let ending = output
        .sidecar
        .commands
        .iter()
        .position(|c| c.origin.phase == l::Phase::Ending)
        .unwrap();
    let final_controls = &output.sidecar.commands[last_deposition + 1..ending];
    assert_eq!(final_controls.len(), 7);
    assert_eq!(final_controls[0].origin.phase, l::Phase::ObjectBoundary);
    assert_eq!(final_controls[0].event.object_id.as_deref(), Some("model"));
    assert_eq!(
        final_controls[0].event.raw_command.as_deref(),
        Some(
            format!(
                "EXCLUDE_OBJECT_END NAME=fslicer_{}",
                evidence::digest_bytes(b"model")
            )
            .as_str()
        )
    );
    assert!(final_controls[0].event.spans.is_empty());
    assert_eq!(final_controls[0].event.volumes.commanded_mm3, Some(0.));
    let final_controls = &final_controls[1..];
    assert_eq!(final_controls[0].origin.phase, l::Phase::Wipe);
    assert_eq!(final_controls[1].origin.phase, l::Phase::Retract);
    for (control, line) in [(&final_controls[2], 5407), (&final_controls[3], 5408)] {
        assert_eq!(control.origin.phase, l::Phase::Lift);
        assert_eq!(control.origin.reference_line, Some(line));
        assert_eq!(control.event.volumes.commanded_mm3, Some(0.));
        assert_eq!(control.event.volumes.deposited_command_mm3, Some(0.));
    }
    assert_eq!(final_controls[2].event.raw_command.as_deref(), Some("G17"));
    assert_eq!(
        final_controls[3].event.raw_command.as_deref(),
        Some("G3 Z0.600 I1.217 J0.000 P1 F30000.000")
    );
    for (control, channel, line) in [(&final_controls[4], 0, 5410), (&final_controls[5], 2, 5411)] {
        assert_eq!(control.origin.phase, l::Phase::Cooling);
        assert_eq!(control.origin.reference_line, Some(line));
        assert_eq!(
            control.event.kind,
            d::EventKind::Fan {
                channel,
                fraction: 0.
            }
        );
        assert_eq!(
            control.event.raw_command.as_deref(),
            Some(format!("M106 P{channel} S0").as_str())
        );
        assert_eq!(control.event.timing, d::Timing::OrderedState);
        assert!(control.event.spans.is_empty());
        assert_eq!(control.event.volumes.commanded_mm3, Some(0.));
        assert_eq!(control.event.volumes.deposited_command_mm3, Some(0.));
    }
    let outstanding = final_controls
        .iter()
        .map(|c| c.event.volumes.commanded_mm3.unwrap_or(0.))
        .sum::<f64>()
        / (std::f64::consts::PI * (1.75_f64 / 2.).powi(2));
    assert!((outstanding + 0.8).abs() < 1e-9);
    assert_eq!(wipe.len(), 1);
    assert_eq!(wipe[0].event.spans[0].start.0, [96., 96., 0.2]);
    // The witnessed closed-loop rule follows the start of the ring, rather
    // than reversing its final segment toward [96,94]. The rectangle stays
    // below the frozen request's protected [98,102] square opening.
    assert_eq!(wipe[0].event.spans[0].end.0, [98., 96., 0.2]);
    assert_eq!(wipe[0].event.feed_mm_s, Some(50.));
    assert_eq!(wipe[0].event.volumes.deposited_command_mm3, Some(0.));
    for command in &output.sidecar.commands {
        if command.origin.phase == l::Phase::Deposition {
            assert_eq!(command.event.feed_mm_s, Some(20.));
        }
    }
    let report = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &limits,
    )
    .unwrap();
    assert!((report.deposited_command_mm3 - 0.98 * 16. * area).abs() < 1e-8);
    assert!(!report.complete);
    assert!(report.simulated_delivered_mm3.is_none());
    let mut forged = execution.clone();
    forged.events[wipe[0].event_index].feed_mm_s = Some(20.);
    forged.sha256 = forged.content_hash().unwrap();
    assert!(
        forged.validate(&limits).is_err(),
        "cooling cannot silently change wipe speed"
    );
}

#[test]
fn startup_uses_native_material_footprint_and_layer_count() {
    let (_workspace, schedule) = one_wall(0.42);
    let limits = d::Limits::default();
    let execution = l::prepare(
        &schedule,
        &machine(),
        &l::ProcessOptions::default(),
        &limits,
    )
    .unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let lines: Vec<_> = output.gcode.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.starts_with("PRINT_START "))
        .unwrap();
    let definitions: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("EXCLUDE_OBJECT_DEFINE "))
        .collect();
    assert_eq!(
        definitions.len(),
        1,
        "only the scheduled native model is printed"
    );
    let (index, definition) = definitions[0];
    assert!(
        index < start,
        "KAMP must see the native footprint before probing"
    );
    let polygon: Vec<[f64; 2]> =
        serde_json::from_str(definition.split_once("POLYGON=").unwrap().1.trim()).unwrap();
    assert!(polygon.len() >= 4);
    let lo = [0, 1].map(|axis| {
        polygon
            .iter()
            .map(|p| p[axis])
            .fold(f64::INFINITY, f64::min)
    });
    let hi = [0, 1].map(|axis| {
        polygon
            .iter()
            .map(|p| p[axis])
            .fold(f64::NEG_INFINITY, f64::max)
    });
    // Nominal deposited footprint of the 8 mm round-ended, 0.42 mm wide wall.
    assert!(lo[0] <= 95.79 + 1e-8 && hi[0] >= 104.21 - 1e-8);
    assert!(lo[1] <= 95.79 + 1e-8 && hi[1] >= 96.21 - 1e-8);
    assert_eq!(
        lines
            .iter()
            .filter(|s| s.starts_with("SET_PRINT_STATS_INFO TOTAL_LAYER="))
            .copied()
            .collect::<Vec<_>>(),
        vec!["SET_PRINT_STATS_INFO TOTAL_LAYER=1"]
    );
    assert!(
        !lines.iter().any(|line| line.starts_with("M73 ")),
        "donor progress is not native progress"
    );
    let report = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &limits,
    )
    .unwrap();
    assert!(
        !report.complete,
        "correct startup metadata does not resolve vendor firmware effects"
    );
}

#[test]
fn historical_machine_bounds_are_actual_capture_values_and_tampering_fails() {
    let profile = machine();
    assert_eq!(profile.motion_bounds().min.0, [-1., -1., -2.]);
    assert_eq!(profile.motion_bounds().max.0, [275., 295., 265.]);
    assert_eq!(profile.max_feed_mm_s(), 600.);
    assert_eq!(profile.max_z_feed_mm_s(), 20.);
    assert_eq!(profile.filament_diameter_mm(), 1.75);
    let mut forged = profile.clone();
    forged.capture["config"]["stepper_x"]["position_max"] = serde_json::json!("1000");
    assert!(forged.validate(&d::Limits::default()).is_err());
    let workspace = Workspace::new();
    let altered = workspace.0.join("reference.gcode");
    let mut bytes = fs::read(reference()).unwrap();
    bytes.extend_from_slice(b"; changed\n");
    fs::write(&altered, bytes).unwrap();
    assert!(
        l::MachineProfile::captured_q2(&altered, &profile.reference_sha256, &d::Limits::default())
            .is_err()
    );
}

#[test]
fn width_changes_update_native_command_volume_without_inventing_physical_delivery() {
    let limits = d::Limits::default();
    for width in [0.4, 0.6] {
        let (_workspace, schedule) = one_wall(width);
        let execution = l::prepare(
            &schedule,
            &machine(),
            &l::ProcessOptions::default(),
            &limits,
        )
        .unwrap();
        let native: Vec<_> = execution
            .events
            .iter()
            .zip(&execution.origins)
            .filter(|(_, origin)| origin.phase == l::Phase::Deposition)
            .map(|(event, _)| event)
            .collect();
        let expected = 8. * (width * 0.2 - (1. - std::f64::consts::PI / 4.) * 0.04);
        assert!(!native.is_empty());
        let desired: f64 = native.iter().map(|e| e.volumes.desired_mm3.unwrap()).sum();
        let commanded: f64 = native
            .iter()
            .map(|e| e.volumes.commanded_mm3.unwrap())
            .sum();
        assert!((desired - expected).abs() < 1e-10);
        assert!((commanded - 0.98 * expected).abs() < 1e-10);
        assert!(
            native
                .iter()
                .all(|e| e.volumes.simulated_delivered_mm3.is_none())
        );
        let output = l::emit(&execution, &limits).unwrap();
        let audit = l::audit(
            &execution,
            output.gcode.as_bytes(),
            &output.sidecar,
            &limits,
        )
        .unwrap();
        assert!(audit.nominal_geometry_verified);
        assert!(audit.simulated_delivered_mm3.is_none());
    }
}

#[test]
fn native_retraction_uses_bound_distance_threshold_without_changing_deposited_volume() {
    let (_workspace, base) = one_wall(0.42);
    let d::ScheduleSource::Native { intent } = &base.source else {
        panic!("native source")
    };
    let prototype = intent.paths.values().next().unwrap();
    let limits = d::Limits::default();
    let mut paths = BTreeMap::new();
    let mut order = Vec::new();
    // Two disconnected transitions straddle the bound 1 mm threshold. All
    // paths remain on the first plane, so layer-change policy cannot mask it.
    for (id, x0, x1) in [
        ("first", 96., 98.),
        ("short-gap", 98.999, 100.999),
        ("long-gap", 102., 103.),
    ] {
        let mut path = prototype.clone();
        path.id = id.into();
        path.points = vec![d::PointMm([x0, 96., 0.2]), d::PointMm([x1, 96., 0.2])];
        path.desired_volume_mm3 =
            (x1 - x0) * (0.42 * 0.2 - (1. - std::f64::consts::PI / 4.) * 0.04);
        order.push(path.id.clone());
        paths.insert(path.id.clone(), path);
    }
    let source = d::DepositionPlan::new(
        intent.manufacturing.single().unwrap(),
        paths,
        vec![],
        &limits,
    )
    .unwrap();
    let schedule = d::ScheduledPlan::from_native(&source, &order, &limits).unwrap();
    let machine = machine();
    let operating =
        l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
            .unwrap();
    assert_eq!(operating.retraction.minimum_xy_travel_mm, 1.);
    let options = l::ProcessOptions {
        operating_policy: Some(operating),
        ..l::ProcessOptions::default()
    };
    let execution = l::prepare(&schedule, &machine, &options, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let mut transitions = Vec::new();
    let mut signed_pair_e = 0.;
    for command in &output.sidecar.commands {
        if matches!(command.origin.phase, l::Phase::Retract | l::Phase::Recover) {
            transitions.push((
                command.origin.phase.clone(),
                command.origin.native_path.as_deref().unwrap(),
            ));
            let d::EventKind::Extruder {
                filament_delta_mm: Some(delta),
                ..
            } = command.event.kind
            else {
                panic!("extruder event")
            };
            signed_pair_e += delta;
            assert_eq!(delta.abs(), 0.8);
            assert_eq!(command.event.feed_mm_s, Some(30.));
            assert_eq!(command.event.volumes.deposited_command_mm3, Some(0.));
        }
    }
    assert_eq!(
        transitions,
        vec![
            (l::Phase::Retract, "first"),
            (l::Phase::Recover, "first"),
            (l::Phase::Retract, "long-gap"),
            (l::Phase::Recover, "long-gap"),
        ]
    );
    assert_eq!(signed_pair_e, 0.);
    let audit = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &limits,
    )
    .unwrap();
    let expected = 5. * (0.42 * 0.2 - (1. - std::f64::consts::PI / 4.) * 0.04);
    assert!((audit.desired_mm3 - expected).abs() < 1e-10);
    assert!((audit.deposited_command_mm3 - 0.98 * expected).abs() < 1e-8);
    assert!(audit.nominal_geometry_verified);
    assert!(audit.simulated_delivered_mm3.is_none());
}
