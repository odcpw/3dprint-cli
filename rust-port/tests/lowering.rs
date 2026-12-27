//! Software-only execution/emission regressions. Captured macros remain historical
//! evidence; analytic beads/supports below are not measured adhesion or gap proof.
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{deposition as d, evidence, lowering as l, manufacturing as m, readiness};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fs03-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn copy(source: &Path, dest: &Path) {
    fs::create_dir_all(dest).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let e = entry.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &dest.join(e.file_name()));
        } else {
            fs::copy(e.path(), dest.join(e.file_name())).unwrap();
        }
    }
}
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn machine() -> l::MachineProfile {
    l::MachineProfile::captured_q2(
        &root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap()
}
fn member(id: &str, a: f64, b: f64) -> d::FeatureMembership {
    d::FeatureMembership {
        feature_id: id.into(),
        start_fraction: a,
        end_fraction: b,
    }
}
fn setup() -> (Temp, d::ScheduledPlan) {
    setup_layout(false)
}
fn setup_layout(artwork: bool) -> (Temp, d::ScheduledPlan) {
    let temp = Temp::new();
    copy(&root().join("src/manufacturing/example"), &temp.0);
    let mut r: m::PlanRequest =
        serde_json::from_slice(&fs::read(temp.0.join("request.json")).unwrap()).unwrap();
    let repo = root().parent().unwrap().to_path_buf();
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
    let mut shift = m::IDENTITY;
    shift[0][3] = 100.;
    shift[1][3] = 100.;
    r.finished_target.geometry.part_to_plate = shift;
    r.objects[0].geometry.part_to_plate = shift;
    if let m::FeatureMapping::Direct { geometry, .. } = &mut r.features[0].mapping {
        geometry.part_to_plate = shift;
    }
    let feature = |id: &str, object: &str, geometry: m::Geometry, min, max| m::Feature {
        id: id.into(),
        object_id: object.into(),
        description: format!("Analytic {id} source selector"),
        lineage: vec!["authored-software-case".into()],
        mapping: m::FeatureMapping::Direct {
            geometry,
            selector: m::Selector::Bounds {
                min_mm: min,
                max_mm: max,
            },
        },
    };
    r.features.push(feature(
        "left",
        "model",
        r.objects[0].geometry.clone(),
        [-4., -4.1, 0.7],
        [0., -3.9, 0.8],
    ));
    r.features.push(feature(
        "right",
        "model",
        r.objects[0].geometry.clone(),
        [0., -4.1, 0.7],
        [4., -3.9, 0.8],
    ));
    r.features.push(feature(
        "contact",
        "model",
        r.objects[0].geometry.clone(),
        [-4., -4.1, 0.7],
        [4., -3.9, 0.8],
    ));
    fs::copy(
        root().join("tests/fixtures/fslicer_lowering/analytic-support.stl"),
        temp.0.join("pin.stl"),
    )
    .unwrap();
    let mut geometry = r.objects[0].geometry.clone();
    geometry.artifact = evidence::artifact(&temp.0.join("pin.stl")).unwrap();
    r.objects.push(m::ManufacturingObject {
        id: "pin".into(),
        instance_id: "pin-1".into(),
        role: m::ObjectRole::SacrificialPin,
        geometry: geometry.clone(),
        material_id: r.material.id.clone(),
        pin_contacts: vec![m::PinContact {
            model_feature: "contact".into(),
            pin_feature: "pin-top".into(),
            gap_mm: 0.2,
            removal_stage: m::AcceptanceStage::AfterRemoval,
        }],
    });
    r.features.push(feature(
        "pin-top",
        "pin",
        geometry,
        [-4., -4.1, 0.35],
        [4., -3.9, 0.37],
    ));
    if artwork {
        artwork_source(&temp.0, &mut r);
    }
    let frozen = m::freeze(&temp.0, r).unwrap();
    let path = |id: &str,
                object: &str,
                height: f64,
                z: f64,
                width: f64,
                x: f64,
                y: f64,
                ms: Vec<d::FeatureMembership>| {
        let area = height * (width - height) + std::f64::consts::PI * height * height / 4.;
        d::NativePath {
            id: id.into(),
            object_id: object.into(),
            material_id: "example-polymer".into(),
            tool: 0,
            role: if object == "pin" {
                d::ExtrusionRole::Support
            } else {
                d::ExtrusionRole::Model
            },
            stratum: d::Stratum {
                id: format!("{object}-{z}"),
                top_z_mm: z,
                height_mm: height,
            },
            points: vec![d::PointMm([x, y, z]), d::PointMm([x + 4., y, z])],
            bead: d::DesiredBead {
                width_mm: width,
                height_mm: height,
                cross_section: d::CrossSection::RoundedRectangle,
            },
            desired_volume_mm3: 4. * area,
            memberships: vec![ms],
        }
    };
    let paths = vec![
        path("base", "model", 0.2, 0.2, 0.4, 96., 96., vec![]),
        path("thin", "model", 0.12, 0.32, 0.4, 96., 96., vec![]),
        path(
            "support",
            "pin",
            0.16,
            0.36,
            0.4,
            96.,
            96.,
            vec![member("pin-top", 0., 1.)],
        ),
        path(
            "ramp-a",
            "model",
            0.2,
            0.76,
            0.4,
            96.,
            96.,
            vec![member("left", 0., 1.), member("contact", 0., 1.)],
        ),
        path(
            "ramp-b",
            "model",
            0.2,
            0.76,
            0.6,
            100.,
            96.,
            vec![member("right", 0., 1.), member("contact", 0., 1.)],
        ),
    ];
    let order = paths.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    let intent = d::DepositionPlan::new(
        &frozen,
        paths.into_iter().map(|p| (p.id.clone(), p)).collect(),
        vec![],
        &d::Limits::default(),
    )
    .unwrap();
    (
        temp,
        d::ScheduledPlan::from_native(&intent, &order, &d::Limits::default()).unwrap(),
    )
}
fn execution() -> (Temp, l::ExecutionPlan) {
    let (t, s) = setup();
    let p = l::prepare(
        &s,
        &machine(),
        &l::ProcessOptions::default(),
        &d::Limits::default(),
    )
    .unwrap();
    (t, p)
}

fn operating_execution() -> (Temp, l::ExecutionPlan) {
    let (t, s) = setup();
    let d::ScheduleSource::Native { intent } = &s.source else {
        panic!("native setup")
    };
    let machine = machine();
    let limits = d::Limits::default();
    let policy =
        l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine, &limits)
            .unwrap();
    assert_eq!(policy.retraction.length_mm, 0.8);
    assert_eq!(policy.retraction.retract_feed_mm_s, 30.);
    assert_eq!(policy.retraction.recover_feed_mm_s, 30.);
    assert_eq!(policy.retraction.minimum_xy_travel_mm, 1.);
    assert!(policy.retraction.on_layer_change);
    let options = l::ProcessOptions {
        operating_policy: Some(policy),
        ..l::ProcessOptions::default()
    };
    let p = l::prepare(&s, &machine, &options, &limits).unwrap();
    (t, p)
}

fn native_paths(s: &d::ScheduledPlan) -> Vec<d::NativePath> {
    let d::ScheduleSource::Native { intent } = &s.source else {
        panic!("native test source")
    };
    s.events
        .iter()
        .map(|e| intent.paths[&e.id].clone())
        .collect()
}

fn reschedule(s: &d::ScheduledPlan, paths: Vec<d::NativePath>) -> d::ScheduledPlan {
    let d::ScheduleSource::Native { intent } = &s.source else {
        panic!("native test source")
    };
    let order = paths.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    let intent = d::DepositionPlan::new(
        intent.manufacturing.single().unwrap(),
        paths.into_iter().map(|p| (p.id.clone(), p)).collect(),
        vec![],
        &d::Limits::default(),
    )
    .unwrap();
    d::ScheduledPlan::from_native(&intent, &order, &d::Limits::default()).unwrap()
}

fn recalculate_volume(path: &mut d::NativePath) {
    let b = &path.bead;
    let area = b.height_mm * (b.width_mm - b.height_mm)
        + std::f64::consts::PI * b.height_mm * b.height_mm / 4.;
    path.desired_volume_mm3 = path
        .points
        .windows(2)
        .map(|p| {
            (0..3)
                .map(|axis| (p[1].0[axis] - p[0].0[axis]).powi(2))
                .sum::<f64>()
                .sqrt()
        })
        .sum::<f64>()
        * area;
}

// Nominal path inputs isolate lowering rules. They do not claim that the source
// mesh contains the tall/cooling shapes, or qualify a physical print of them.
fn extra_path(s: &d::ScheduledPlan, id: &str, z: f64) -> d::NativePath {
    let mut p = native_paths(s)[0].clone();
    p.id = id.into();
    p.stratum.id = id.into();
    p.stratum.top_z_mm = z;
    p.points = vec![d::PointMm([96., 96., z]), d::PointMm([100., 96., z])];
    p.memberships = vec![vec![]];
    recalculate_volume(&mut p);
    p
}

fn with_operating(s: &d::ScheduledPlan, cooling: l::CoolingMode) -> l::ExecutionPlan {
    with_operating_feed(s, cooling, 30.)
}

fn with_operating_feed(
    s: &d::ScheduledPlan,
    cooling: l::CoolingMode,
    feed: f64,
) -> l::ExecutionPlan {
    let d::ScheduleSource::Native { intent } = &s.source else {
        panic!("native test source")
    };
    let m = machine();
    let limits = d::Limits::default();
    let policy =
        l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &m, &limits).unwrap();
    l::prepare(
        s,
        &m,
        &l::ProcessOptions {
            deposition_feed_mm_s: feed,
            operating_policy: Some(policy),
            retraction_mode: l::RetractionMode::PathBackedWipe,
            cooling_mode: cooling,
            ..Default::default()
        },
        &limits,
    )
    .unwrap()
}

fn analytic_cooling_path(s: &d::ScheduledPlan) -> d::NativePath {
    let mut long = extra_path(s, "analytic-cooling-time", 0.96);
    // Exactly 200 mm: 24 alternating 8 mm runs with 23 1/16 mm
    // connectors and a 6.5625 mm tail. The whole path is below the protected
    // opening at Y98, including the half-width bead envelope.
    long.points = vec![d::PointMm([96., 96., 0.96])];
    for i in 0..24 {
        let x = if i % 2 == 0 { 104. } else { 96. };
        let y = 96. + i as f64 * 0.0625;
        long.points.push(d::PointMm([x, y, 0.96]));
        if i != 23 {
            long.points.push(d::PointMm([x, y + 0.0625, 0.96]));
        }
    }
    long.points.push(d::PointMm([102.5625, 97.4375, 0.96]));
    long.memberships = vec![vec![]; long.points.len() - 1];
    recalculate_volume(&mut long);
    long
}

fn checked(p: &l::ExecutionPlan) -> (l::LoweredOutput, l::AuditReport) {
    let limits = d::Limits::default();
    let out = l::emit(p, &limits).unwrap();
    let report = l::audit(p, out.gcode.as_bytes(), &out.sidecar, &limits).unwrap();
    (out, report)
}

#[test]
fn different_object_heights_follow_bound_park_template() {
    let (_t, s) = setup();
    for (top, first_park, last_park, last_feed) in [
        (0.76, 3.76, 138., 600.),
        (129., 132., 132., 1200.),
        (254., 256., 256., 1200.),
    ] {
        let mut paths = native_paths(&s);
        if top > 0.76 {
            paths.push(extra_path(&s, "tall-nominal-command-case", top));
        }
        let p = l::prepare(
            &reschedule(&s, paths),
            &machine(),
            &Default::default(),
            &d::Limits::default(),
        )
        .unwrap();
        let (out, report) = checked(&p);
        let ends = out
            .sidecar
            .commands
            .iter()
            .filter(|c| c.origin.phase == l::Phase::Ending)
            .map(|c| out.gcode.lines().nth(c.line - 1).unwrap())
            .collect::<Vec<_>>();
        assert!(ends.contains(&format!("G0 Z{first_park} F600").as_str()));
        assert!(ends.contains(&format!("G1 Z{last_park} F{last_feed}").as_str()));
        let park = report.machine_comparison["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "ending")
            .unwrap();
        assert_eq!(park["state"], "source_rule_conformant");
        assert_eq!(park["qualification"]["native_top_z_mm"], top);
        assert_eq!(
            p.park_policy.effective_settings_sha256,
            "6b42be8b29ed452f59a41333f03a2de704fbc7d86b61ecc4a119eed3865e30e5"
        );
        check_bad(
            &p,
            out,
            &format!("G0 Z{first_park} F600"),
            &format!("G0 Z{} F600", first_park - 1.),
            "machine_difference",
        );
    }
}

#[test]
fn different_path_counts_preserve_per_travel_policy() {
    let (_t, s) = setup();
    for extra in [0, 2] {
        let mut paths = native_paths(&s);
        for i in 0..extra {
            paths.push(extra_path(&s, &format!("extra-{i}"), 0.96 + 0.2 * i as f64));
        }
        let p = with_operating(&reschedule(&s, paths), l::CoolingMode::Unchanged);
        let (out, report) = checked(&p);
        let rule = &report.native_process["operating_conformance"]["retraction"];
        assert_eq!(rule["state"], "source_rule_conformant");
        assert_eq!(rule["transitions"].as_array().unwrap().len(), 4 + extra);
        for c in rule["transitions"].as_array().unwrap() {
            assert_eq!(c["retraction_mm"], 0.8);
        }
        let evidence = report.machine_comparison["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "retraction_policy")
            .unwrap();
        assert_ne!(evidence["reference"], evidence["native"]);
        assert_eq!(evidence["state"], "source_rule_conformant");
        assert!(
            !report
                .unresolved
                .iter()
                .any(|s| s.starts_with("operating_policy/terminal_wipe:"))
        );
        assert_eq!(
            report.native_process["operating_conformance"]["terminal_retraction"]["state"],
            "source_rule_conformant"
        );
        check_bad(
            &p,
            out,
            "G1 E0.800000000 F1800.000000",
            "; removed recovery",
            "command_count",
        );
    }
}

#[test]
fn fan_policy_uses_verified_groups_not_equal_reference_z() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    let thin = paths.iter_mut().find(|p| p.id == "thin").unwrap();
    thin.stratum.top_z_mm = 0.34;
    thin.stratum.height_mm = 0.14;
    thin.bead.height_mm = 0.14;
    for point in &mut thin.points {
        point.0[2] = 0.34;
    }
    recalculate_volume(thin);
    let p = with_operating(&reschedule(&s, paths), l::CoolingMode::Unchanged);
    let (out, report) = checked(&p);
    let groups = report.native_process["operating_conformance"]["fan_groups"]["groups"]
        .as_array()
        .unwrap();
    assert_eq!(
        groups
            .iter()
            .map(|g| g["top_z_mm"].as_f64().unwrap())
            .collect::<Vec<_>>(),
        vec![0.2, 0.34, 0.36, 0.76]
    );
    assert_eq!(groups[0]["fans"]["0"], 0.);
    assert_eq!(groups[1]["fans"]["0"], 1.);
    assert_eq!(groups[2]["fans"]["2"], 0.);
    assert_eq!(groups[3]["fans"]["2"], 1.);
    let row = report.machine_comparison["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "fan_policy")
        .unwrap();
    assert_ne!(row["reference"], row["native"]);
    assert_eq!(row["state"], "source_rule_conformant");
    check_bad(
        &p,
        out.clone(),
        "M106 P2 S255.000000000",
        "M106 P3 S255.000000000",
        "fan_mismatch",
    );
    let mut shifted = out;
    let c = shifted
        .sidecar
        .commands
        .iter_mut()
        .find(|c| c.origin.phase == l::Phase::Deposition && c.event.layer == 2)
        .unwrap();
    c.event.layer = 3;
    rebind(&mut shifted);
    assert_eq!(
        l::audit(
            &p,
            shifted.gcode.as_bytes(),
            &shifted.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "subspan_mismatch"
    );
}

#[test]
fn wipe_crosses_width_and_feature_boundary_without_deposition() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    let right = paths.iter_mut().find(|p| p.id == "ramp-b").unwrap();
    right.points[1].0[0] = 100.6;
    recalculate_volume(right);
    paths.push(extra_path(&s, "after-ramp", 0.96));
    let p = with_operating(&reschedule(&s, paths), l::CoolingMode::Unchanged);
    let (out, report) = checked(&p);
    let wipe = out
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Wipe && c.event.layer == 4)
        .collect::<Vec<_>>();
    assert_eq!(wipe.len(), 2);
    assert_eq!(wipe[0].origin.native_path.as_deref(), Some("ramp-b"));
    assert_eq!(wipe[1].origin.native_path.as_deref(), Some("ramp-a"));
    assert_eq!(wipe[0].event.spans[0].end, d::PointMm([100., 96., 0.76]));
    assert!((wipe[1].event.spans[0].end.0[0] - 98.6).abs() < 1e-12);
    let mut moving_e = 0.;
    for (c, feature, width) in [(wipe[0], "right", 0.6), (wipe[1], "left", 0.4)] {
        assert_eq!(c.event.profile.width.as_ref().unwrap().value_mm, width);
        assert!(
            c.event.spans[0]
                .memberships
                .iter()
                .any(|m| m.feature_id == feature
                    && (m.start_fraction - 0.).abs() < 1e-12
                    && (m.end_fraction - 1.).abs() < 1e-12)
        );
        assert_eq!(c.event.volumes.desired_mm3, Some(0.));
        assert_eq!(c.event.volumes.deposited_command_mm3, Some(0.));
        assert_eq!(c.event.volumes.simulated_delivered_mm3, None);
        let raw = out.gcode.lines().nth(c.line - 1).unwrap();
        moving_e += raw
            .split_whitespace()
            .find_map(|w| w.strip_prefix('E'))
            .unwrap()
            .parse::<f64>()
            .unwrap();
    }
    assert!((moving_e + 0.76).abs() < 1e-12);
    assert!((0.98 * report.desired_mm3 - report.deposited_command_mm3).abs() < 1e-8);
    let raw = out.gcode.lines().nth(wipe[0].line - 1).unwrap().to_owned();
    check_bad(
        &p,
        out.clone(),
        &raw,
        &raw.replace(" E-", " E"),
        "wipe_extrusion",
    );
    check_bad(
        &p,
        out.clone(),
        &raw,
        &raw.replace("X100.000000", "X99.900000"),
        "geometry_mismatch",
    );
    let mut lost = out;
    let c = lost
        .sidecar
        .commands
        .iter_mut()
        .find(|c| c.origin.phase == l::Phase::Wipe && c.event.layer == 4)
        .unwrap();
    c.event.spans[0].memberships[0].feature_id = "left".into();
    rebind(&mut lost);
    assert_eq!(
        l::audit(
            &p,
            lost.gcode.as_bytes(),
            &lost.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "subspan_mismatch"
    );
}

#[test]
fn terminal_open_and_closed_wipes_keep_pre_cooling_feed_and_separate_ending_extrusion() {
    let (_t, s) = setup();
    for closed in [false, true] {
        let mut paths = native_paths(&s);
        let mut last = extra_path(&s, "final-wall", 0.96);
        last.points = if closed {
            vec![
                d::PointMm([96., 96., 0.96]),
                d::PointMm([100., 96., 0.96]),
                d::PointMm([100., 97., 0.96]),
                d::PointMm([96., 97., 0.96]),
                d::PointMm([96., 96., 0.96]),
            ]
        } else {
            vec![
                d::PointMm([96., 96., 0.96]),
                d::PointMm([101., 96., 0.96]),
                d::PointMm([101., 96.6, 0.96]),
            ]
        };
        last.memberships = vec![vec![]; last.points.len() - 1];
        recalculate_volume(&mut last);
        paths.push(last);
        let p = with_operating_feed(&reschedule(&s, paths), l::CoolingMode::ProfileSlowdown, 50.);
        let (out, report) = checked(&p);
        let last_deposit = out
            .sidecar
            .commands
            .iter()
            .rposition(|c| c.origin.phase == l::Phase::Deposition)
            .unwrap();
        let terminal = out.sidecar.commands[last_deposit + 1..]
            .iter()
            .take_while(|c| c.origin.phase != l::Phase::Ending)
            .collect::<Vec<_>>();
        assert_eq!(terminal.len(), if closed { 7 } else { 8 });
        assert_eq!(terminal[0].origin.phase, l::Phase::ObjectBoundary);
        assert!(
            terminal[0]
                .event
                .raw_command
                .as_ref()
                .unwrap()
                .starts_with("EXCLUDE_OBJECT_END NAME=fslicer_")
        );
        assert_eq!(terminal[0].event.volumes.commanded_mm3, Some(0.));
        let retraction = &terminal[1..terminal.len() - 4];
        for (c, line) in terminal[terminal.len() - 4..terminal.len() - 2]
            .iter()
            .zip([5407, 5408])
        {
            assert_eq!(c.origin.phase, l::Phase::Lift);
            assert_eq!(c.origin.reference_line, Some(line));
            assert_eq!(c.event.volumes.commanded_mm3, Some(0.));
        }
        for (c, channel) in terminal[terminal.len() - 2..].iter().zip([0, 2]) {
            assert_eq!(c.origin.phase, l::Phase::Cooling);
            assert_eq!(
                c.event.kind,
                d::EventKind::Fan {
                    channel,
                    fraction: 0.
                }
            );
        }
        let wipes = &retraction[..retraction.len() - 1];
        let ends = if closed {
            vec![[98., 96., 0.96]]
        } else {
            vec![[101., 96., 0.96], [99.6, 96., 0.96]]
        };
        let mut wipe_length = 0.;
        let mut wipe_e = 0.;
        for (c, expected_end) in wipes.iter().zip(ends) {
            assert_eq!(c.origin.phase, l::Phase::Wipe);
            assert_eq!(c.origin.native_path.as_deref(), Some("final-wall"));
            assert_eq!(c.event.feed_mm_s, Some(50.));
            let span = &c.event.spans[0];
            for (axis, wanted) in expected_end.iter().enumerate() {
                assert!((span.end.0[axis] - wanted).abs() < 1e-10);
            }
            wipe_length += (span.end.0[0] - span.start.0[0]).hypot(span.end.0[1] - span.start.0[1]);
            let raw = out.gcode.lines().nth(c.line - 1).unwrap();
            wipe_e += raw
                .split_whitespace()
                .find_map(|w| w.strip_prefix('E'))
                .unwrap()
                .parse::<f64>()
                .unwrap();
            assert_eq!(c.event.volumes.desired_mm3, Some(0.));
            assert_eq!(c.event.volumes.deposited_command_mm3, Some(0.));
            assert_eq!(c.event.volumes.simulated_delivered_mm3, None);
            assert_eq!(c.event.timing, d::Timing::Motion { duration_s: None });
        }
        assert!((wipe_length - 2.).abs() < 1e-10);
        assert!((wipe_e + 0.76).abs() < 1e-12);
        let remainder = retraction.last().unwrap();
        assert_eq!(remainder.origin.phase, l::Phase::Retract);
        assert_eq!(
            out.gcode.lines().nth(remainder.line - 1).unwrap(),
            "G1 E-0.040000000 F1800.000000"
        );
        assert!(
            out.sidecar.commands[last_deposit + 1..]
                .iter()
                .all(|c| c.origin.phase != l::Phase::Recover)
        );
        assert!(
            out.sidecar
                .commands
                .iter()
                .filter(|c| c.origin.phase == l::Phase::Deposition && c.event.layer == 5)
                .all(|c| c.event.feed_mm_s == Some(20.))
        );
        let row = &report.native_process["operating_conformance"]["terminal_retraction"];
        assert_eq!(row["state"], "source_rule_conformant");
        assert_eq!(
            row["wipe_direction"],
            if closed {
                "closed_forward"
            } else {
                "open_backward"
            }
        );
        assert_eq!(row["moving_retraction_mm"], 0.76);
        assert!((row["stationary_retraction_mm"].as_f64().unwrap() - 0.04).abs() < 1e-12);
        assert_eq!(row["outstanding_filament_mm"], 0.8);
        assert_eq!(
            report.native_process["terminal_outstanding_filament_mm"],
            0.8
        );
        assert_eq!(
            report.native_process["retraction_count"].as_u64().unwrap(),
            report.native_process["recovery_count"].as_u64().unwrap() + 1
        );
        let ending = report.native_process["end_template_extrusion_commands"]
            .as_array()
            .unwrap();
        assert_eq!(ending.len(), 1);
        assert_eq!(ending[0]["command"], "G1 E-3 F1800");
        assert_eq!(ending[0]["reference_line"], 5422);
        assert!(ending[0]["line"].as_u64().unwrap() > remainder.line as u64);
        assert!((0.98 * report.desired_mm3 - report.deposited_command_mm3).abs() < 1e-8);
        let before = s
            .events
            .iter()
            .map(|e| e.volumes.desired_mm3.unwrap())
            .sum::<f64>();
        let area = 0.2 * (0.4 - 0.2) + std::f64::consts::PI * 0.2 * 0.2 / 4.;
        let expected = before + if closed { 10. * area } else { 5.6 * area };
        assert!((report.desired_mm3 - expected).abs() < 1e-10);
        assert!((report.deposited_command_mm3 - 0.98 * expected).abs() < 1e-8);
        assert!(
            !report
                .unresolved
                .iter()
                .any(|s| s.starts_with("operating_policy/terminal_wipe:"))
        );
        assert!(report.unresolved.iter().any(
            |s| s.starts_with("operating_policy/terminal_actions:") && s.contains("5407-5408")
        ));
        assert!(!report.complete);
    }
}

#[test]
fn terminal_wipe_crosses_local_profile_and_feature_boundary() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    let right = paths.iter_mut().find(|p| p.id == "ramp-b").unwrap();
    right.points[1].0[0] = 100.6;
    recalculate_volume(right);
    let p = with_operating(&reschedule(&s, paths), l::CoolingMode::Unchanged);
    let (out, report) = checked(&p);
    let last = out
        .sidecar
        .commands
        .iter()
        .rposition(|c| c.origin.phase == l::Phase::Deposition)
        .unwrap();
    let wipes = out.sidecar.commands[last + 1..]
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Wipe)
        .collect::<Vec<_>>();
    assert_eq!(wipes.len(), 2);
    for (c, path, span, width, feature, end) in [
        (wipes[0], "ramp-b", 0, 0.6, "right", 100.),
        (wipes[1], "ramp-a", 0, 0.4, "left", 98.6),
    ] {
        assert_eq!(c.origin.native_path.as_deref(), Some(path));
        assert_eq!(c.origin.native_span, Some(span));
        assert_eq!(c.event.profile.width.as_ref().unwrap().value_mm, width);
        assert!((c.event.spans[0].end.0[0] - end).abs() < 1e-12);
        assert!(
            c.event.spans[0]
                .memberships
                .iter()
                .any(|m| m.feature_id == feature
                    && (m.start_fraction - 0.).abs() < 1e-12
                    && (m.end_fraction - 1.).abs() < 1e-12)
        );
    }
    let row = &report.native_process["operating_conformance"]["terminal_retraction"];
    assert_eq!(row["state"], "source_rule_conformant");
    assert!((row["history_mm"].as_f64().unwrap() - 4.6).abs() < 1e-12);
    assert_eq!(row["wipe_events"].as_array().unwrap().len(), 2);
    assert_eq!(row["reference_sha256"], p.machine.reference_sha256);
    let mut forged = p.clone();
    forged.events[wipes[0].event_index].spans[0].memberships[0].feature_id = "left".into();
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
}

#[test]
fn terminal_wipe_tampering_and_automatic_recovery_are_rejected() {
    let (_t, s) = setup();
    let p = with_operating(&s, l::CoolingMode::Unchanged);
    let (out, _) = checked(&p);
    let last = out
        .sidecar
        .commands
        .iter()
        .rposition(|c| c.origin.phase == l::Phase::Deposition)
        .unwrap();
    assert_eq!(
        out.sidecar.commands[last + 1].origin.phase,
        l::Phase::ObjectBoundary
    );
    let wipe = &out.sidecar.commands[last + 2];
    let remainder = &out.sidecar.commands[last + 3];
    assert_eq!(wipe.origin.phase, l::Phase::Wipe);
    assert_eq!(remainder.origin.phase, l::Phase::Retract);
    let raw = out.gcode.lines().nth(wipe.line - 1).unwrap();
    let edits = [
        (
            wipe.line,
            raw.replace("X102.000000", "X102.100000"),
            "geometry_mismatch",
        ),
        (
            wipe.line,
            raw.replace("F1800.000000", "F1200.000000"),
            "feed_mismatch",
        ),
        (
            wipe.line,
            raw.replace("E-0.760000000", "E-0.700000000"),
            "wipe_extrusion",
        ),
        (wipe.line, "; missing terminal wipe".into(), "command_count"),
        (
            remainder.line,
            "G1 E-0.050000000 F1800.000000".into(),
            "retraction_mismatch",
        ),
        (
            remainder.line,
            "; missing terminal remainder".into(),
            "command_count",
        ),
        (
            remainder.line,
            "G1 E0.800000000 F1800.000000".into(),
            "retraction_mismatch",
        ),
        (
            remainder.line,
            "G1 E-0.040000000 F1800.000000\nG1 E0.800000000 F1800.000000".into(),
            "command_count",
        ),
    ];
    for (line, replacement, code) in edits {
        let mut changed = out.clone();
        let mut lines = changed.gcode.lines().map(str::to_owned).collect::<Vec<_>>();
        assert_ne!(lines[line - 1], replacement);
        lines[line - 1] = replacement;
        changed.gcode = lines.join("\n") + "\n";
        rebind(&mut changed);
        assert_eq!(
            l::audit(
                &p,
                changed.gcode.as_bytes(),
                &changed.sidecar,
                &d::Limits::default()
            )
            .unwrap_err()
            .code,
            code
        );
    }
    let mut forged = p.clone();
    forged.events[wipe.event_index].spans[0].end.0[0] += 0.1;
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
}

#[test]
fn terminal_fans_follow_remainder_and_bind_captured_channel_sources() {
    let (_t, s) = setup();
    let p = with_operating_feed(&s, l::CoolingMode::Unchanged, 50.);
    let (out, report) = checked(&p);
    let ending = out
        .sidecar
        .commands
        .iter()
        .position(|c| c.origin.phase == l::Phase::Ending)
        .unwrap();
    assert_eq!(
        out.sidecar.commands[ending - 5].origin.phase,
        l::Phase::Retract
    );
    let conformance = &report.native_process["operating_conformance"];
    assert_eq!(
        conformance["terminal_retraction"]["state"],
        "source_rule_conformant"
    );
    assert_eq!(
        conformance["terminal_retraction"]["feed_cap_applied"],
        false
    );
    assert_eq!(
        conformance["terminal_retraction"]["outstanding_filament_mm"],
        0.8
    );
    let shutdown = &conformance["terminal_shutdown"];
    assert_eq!(shutdown["state"], "source_rule_conformant");
    assert_eq!(shutdown["reference_sha256"], p.machine.reference_sha256);
    assert_eq!(shutdown["snapshot_sha256"], p.machine.snapshot_sha256);
    let body = p.machine.capture["config"]["gcode_macro M106"]["gcode"]
        .as_str()
        .unwrap();
    assert_eq!(
        shutdown["macro_sha256"],
        evidence::digest_bytes(body.as_bytes())
    );
    assert_eq!(shutdown["default_channel_line"], 2);
    assert_eq!(shutdown["commands"].as_array().unwrap().len(), 2);
    for (offset, (channel, target, condition_line, effect_line)) in [
        (0, "fan_generic cooling_fan", 12, 14),
        (2, "fan_generic auxiliary_cooling_fan", 4, 6),
    ]
    .into_iter()
    .enumerate()
    {
        let c = &out.sidecar.commands[ending - 2 + offset];
        let row = &shutdown["commands"][offset];
        assert_eq!(c.origin.phase, l::Phase::Cooling);
        assert_eq!(c.origin.reference_line, Some(5410 + offset));
        // Read the actual bytes separately from either production parser.
        let raw = out.gcode.lines().nth(c.line - 1).unwrap();
        let mut words = raw.split_whitespace();
        assert_eq!(words.next(), Some("M106"));
        let args = words
            .map(|w| (w.chars().next().unwrap(), w[1..].parse::<f64>().unwrap()))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(args.len(), 2);
        assert_eq!(args[&'P'], f64::from(channel));
        assert_eq!(args[&'S'], 0.);
        assert_eq!(
            c.event.kind,
            d::EventKind::Fan {
                channel,
                fraction: 0.
            }
        );
        assert_eq!(c.event.timing, d::Timing::OrderedState);
        assert_eq!(c.event.volumes.desired_mm3, Some(0.));
        assert_eq!(c.event.volumes.commanded_mm3, Some(0.));
        assert_eq!(c.event.volumes.deposited_command_mm3, Some(0.));
        assert_eq!(c.event.volumes.simulated_delivered_mm3, None);
        assert!(c.event.spans.is_empty());
        assert!(
            c.event
                .diagnostics
                .iter()
                .any(|s| s.contains("spin-down duration") && s.contains("unknown"))
        );
        assert_eq!(row["line"], c.line);
        assert_eq!(row["command"], raw);
        assert_eq!(row["channel"], channel);
        assert_eq!(row["fraction"], 0.);
        assert_eq!(row["target_section"], target);
        assert_eq!(row["condition_line"], condition_line);
        assert_eq!(row["effect_line"], effect_line);
        assert_eq!(
            row["condition"],
            body.lines().nth(condition_line - 1).unwrap()
        );
        assert_eq!(row["effect"], body.lines().nth(effect_line - 1).unwrap());
        assert_eq!(
            row["reference_command"],
            p.machine
                .reference_gcode
                .lines()
                .nth(5409 + offset)
                .unwrap()
        );
        let action = &p
            .machine_actions
            .iter()
            .find(|(i, _)| *i == c.event_index)
            .unwrap()
            .1;
        assert_eq!(
            action.source_sections["gcode_macro M106"],
            shutdown["macro_sha256"].as_str().unwrap()
        );
        assert!(action.unresolved.is_empty());
        assert_eq!(action.effects.len(), 1);
        assert_eq!(action.effects[0].kind, c.event.kind);
    }
    assert_eq!(
        report.machine_comparison["terminal_shutdown_conformance"],
        *shutdown
    );
    assert!((0.98 * report.desired_mm3 - report.deposited_command_mm3).abs() < 1e-8);
    assert!(report.unresolved.iter().any(|s| s.contains("5407-5408")));
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.starts_with("reference_difference/terminal_body_actions:"))
    );
    assert!(!report.complete);
}

#[test]
fn terminal_spiral_uses_native_post_wipe_frame_and_rounded_endpoint() {
    let (t, s) = setup();
    for z in [0.96, 0.9604] {
        let mut paths = native_paths(&s);
        let mut last = extra_path(&s, "spiral-frame", z);
        last.points = vec![
            d::PointMm([96.12345649, 96.65432149, z]),
            d::PointMm([101.23456749, 96.65432149, z]),
        ];
        recalculate_volume(&mut last);
        paths.push(last);
        let p = with_operating_feed(&reschedule(&s, paths), l::CoolingMode::Unchanged, 50.);
        let (out, report) = checked(&p);
        let declaration = p.terminal_lift.as_ref().unwrap();
        assert_eq!(declaration.start_mm.0, [99.234567, 96.654321, z]);
        assert_eq!(declaration.nominal_z_mm, z);
        assert_eq!(declaration.already_lifted_mm, 0.);
        let formula = 0.4 / (2. * std::f64::consts::PI * (3_f64.to_radians()).atan());
        assert!((declaration.radius_unrounded_mm - formula).abs() < 1e-14);
        assert_eq!(declaration.radius_mm, 1.217);
        let pair = out
            .sidecar
            .commands
            .iter()
            .filter(|c| c.origin.phase == l::Phase::Lift)
            .collect::<Vec<_>>();
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[0].origin.reference_line, Some(5407));
        assert_eq!(pair[1].origin.reference_line, Some(5408));
        assert_eq!(pair[1].event_index, pair[0].event_index + 1);
        assert_eq!(
            out.sidecar.commands[pair[0].event_index - 1].origin.phase,
            l::Phase::Retract
        );
        assert_eq!(
            out.sidecar.commands[pair[1].event_index + 1].origin.phase,
            l::Phase::Cooling
        );
        assert_eq!(out.gcode.lines().nth(pair[0].line - 1), Some("G17"));
        assert_eq!(
            out.gcode.lines().nth(pair[1].line - 1),
            Some("G3 Z1.360 I1.217 J0.000 P1 F30000.000")
        );
        let arc = &pair[1].event;
        assert_eq!(arc.object_id.as_deref(), Some("model"));
        assert_eq!(pair[1].origin.native_path.as_deref(), Some("spiral-frame"));
        assert_eq!(arc.feed_mm_s, Some(500.));
        assert_eq!(arc.timing, d::Timing::Motion { duration_s: None });
        assert!(arc.execution_uncertain);
        assert_eq!(arc.spans.first().unwrap().start, declaration.start_mm);
        assert_eq!(
            arc.spans.last().unwrap().end.0,
            [99.234567, 96.654321, 1.36]
        );
        assert_eq!(declaration.end_mm, arc.spans.last().unwrap().end);
        assert_eq!(arc.spans.len(), 80);
        let center = [99.234567 + 1.217, 96.654321];
        for span in &arc.spans {
            assert!(
                ((span.end.0[0] - center[0]).hypot(span.end.0[1] - center[1]) - 1.217).abs()
                    < 1e-10
            );
            assert!(span.end.0[2] >= span.start.0[2]);
            assert_eq!(span.volumes.commanded_mm3, Some(0.));
            assert_eq!(span.volumes.deposited_command_mm3, Some(0.));
            assert!(span.memberships.is_empty());
        }
        for c in &pair {
            assert_eq!(c.event.source_line, None);
            assert_eq!(c.event.volumes.desired_mm3, Some(0.));
            assert_eq!(c.event.volumes.commanded_mm3, Some(0.));
            assert_eq!(c.event.volumes.deposited_command_mm3, Some(0.));
            assert_eq!(c.event.volumes.simulated_delivered_mm3, None);
        }
        let lift = &report.native_process["terminal_lift"];
        assert_eq!(lift["state"], "source_rule_conformant");
        assert_eq!(lift["feed_state"], "unresolved_execution_feed_limit");
        assert_eq!(lift["requested_feed_mm_s"], 500.);
        assert_eq!(lift["captured_max_z_feed_mm_s"], 20.);
        assert!(lift["ideal_z_component_mm_s"].as_f64().unwrap() > 26.);
        assert!(lift["executed_feed_mm_s"].is_null() && lift["duration_s"].is_null());
        assert!((lift["actual_rounded_increment_mm"].as_f64().unwrap() - (1.36 - z)).abs() < 1e-12);
        assert!(lift["chord_error_mm"].as_f64().unwrap() <= 0.001);
        assert_eq!(lift["arc_line"], pair[1].line);
        assert_eq!(lift["plane_line"], pair[0].line);
        assert_eq!(
            lift["source"]["source_sha256"]["GCodeWriter.cpp"],
            "92e2d17867966f82b273d6d32d4403658e36b16355bc7e9c4730815ba10ebd1f"
        );
        assert_eq!(
            report.native_process["terminal_outstanding_filament_mm"],
            0.8
        );
        assert!((0.98 * report.desired_mm3 - report.deposited_command_mm3).abs() < 1e-8);
        assert!(
            out.sidecar.commands[pair[0].event_index..]
                .iter()
                .all(|c| c.origin.phase != l::Phase::Recover)
        );
        let end_retract = report.native_process["end_template_extrusion_commands"]
            .as_array()
            .unwrap();
        assert_eq!(end_retract.len(), 1);
        assert_eq!(end_retract[0]["command"], "G1 E-3 F1800");
        let park = out
            .sidecar
            .commands
            .iter()
            .find(|c| c.origin.reference_line == Some(5424))
            .unwrap();
        let park_z = out
            .gcode
            .lines()
            .nth(park.line - 1)
            .unwrap()
            .split_whitespace()
            .find_map(|w| w.strip_prefix('Z'))
            .unwrap()
            .parse::<f64>()
            .unwrap();
        assert!((park_z - (z + 3.)).abs() < 1e-9);
        for blocker in [
            "operating_policy/z_hop:",
            "operating_policy/terminal_lift_execution:",
            "reference_difference/terminal_body_actions:",
        ] {
            assert!(
                report.unresolved.iter().any(|s| s.contains(blocker)),
                "{blocker}"
            );
        }
        // Box binary-extension effects are advisory macro rows (I10), never
        // blocking; the operating rows above still are.
        assert!(report.advisory.iter().any(|s| s.contains("Box")));
        assert!(!report.unresolved.iter().any(|s| s.contains("Box")));
        assert!(!report.complete);
        let path = t.0.join("terminal-lift.json");
        fs::write(&path, serde_json::to_vec(&p).unwrap()).unwrap();
        assert_eq!(
            l::ExecutionPlan::read(&path, &d::Limits::default()).unwrap(),
            p
        );
    }
}

#[test]
fn terminal_spiral_rejects_rehashed_center_feed_turn_z_plane_and_order_changes() {
    let (_t, s) = setup();
    let p = with_operating(&s, l::CoolingMode::Unchanged);
    let (out, _) = checked(&p);
    let pair = out
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Lift)
        .collect::<Vec<_>>();
    let plane = pair[0].line - 1;
    let arc = pair[1].line - 1;
    let original = out.gcode.lines().nth(arc).unwrap();
    for (line, replacement, code) in [
        (
            arc,
            original.replace("I1.217", "I1.200"),
            "terminal_lift_center",
        ),
        (arc, original.replace("I1.217", "Iinf"), "invalid_command"),
        (
            arc,
            original.replace("J0.000", "J0.100"),
            "terminal_lift_center",
        ),
        (
            arc,
            original.replace("F30000.000", "F22971.274"),
            "terminal_lift_feed",
        ),
        (arc, original.replace("P1", "P2"), "terminal_lift_turns"),
        (arc, original.replace("Z1.160", "Z1.161"), "terminal_lift_z"),
        (arc, format!("{original} E0.8"), "terminal_lift_command"),
        (plane, "G18".into(), "terminal_lift_plane"),
        (plane, "; missing G17".into(), "command_count"),
    ] {
        let mut bad = out.clone();
        let mut lines = bad.gcode.lines().map(str::to_owned).collect::<Vec<_>>();
        assert_ne!(lines[line], replacement);
        lines[line] = replacement;
        bad.gcode = lines.join("\n") + "\n";
        rebind(&mut bad);
        assert_eq!(
            l::audit(
                &p,
                bad.gcode.as_bytes(),
                &bad.sidecar,
                &d::Limits::default()
            )
            .unwrap_err()
            .code,
            code
        );
    }
    let mut bad = out.clone();
    let mut lines = bad.gcode.lines().map(str::to_owned).collect::<Vec<_>>();
    lines.swap(plane, arc);
    bad.gcode = lines.join("\n") + "\n";
    rebind(&mut bad);
    assert_eq!(
        l::audit(
            &p,
            bad.gcode.as_bytes(),
            &bad.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "terminal_lift_plane"
    );
    let mut forged = p.clone();
    forged.terminal_lift.as_mut().unwrap().already_lifted_mm = 0.2;
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
    let mut forged = p.clone();
    forged.events[pair[1].event_index].spans.swap(0, 1);
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
    let mut forged = p.clone();
    forged.origins[pair[1].event_index].reference_line = Some(5407);
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
    let mut forged = p.clone();
    let frame = forged.terminal_lift.as_ref().unwrap().frame_event.clone();
    forged
        .events
        .iter_mut()
        .find(|e| e.id == frame)
        .unwrap()
        .geometry_status = d::GeometryStatus::Unresolved;
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
}

#[test]
fn terminal_spiral_bounds_check_entire_circle_and_preserve_budget_limits() {
    let (_t, s) = setup();
    let base = with_operating(&s, l::CoolingMode::Unchanged);
    for (start, end, y) in [(271., 275., 96.), (96., 100., -0.5)] {
        let mut paths = native_paths(&s);
        let mut last = extra_path(&s, "circle-outside", 0.96);
        last.points = vec![d::PointMm([start, y, 0.96]), d::PointMm([end, y, 0.96])];
        recalculate_volume(&mut last);
        paths.push(last);
        assert_eq!(
            l::prepare(
                &reschedule(&s, paths),
                &base.machine,
                &base.options,
                &d::Limits::default()
            )
            .unwrap_err()
            .code,
            "out_of_bounds"
        );
    }
    let spans = base.events.iter().map(|e| e.spans.len()).sum::<usize>();
    assert!(spans > base.terminal_lift.as_ref().unwrap().nominal_subdivisions);
    assert_eq!(
        l::prepare(
            &s,
            &base.machine,
            &base.options,
            &d::Limits {
                max_spans: spans - 1,
                ..Default::default()
            }
        )
        .unwrap_err()
        .code,
        "budget_exceeded"
    );
    assert_eq!(
        l::prepare(
            &s,
            &base.machine,
            &base.options,
            &d::Limits {
                max_events: base.events.len() - 1,
                ..Default::default()
            }
        )
        .unwrap_err()
        .code,
        "budget_exceeded"
    );
    let out = l::emit(&base, &d::Limits::default()).unwrap();
    let max_line = out.gcode.lines().map(str::len).max().unwrap();
    assert_eq!(
        l::emit(
            &base,
            &d::Limits {
                max_line_bytes: max_line - 1,
                ..Default::default()
            }
        )
        .unwrap_err()
        .code,
        "budget_exceeded"
    );
}

#[test]
fn terminal_fan_swaps_omissions_nonzero_targets_and_late_commands_are_rejected() {
    let (_t, s) = setup();
    let p = with_operating(&s, l::CoolingMode::Unchanged);
    let (out, _) = checked(&p);
    let ending = out
        .sidecar
        .commands
        .iter()
        .position(|c| c.origin.phase == l::Phase::Ending)
        .unwrap();
    let part = out.sidecar.commands[ending - 2].line - 1;
    let aux = out.sidecar.commands[ending - 1].line - 1;
    for (case, code) in [
        ("swapped", "fan_mismatch"),
        ("omitted_part", "command_count"),
        ("omitted_aux", "command_count"),
        ("nonzero_part", "fan_mismatch"),
        ("nonzero_aux", "fan_mismatch"),
        ("late", "subspan_mismatch"),
    ] {
        let mut altered = out.clone();
        let mut lines = altered.gcode.lines().map(str::to_owned).collect::<Vec<_>>();
        match case {
            "swapped" => lines.swap(part, aux),
            "omitted_part" => lines[part] = "; omitted part shutdown".into(),
            "omitted_aux" => lines[aux] = "; omitted auxiliary shutdown".into(),
            "nonzero_part" => lines[part] = "M106 P0 S255".into(),
            "nonzero_aux" => lines[aux] = "M106 P2 S1".into(),
            "late" => {
                let raw = std::mem::replace(&mut lines[aux], "; delayed auxiliary shutdown".into());
                lines.push(raw);
            }
            _ => unreachable!(),
        }
        altered.gcode = lines.join("\n") + "\n";
        // Rebind hashes so this tests the independent command audit, not the
        // stale-file guard. The late case retains the physical command count.
        rebind(&mut altered);
        assert_eq!(
            l::audit(
                &p,
                altered.gcode.as_bytes(),
                &altered.sidecar,
                &d::Limits::default()
            )
            .unwrap_err()
            .code,
            code,
            "{case}"
        );
    }
    let mut forged = p.clone();
    forged.origins[ending - 2].reference_line = Some(5411);
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
}

#[test]
fn above_cap_wipes_emit_bounded_commands_but_do_not_qualify_reference_retraction() {
    check_wipe_feed_qualification(100., true);
}

#[test]
fn below_cap_wipes_preserve_source_rule_conformance() {
    check_wipe_feed_qualification(50., false);
}

fn check_wipe_feed_qualification(planned: f64, capped: bool) {
    let (_t, s) = setup();
    let p = with_operating_feed(&s, l::CoolingMode::Unchanged, planned);
    let (out, report) = checked(&p);
    let cap = 30. * 2. / 0.76;
    let expected_feed = planned.min(cap);
    let expected_state = if capped {
        "declared_feed_cap_unresolved"
    } else {
        "source_rule_conformant"
    };
    let rules = &report.native_process["operating_conformance"];
    assert_eq!(rules["retraction"]["state"], expected_state);
    assert_eq!(rules["terminal_retraction"]["state"], expected_state);
    assert_eq!(rules["retraction"]["feed_cap_applied"], capped);
    assert_eq!(rules["terminal_retraction"]["feed_cap_applied"], capped);
    let transitions = rules["retraction"]["transitions"].as_array().unwrap();
    assert_eq!(transitions.len(), 4);
    assert_eq!(transitions[0]["feed"]["state"], "not_applicable");
    for feed in transitions[1..]
        .iter()
        .map(|t| &t["feed"])
        .chain(std::iter::once(&rules["terminal_retraction"]["feed"]))
    {
        assert_eq!(feed["state"], expected_state);
        assert_eq!(feed["planned_pre_cooling_feed_mm_s"], planned);
        assert!((feed["native_retract_speed_cap_mm_s"].as_f64().unwrap() - cap).abs() < 1e-12);
        for command in feed["observed"].as_array().unwrap() {
            assert!((command["feed_mm_s"].as_f64().unwrap() - expected_feed).abs() < 9e-9);
            assert!(command["line"].as_u64().is_some());
        }
    }
    let divergences = rules["wipe_feed_divergences"].as_array().unwrap();
    assert_eq!(divergences.len(), if capped { 4 } else { 0 });
    if capped {
        assert_eq!(
            divergences
                .iter()
                .filter(|d| d["phase"] == "inter_deposition")
                .count(),
            3
        );
        assert_eq!(
            divergences
                .iter()
                .filter(|d| d["phase"] == "terminal")
                .count(),
            1
        );
    }
    // Independently reopen actual linear coordinates, feed and signed E words.
    // Compute filament rate from emitted segment length, not a plan summary.
    let mut previous: Option<[f64; 3]> = None;
    let mut negative_nm = 0i64;
    let mut positive_nm = 0i64;
    let mut wipe_count = 0;
    for c in &out.sidecar.commands {
        let raw = out.gcode.lines().nth(c.line - 1).unwrap();
        let number = |key: char| {
            raw.split_whitespace()
                .find_map(|s| s.strip_prefix(key))
                .unwrap()
                .parse::<f64>()
                .unwrap()
        };
        if matches!(
            c.origin.phase,
            l::Phase::Travel | l::Phase::Deposition | l::Phase::Wipe
        ) {
            let next = [number('X'), number('Y'), number('Z')];
            if c.origin.phase == l::Phase::Wipe {
                let prior = previous.unwrap();
                let length = (0..3)
                    .map(|i| (next[i] - prior[i]).powi(2))
                    .sum::<f64>()
                    .sqrt();
                assert_eq!(length, 2.);
                let feed = number('F') / 60.;
                assert!((feed - expected_feed).abs() < 9e-9);
                assert_eq!(number('E'), -0.76);
                assert!(-number('E') * feed / length <= 30.);
                assert_eq!(c.event.volumes.desired_mm3, Some(0.));
                assert_eq!(c.event.volumes.deposited_command_mm3, Some(0.));
                wipe_count += 1;
            }
            previous = Some(next);
        }
        if matches!(
            c.origin.phase,
            l::Phase::Retract | l::Phase::Recover | l::Phase::Wipe
        ) {
            let units = (number('E') * 1e9).round() as i64;
            if units < 0 {
                negative_nm -= units;
            } else {
                positive_nm += units;
            }
        }
    }
    assert_eq!(wipe_count, 4);
    assert_eq!(negative_nm, 4_000_000_000);
    assert_eq!(positive_nm, 3_200_000_000);
    assert_eq!(negative_nm - positive_nm, 800_000_000);
    assert_eq!(
        report.native_process["terminal_outstanding_filament_mm"],
        0.8
    );
    assert!((0.98 * report.desired_mm3 - report.deposited_command_mm3).abs() < 1e-8);
    let comparison = report.machine_comparison["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "retraction_policy")
        .unwrap();
    assert_eq!(
        comparison["state"],
        if capped {
            "unqualified_difference"
        } else {
            "source_rule_conformant"
        }
    );
    assert_eq!(comparison["qualification"].is_null(), capped);
    assert_eq!(
        report
            .unresolved
            .iter()
            .any(|s| s.starts_with("operating_policy/wipe_feed_cap:")),
        capped
    );
    assert_eq!(
        report
            .unresolved
            .iter()
            .any(|s| s.starts_with("reference_difference/retraction_policy:")),
        capped
    );
    assert!(p.machine.reference_gcode.lines().nth(5399) == Some("G1 F12000"));
    assert!(!report.complete);
}

#[test]
fn short_terminal_history_remains_explicitly_unqualified_and_rate_bounded() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    let mut last = extra_path(&s, "short-final", 0.96);
    last.points[1].0[0] = 96.5;
    recalculate_volume(&mut last);
    paths.push(last);
    let p = with_operating(&reschedule(&s, paths), l::CoolingMode::Unchanged);
    let (out, report) = checked(&p);
    let row = &report.native_process["operating_conformance"]["terminal_retraction"];
    assert_eq!(row["state"], "declared_short_history_unresolved");
    assert_eq!(row["feed"]["state"], "declared_feed_cap_unresolved");
    assert_eq!(row["feed_cap_applied"], true);
    assert_eq!(row["history_mm"], 0.5);
    assert_eq!(row["moving_retraction_mm"], 0.76);
    assert_eq!(row["outstanding_filament_mm"], 0.8);
    let wipe = out
        .sidecar
        .commands
        .iter()
        .find(|c| {
            c.origin.phase == l::Phase::Wipe
                && c.origin.native_path.as_deref() == Some("short-final")
        })
        .unwrap();
    assert!((wipe.event.feed_mm_s.unwrap() - 30. * 0.5 / 0.76).abs() < 1e-12);
    assert_eq!(wipe.event.volumes.desired_mm3, Some(0.));
    assert_eq!(wipe.event.volumes.deposited_command_mm3, Some(0.));
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.starts_with("operating_policy/terminal_wipe:")
                && s.contains("0.5 mm")
                && s.contains("short-history command witness"))
    );
    assert_eq!(
        report.machine_comparison["terminal_retraction_conformance"]["state"],
        "declared_short_history_unresolved"
    );
    assert!(!report.complete);
}

#[test]
fn cooling_slowdown_meets_nominal_bound_without_crossing_floor() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    paths.push(analytic_cooling_path(&s));
    // A later destination ensures the slowed group's outgoing wipe is checked.
    paths.push(extra_path(&s, "after-cooling-group", 1.16));
    let p = with_operating(&reschedule(&s, paths), l::CoolingMode::ProfileSlowdown);
    let (out, report) = checked(&p);
    let cooling = report.native_process["operating_conformance"]["cooling"]
        .as_array()
        .unwrap();
    let long = cooling.iter().find(|c| c["group"] == 5).unwrap();
    assert_eq!(long["state"], "declared_deposition_only_lower_bound");
    assert!((long["deposition_time_lower_bound_s"].as_f64().unwrap() - 8.).abs() < 1e-10);
    assert_eq!(long["actual_thermal_state"], "unknown");
    assert_eq!(cooling[0]["state"], "unresolved_at_speed_floor");
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.starts_with("operating_policy/cooling_time: plane 1 "))
    );
    assert!(
        !report
            .unresolved
            .iter()
            .any(|s| s.starts_with("operating_policy/cooling_time: plane 5 "))
    );
    for c in out
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Deposition && c.event.layer == 5)
    {
        assert_eq!(c.event.feed_mm_s, Some(25.));
    }
    let wipes = out
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Wipe && c.event.layer == 5)
        .collect::<Vec<_>>();
    assert!(!wipes.is_empty());
    for c in wipes {
        assert_eq!(
            c.event.feed_mm_s,
            Some(30.),
            "cooling must preserve the planned wipe feed"
        );
        let raw = out.gcode.lines().nth(c.line - 1).unwrap();
        check_bad(
            &p,
            out.clone(),
            raw,
            &raw.replace("F1800.000000", "F1500.000000"),
            "feed_mismatch",
        );
    }
    let c = out
        .sidecar
        .commands
        .iter()
        .find(|c| c.origin.phase == l::Phase::Deposition && c.event.layer == 5)
        .unwrap();
    let raw = out.gcode.lines().nth(c.line - 1).unwrap().to_owned();
    check_bad(
        &p,
        out.clone(),
        &raw,
        &raw.replace("F1500.000000", "F1800.000000"),
        "feed_mismatch",
    );
    check_bad(
        &p,
        out,
        &raw,
        &raw.replace("F1500.000000", "F1140.000000"),
        "feed_mismatch",
    );
}

#[test]
fn supported_operating_rules_do_not_clear_firmware_blockers() {
    let (t, s) = setup();
    let p = with_operating(&s, l::CoolingMode::ProfileSlowdown);
    let (out, report) = checked(&p);
    assert!(report.nominal_geometry_verified);
    assert!(!report.complete);
    let inventory = p.machine.macro_evidence();
    for field in ["unresolved_template_calls", "inventory_findings"] {
        for finding in inventory[field]
            .as_array()
            .expect("located inventory array")
        {
            // FS03 (I10): runtime-resolved template calls are advisory macro
            // effects; capture-integrity findings (the inventory could not
            // bound the macro text) stay blocking.
            let row = format!("machine_inventory/{field}: {finding}");
            let (listed, other) = if field == "inventory_findings" {
                (&p.unresolved, &p.advisory)
            } else {
                (&p.advisory, &p.unresolved)
            };
            assert!(listed.contains(&row), "{row}");
            assert!(!other.contains(&row), "{row}");
            let (listed, other) = if field == "inventory_findings" {
                (&report.unresolved, &report.advisory)
            } else {
                (&report.advisory, &report.unresolved)
            };
            assert!(listed.contains(&row), "{row}");
            assert!(!other.contains(&row), "{row}");
        }
    }
    for key in ["fan_groups", "retraction"] {
        assert_eq!(
            report.native_process["operating_conformance"][key]["state"],
            "source_rule_conformant"
        );
    }
    for blocker in [
        "operating_policy/z_hop:",
        "operating_policy/terminal_actions:",
    ] {
        assert!(
            report.unresolved.iter().any(|s| s.contains(blocker)),
            "missing blocker {blocker}"
        );
    }
    assert!(report.advisory.iter().any(|s| s.contains("Box")));
    assert!(!report.unresolved.iter().any(|s| s.contains("Box")));
    let terminal = report.machine_comparison["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "terminal_body_actions")
        .unwrap();
    assert_eq!(terminal["state"], "unqualified_difference");
    let native_terminal = terminal["native"].as_array().unwrap();
    assert_eq!(native_terminal.len(), 7); // END, wipe, remainder, G17, arc, part off, auxiliary off
    assert!(
        native_terminal[0]["command"]
            .as_str()
            .unwrap()
            .starts_with("EXCLUDE_OBJECT_END NAME=fslicer_")
    );
    assert!(native_terminal.iter().all(|row| {
        let line = row["line"].as_u64().unwrap() as usize;
        Some(out.gcode.lines().nth(line - 1).unwrap()) == row["command"].as_str()
    }));
    assert_eq!(
        report.native_process["operating_conformance"]["terminal_retraction"]["state"],
        "source_rule_conformant"
    );
    assert!(
        !report
            .unresolved
            .iter()
            .any(|s| s.starts_with("operating_policy/terminal_wipe:"))
    );
    for raw in ["G1 X100.422 Y100.942 E-.27963", "M106 S0", "M106 P2 S0"] {
        let row = terminal["reference"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["command"] == raw)
            .unwrap();
        let line = row["line"].as_u64().unwrap() as usize;
        assert_eq!(
            p.machine.reference_gcode.lines().nth(line - 1).unwrap(),
            raw
        );
    }
    assert!(
        !report
            .unresolved
            .iter()
            .any(|s| s.starts_with("operating_policy/wipe:"))
    );
    let path = t.0.join("wipe-and-cooling.json");
    fs::write(&path, serde_json::to_vec_pretty(&p).unwrap()).unwrap();
    let reopened = l::ExecutionPlan::read(&path, &d::Limits::default()).unwrap();
    assert_eq!(l::emit(&reopened, &d::Limits::default()).unwrap(), out);
    assert_eq!(reopened.park_policy, p.park_policy);
    assert_eq!(reopened.options, p.options);
}

#[test]
fn closed_ring_wipes_forward_open_path_backward_at_pre_cooling_feed() {
    let (_t, s) = setup();
    for closed in [true, false] {
        let mut paths = native_paths(&s);
        let mut wall = extra_path(&s, "direction-case", 0.96);
        wall.points = vec![
            d::PointMm([96., 96., 0.96]),
            d::PointMm([100., 96., 0.96]),
            d::PointMm([100., 97., 0.96]),
            d::PointMm([96., 97., 0.96]),
        ];
        if closed {
            wall.points.push(wall.points[0]);
        }
        wall.memberships = vec![vec![]; wall.points.len() - 1];
        recalculate_volume(&mut wall);
        paths.push(wall);
        paths.push(extra_path(&s, "after-direction-case", 1.16));
        let p = with_operating_feed(&reschedule(&s, paths), l::CoolingMode::ProfileSlowdown, 50.);
        let (out, report) = checked(&p);
        let wipe = out
            .sidecar
            .commands
            .iter()
            .filter(|c| c.origin.phase == l::Phase::Wipe && c.event.layer == 5)
            .collect::<Vec<_>>();
        assert_eq!(wipe.len(), 1);
        assert_eq!(wipe[0].origin.native_span, Some(if closed { 0 } else { 2 }));
        assert_eq!(
            wipe[0].event.spans[0].start,
            d::PointMm(if closed {
                [96., 96., 0.96]
            } else {
                [96., 97., 0.96]
            })
        );
        assert_eq!(
            wipe[0].event.spans[0].end,
            d::PointMm(if closed {
                [98., 96., 0.96]
            } else {
                [98., 97., 0.96]
            })
        );
        assert_eq!(wipe[0].event.feed_mm_s, Some(50.));
        assert_eq!(wipe[0].event.volumes.desired_mm3, Some(0.));
        assert_eq!(wipe[0].event.volumes.deposited_command_mm3, Some(0.));
        let deposits = out
            .sidecar
            .commands
            .iter()
            .filter(|c| c.origin.phase == l::Phase::Deposition && c.event.layer == 5)
            .collect::<Vec<_>>();
        assert_eq!(deposits.len(), if closed { 4 } else { 3 });
        assert!(deposits.iter().all(|c| c.event.feed_mm_s == Some(20.)));
        let transition =
            report.native_process["operating_conformance"]["retraction"]["transitions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["destination_path"] == "after-direction-case")
                .unwrap();
        assert_eq!(
            transition["wipe_direction"],
            if closed {
                "closed_forward"
            } else {
                "open_backward"
            }
        );
        assert_eq!(transition["wipe_scope"], "source_rule_conformant");
        let raw = out.gcode.lines().nth(wipe[0].line - 1).unwrap();
        check_bad(
            &p,
            out.clone(),
            raw,
            &raw.replace("F3000.000000", "F1200.000000"),
            "feed_mismatch",
        );
        check_bad(
            &p,
            out.clone(),
            raw,
            &raw.replace("X98.000000", "X97.000000"),
            "geometry_mismatch",
        );
    }
}

#[test]
fn short_history_has_bounded_accounting_and_precise_unresolved_source_scope() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    let mut short = extra_path(&s, "short-history", 0.96);
    short.points[1].0[0] = 96.5;
    recalculate_volume(&mut short);
    paths.push(short);
    paths.push(extra_path(&s, "after-short-history", 1.16));
    let p = with_operating(&reschedule(&s, paths), l::CoolingMode::Unchanged);
    let (out, report) = checked(&p);
    let rule = &report.native_process["operating_conformance"]["retraction"];
    assert_eq!(rule["state"], "declared_short_history_unresolved");
    let rows = rule["transitions"].as_array().unwrap();
    let short = rows
        .iter()
        .find(|c| c["destination_path"] == "after-short-history")
        .unwrap();
    assert_eq!(short["history_mm"], 0.5);
    assert_eq!(short["moving_retraction_mm"], 0.76);
    assert_eq!(short["wipe_scope"], "declared_short_history_unresolved");
    assert!(
        rows.iter()
            .any(|c| c["history_mm"].as_f64().is_some_and(|n| n >= 2.)
                && c["wipe_scope"] == "source_rule_conformant")
    );
    let scope = report
        .unresolved
        .iter()
        .find(|s| s.starts_with("operating_policy/short_history:"))
        .unwrap();
    for text in [
        "after-short-history",
        "0.5 mm",
        "0aa5dfdebd296f40e31263db63dc7dd1ba12e7654610d4077d259116eb32de4d",
        "source-to-installed-02.07.02.60-binary relation",
    ] {
        assert!(scope.contains(text), "short-history report lost {text}");
    }
    let wipe = out
        .sidecar
        .commands
        .iter()
        .find(|c| c.origin.phase == l::Phase::Wipe && c.event.layer == 5)
        .unwrap();
    assert!((wipe.event.feed_mm_s.unwrap() - 30. * 0.5 / 0.76).abs() < 1e-12);
    assert_eq!(wipe.event.volumes.desired_mm3, Some(0.));
    assert_eq!(wipe.event.volumes.deposited_command_mm3, Some(0.));
    let raw = out.gcode.lines().nth(wipe.line - 1).unwrap();
    assert!(raw.contains("E-0.760000000"));
    check_bad(
        &p,
        out.clone(),
        raw,
        &raw.replace("E-0.760000000", "E-0.190000000"),
        "wipe_extrusion",
    );
    assert!(out.gcode.contains("G1 E-0.040000000 F1800.000000"));
    assert!(!report.complete);
}

#[test]
fn cooling_uses_shortened_emitted_geometry_and_requires_actual_target_time() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    let mut long = analytic_cooling_path(&s);
    for point in &mut long.points {
        if point.0[0] == 104. {
            point.0[0] += 0.0000004;
        }
    }
    recalculate_volume(&mut long);
    let planned_length = long
        .points
        .windows(2)
        .map(|p| (p[1].0[0] - p[0].0[0]).hypot(p[1].0[1] - p[0].0[1]))
        .sum::<f64>();
    assert!(planned_length > 200.000009);
    paths.push(long);
    let p = with_operating(&reschedule(&s, paths), l::CoolingMode::ProfileSlowdown);
    let (out, report) = checked(&p);
    let cooling = report.native_process["operating_conformance"]["cooling"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["group"] == 5)
        .unwrap();
    assert_eq!(cooling["emitted_deposition_length_mm"], 200.);
    assert_eq!(cooling["deposition_time_lower_bound_s"], 8.);
    assert_eq!(cooling["state"], "declared_deposition_only_lower_bound");
    assert!(cooling.get("coordinate_rounding_bound_s").is_none());
    let deposits = out
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Deposition && c.event.layer == 5)
        .collect::<Vec<_>>();
    assert!(deposits.iter().all(|c| c.event.feed_mm_s == Some(25.)));
    let wrong_feed = (planned_length / 8. * 60. * 1e6).floor() / 1e6;
    assert!(
        200. / (wrong_feed / 60.) < 8.,
        "planted old calculation must actually miss the target"
    );
    let raw = out.gcode.lines().nth(deposits[0].line - 1).unwrap();
    check_bad(
        &p,
        out.clone(),
        raw,
        &raw.replace("F1500.000000", &format!("F{wrong_feed:.6}")),
        "feed_mismatch",
    );
}

#[test]
fn bound_operating_policy_recovers_fans_and_matched_stationary_pairs() {
    let (t, p) = operating_execution();
    let limits = d::Limits::default();
    let out = l::emit(&p, &limits).unwrap();
    let report = l::audit(&p, out.gcode.as_bytes(), &out.sidecar, &limits).unwrap();
    assert!(report.nominal_geometry_verified);
    assert!(!report.complete);
    let lift = report
        .unresolved
        .iter()
        .find(|s| s.starts_with("operating_policy/z_hop:"))
        .unwrap();
    assert!(lift.contains("Auto Lift") && lift.contains("0.4"));
    assert!(lift.contains("\"/retract_lift_above/0\":null"));
    assert!(lift.contains("ProcessOptions.travel_clearance_mm"));
    let policy = p.options.operating_policy.as_ref().unwrap();
    assert!(lift.contains(&policy.machine.profile.sha256));
    for (source, channel, target, condition_line, effect_line, reference_line) in [
        (
            &policy.fans.part_channel,
            0,
            "fan_generic cooling_fan",
            12,
            14,
            188,
        ),
        (
            &policy.fans.auxiliary_channel,
            2,
            "fan_generic auxiliary_cooling_fan",
            4,
            6,
            417,
        ),
        (
            &policy.fans.chamber_channel,
            3,
            "fan_generic chamber_circulation_fan",
            21,
            23,
            62,
        ),
    ] {
        assert_eq!(
            (
                source.channel,
                source.target_section.as_str(),
                source.condition_line,
                source.effect_line,
                source.reference_line
            ),
            (channel, target, condition_line, effect_line, reference_line)
        );
        let body = p.machine.capture["config"][&source.macro_section]["gcode"]
            .as_str()
            .unwrap();
        assert_eq!(
            body.lines().nth(source.condition_line - 1).unwrap(),
            source.condition
        );
        assert_eq!(
            body.lines().nth(source.effect_line - 1).unwrap(),
            source.effect
        );
        assert_eq!(
            p.machine
                .reference_gcode
                .lines()
                .nth(source.reference_line - 1)
                .unwrap(),
            source.reference_command
        );
        assert_eq!(source.reference_sha256, p.machine.reference_sha256);
    }
    assert_eq!(
        policy.fans.chamber_channel.material_pointer,
        "/during_print_exhaust_fan_speed/0"
    );
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.contains("operating_policy/wipe"))
    );
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.contains("operating_policy/cooling_time"))
    );
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.contains("reference_difference/retraction_policy"))
    );
    assert_eq!(report.native_process["retraction_count"], 4);
    assert_eq!(report.native_process["recovery_count"], 4);
    assert_eq!(report.native_process["retracted_filament_mm"], 3.2);
    assert_eq!(report.native_process["recovered_filament_mm"], 3.2);
    assert_eq!(
        report.native_process["retract_recover_deposited_command_mm3"],
        0.
    );
    assert!(report.native_process["simulated_delivered_mm3"].is_null());

    // Reopen exact native lines independently of both event kinds and importer:
    // per-plane channel states are observed in command order, not donor counts.
    let mut fans = std::collections::BTreeMap::new();
    let mut planes = Vec::new();
    let mut debt = 0.;
    let mut model_e = 0.;
    for c in &out.sidecar.commands {
        if matches!(c.origin.phase, l::Phase::Startup | l::Phase::Ending) {
            continue;
        }
        let line = out.gcode.lines().nth(c.line - 1).unwrap();
        let mut words = line.split_whitespace();
        let code = words.next().unwrap();
        if code == "M106" {
            let params: std::collections::BTreeMap<_, _> = words
                .map(|w| (w.chars().next().unwrap(), w[1..].parse::<f64>().unwrap()))
                .collect();
            fans.insert(
                params.get(&'P').copied().unwrap_or(0.) as u32,
                params[&'S'] / 255.,
            );
        }
        if matches!(c.origin.phase, l::Phase::Retract | l::Phase::Recover) {
            assert_eq!(code, "G1");
            let e: f64 = line
                .split_whitespace()
                .find_map(|w| w.strip_prefix('E'))
                .unwrap()
                .parse()
                .unwrap();
            debt -= e;
            assert!(debt == 0. || debt == 0.8);
            assert_eq!(c.event.volumes.desired_mm3, Some(0.));
            assert_eq!(c.event.volumes.deposited_command_mm3, Some(0.));
            assert_eq!(
                c.event.volumes.commanded_mm3,
                Some(e * p.machine.filament_area_mm2())
            );
            assert!(matches!(
                c.event.timing,
                d::Timing::Motion { duration_s: None }
            ));
            assert!(c.event.volumes.simulated_delivered_mm3.is_none());
            assert!(c.event.spans.is_empty());
        }
        if c.origin.phase == l::Phase::Deposition {
            assert_eq!(debt, 0.);
            planes.push((
                c.event.layer,
                c.event.stratum.as_ref().unwrap().top_z_mm,
                fans[&0],
                fans[&2],
                fans[&3],
            ));
            model_e += line
                .split_whitespace()
                .find_map(|w| w.strip_prefix('E'))
                .unwrap()
                .parse::<f64>()
                .unwrap();
        }
    }
    assert_eq!(
        planes,
        vec![
            (1, 0.2, 0., 0., 1.),
            (2, 0.32, 1., 0., 1.),
            (3, 0.36, 1., 0., 1.),
            (4, 0.76, 1., 1., 1.),
            (4, 0.76, 1., 1., 1.)
        ]
    );
    assert_eq!(debt, 0.);
    assert!((model_e * p.machine.filament_area_mm2() - 0.98 * report.desired_mm3).abs() < 1e-8);
    assert!((report.deposited_command_mm3 - 0.98 * report.desired_mm3).abs() < 1e-8);
    assert_eq!(
        report.native_process["fan_transitions"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let ramp_b = out
        .sidecar
        .commands
        .iter()
        .filter(|c| {
            c.origin.native_path.as_deref() == Some("ramp-b")
                && c.origin.phase != l::Phase::ObjectBoundary
        })
        .collect::<Vec<_>>();
    assert_eq!(
        ramp_b.len(),
        1,
        "contiguous split width ramp must not add a retract or another layer"
    );
    assert_eq!(ramp_b[0].origin.phase, l::Phase::Deposition);
    let path = t.0.join("operating-execution.json");
    fs::write(&path, serde_json::to_vec_pretty(&p).unwrap()).unwrap();
    let reopened = l::ExecutionPlan::read(&path, &limits).unwrap();
    assert_eq!(reopened, p);
    assert_eq!(l::emit(&reopened, &limits).unwrap(), out);
}

#[test]
fn native_startup_reopens_printed_footprints_and_layer_metadata() {
    let (_t, p) = execution();
    let (out, report) = checked(&p);
    let lines = out.gcode.lines().collect::<Vec<_>>();
    let start = lines
        .iter()
        .position(|s| s.starts_with("PRINT_START "))
        .unwrap();
    let definitions = out
        .sidecar
        .commands
        .iter()
        .filter(|c| {
            c.event
                .raw_command
                .as_deref()
                .is_some_and(|r| r.starts_with("EXCLUDE_OBJECT_DEFINE "))
        })
        .collect::<Vec<_>>();
    assert_eq!(definitions.len(), 2);
    for (id, lo, hi) in [
        ("model", [95.7, 95.7], [104.3, 96.3]),
        ("pin", [95.8, 95.8], [100.2, 96.2]),
    ] {
        let c = definitions
            .iter()
            .find(|c| c.event.object_id.as_deref() == Some(id))
            .unwrap();
        assert!(c.line - 1 < start);
        assert_eq!(c.origin.reference_line, None);
        let raw = lines[c.line - 1];
        assert!(raw.contains(&format!(
            "NAME=fslicer_{} ",
            evidence::digest_bytes(id.as_bytes())
        )));
        let polygon: Vec<[f64; 2]> =
            serde_json::from_str(raw.split_once("POLYGON=").unwrap().1).unwrap();
        assert_eq!(polygon.len(), 5);
        assert_eq!(polygon.first(), polygon.last());
        for a in 0..2 {
            assert!(polygon[0][a] <= lo[a] + 1e-12 && polygon[0][a] >= lo[a] - 1.01e-6);
            assert!(polygon[2][a] >= hi[a] - 1e-12 && polygon[2][a] <= hi[a] + 1.01e-6);
        }
        check_bad(
            &p,
            out.clone(),
            raw,
            &raw.replacen("POLYGON=", "POLYGON=[[0,0],[1,0],[1,1],[0,1],[0,0]] ;", 1),
            "machine_difference",
        );
        check_bad(
            &p,
            out.clone(),
            raw,
            "; removed native object definition",
            "command_count",
        );
    }
    assert!(lines.contains(&"SET_PRINT_STATS_INFO TOTAL_LAYER=4"));
    let currents = lines
        .iter()
        .filter_map(|s| s.strip_prefix("SET_PRINT_STATS_INFO CURRENT_LAYER="))
        .collect::<Vec<_>>();
    assert_eq!(currents, vec!["1", "2", "3", "4"]);
    assert!(!lines.iter().any(|s| s.starts_with("M73 ")));
    let native = &report.native_process["startup_conformance"];
    assert_eq!(native["total_layers"], 4);
    let roles = native["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["object"]["role"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(roles, vec!["finished_model", "sacrificial_pin"]);
    assert!(
        native["footprint_scope"]
            .as_str()
            .unwrap()
            .contains("not exact object shapes")
    );
    check_bad(
        &p,
        out.clone(),
        "SET_PRINT_STATS_INFO TOTAL_LAYER=4",
        "SET_PRINT_STATS_INFO TOTAL_LAYER=50",
        "machine_difference",
    );
    check_bad(
        &p,
        out.clone(),
        "SET_PRINT_STATS_INFO CURRENT_LAYER=2",
        "SET_PRINT_STATS_INFO CURRENT_LAYER=3",
        "layer_metadata",
    );
    check_bad(
        &p,
        out.clone(),
        "SET_PRINT_STATS_INFO CURRENT_LAYER=2",
        "; removed layer transition",
        "command_count",
    );
    // Reorder actual physical lines while keeping a valid output hash.
    let mut reordered = out.clone();
    let mut raw = lines.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    raw.swap(definitions[0].line - 1, start);
    reordered.gcode = raw.join("\n") + "\n";
    rebind(&mut reordered);
    assert_eq!(
        l::audit(
            &p,
            reordered.gcode.as_bytes(),
            &reordered.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "machine_difference"
    );
}

#[test]
fn body_comparison_locates_omitted_macros_without_inventing_layer_correspondence() {
    let (_t, p) = execution();
    let (out, report) = checked(&p);
    let body = &report.machine_comparison["body_machine_actions"];
    let donor = body["reference"]["groups"].as_array().unwrap();
    let native = body["native"]["groups"].as_array().unwrap();
    assert_eq!(donor.len(), 51); // prelude plus 50 captured CHANGE_LAYER groups
    assert_eq!(native.len(), 5); // prelude plus four actual native Z groups
    let timelapses = donor
        .iter()
        .flat_map(|g| {
            g["commands"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|c| c["command"] == "TIMELAPSE_TAKE_FRAME")
                .map(move |c| (g["transition"].as_u64().unwrap(), c))
        })
        .collect::<Vec<_>>();
    assert_eq!(timelapses.len(), 50);
    for (i, (group, command)) in timelapses.iter().enumerate() {
        assert_eq!(*group, i as u64 + 1);
        assert_eq!(command["other_file_presence"], "command_family_absent");
        assert_eq!(command["timing"]["kind"], "barrier");
        let line = command["location"]["source_line"].as_u64().unwrap() as usize;
        assert_eq!(
            p.machine.reference_gcode.lines().nth(line - 1),
            Some("TIMELAPSE_TAKE_FRAME")
        );
    }
    assert_eq!(timelapses[0].1["location"]["source_line"], 71);
    assert_eq!(timelapses[1].1["location"]["source_line"], 184);
    let last_layer = donor[50]["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["raw_command"] == "SET_PRINT_STATS_INFO CURRENT_LAYER=50")
        .unwrap();
    assert_eq!(last_layer["other_file_presence"], "exact_arguments_absent");
    assert!(
        donor[1]["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["raw_command"] == "M624 AgAAAAAAAAA=")
    );
    for family in [
        "TIMELAPSE_TAKE_FRAME",
        "M624",
        "EXCLUDE_OBJECT_START",
        "EXCLUDE_OBJECT_END",
        "M73",
    ] {
        let native_marker = family.starts_with("EXCLUDE_OBJECT_");
        assert_eq!(
            body["reference"]["command_families_absent_from_other_file"]
                .as_array()
                .unwrap()
                .contains(&json!(family)),
            !native_marker,
            "native markers have their own identities; other missing macro families stay absent"
        );
        let rows = donor
            .iter()
            .flat_map(|g| g["commands"].as_array().unwrap())
            .filter(|c| c["command"] == family)
            .collect::<Vec<_>>();
        assert!(!rows.is_empty());
        let presence = if native_marker {
            "exact_arguments_absent"
        } else {
            "command_family_absent"
        };
        assert!(rows.iter().all(|c| c["other_file_presence"] == presence));
    }
    let prelude = donor[0]["commands"].as_array().unwrap();
    assert!(
        prelude
            .iter()
            .any(|c| c["raw_command"] == "SET_PRESSURE_ADVANCE ADVANCE=0.034")
    );
    let check = report.machine_comparison["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "body_machine_actions")
        .unwrap();
    assert_eq!(check["state"], "unqualified_difference");
    assert!(check["qualification"].is_null());
    assert!(
        check["scope"]
            .as_str()
            .unwrap()
            .contains("Motion and extrusion events are excluded")
    );
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.starts_with("reference_difference/body_machine_actions:"))
    );
    assert!(!report.complete);
    // Reporting omissions neither executes an unknown macro nor supplies a
    // fabricated duration. An injected macro still fails the exact-byte audit.
    assert!(!out.gcode.lines().any(|s| s == "TIMELAPSE_TAKE_FRAME"));
    check_bad(
        &p,
        out,
        "SET_PRINT_STATS_INFO CURRENT_LAYER=1",
        "TIMELAPSE_TAKE_FRAME",
        "layer_metadata",
    );
}

#[test]
fn probing_footprint_uses_each_scheduled_split_ramp_width() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    let ramp = paths.iter_mut().find(|p| p.id == "ramp-b").unwrap();
    ramp.bead.width_mm = 0.8;
    recalculate_volume(ramp);
    let s = reschedule(&s, paths);
    let p = l::prepare(
        &s,
        &machine(),
        &l::ProcessOptions::default(),
        &d::Limits::default(),
    )
    .unwrap();
    let (out, report) = checked(&p);
    for (id, width) in [("ramp-a", 0.4), ("ramp-b", 0.8)] {
        let source = s.events.iter().find(|e| e.id == id).unwrap();
        let emitted = out
            .sidecar
            .commands
            .iter()
            .find(|c| {
                c.origin.phase == l::Phase::Deposition
                    && c.origin.native_path.as_deref() == Some(id)
            })
            .unwrap();
        assert_eq!(emitted.origin.native_span, Some(0));
        assert_eq!(emitted.event.profile.width, source.profile.width);
        assert_eq!(
            emitted.event.profile.width.as_ref().unwrap().value_mm,
            width
        );
    }
    let objects = report.native_process["startup_conformance"]["objects"]
        .as_array()
        .unwrap();
    let model = objects
        .iter()
        .find(|o| o["object"]["id"] == "model")
        .unwrap();
    assert_eq!(model["maximum_scheduled_local_width_mm"], 0.8);
    for (key, wanted) in [
        ("minimum_xy_mm", [95.6, 95.6]),
        ("maximum_xy_mm", [104.4, 96.4]),
    ] {
        for (axis, wanted) in wanted.iter().enumerate() {
            assert!((model[key][axis].as_f64().unwrap() - wanted).abs() < 1.01e-6);
        }
    }
    // The independent pin remains a distinct footprint with its own width.
    let pin = objects.iter().find(|o| o["object"]["id"] == "pin").unwrap();
    assert_eq!(pin["maximum_scheduled_local_width_mm"], 0.4);
    let definition = out
        .sidecar
        .commands
        .iter()
        .find(|c| {
            c.event.object_id.as_deref() == Some("model") && c.origin.phase == l::Phase::Startup
        })
        .unwrap();
    let raw = definition.event.raw_command.as_ref().unwrap();
    let narrow = format!(
        "{}POLYGON=[[95.8,95.8],[104.2,95.8],[104.2,96.2],[95.8,96.2],[95.8,95.8]]",
        raw.split_once("POLYGON=").unwrap().0
    );
    check_bad(&p, out.clone(), raw, &narrow, "machine_difference");
    let mut altered = out;
    let ramp = altered
        .sidecar
        .commands
        .iter_mut()
        .find(|c| {
            c.origin.phase == l::Phase::Deposition
                && c.origin.native_path.as_deref() == Some("ramp-b")
        })
        .unwrap();
    ramp.event.profile.width.as_mut().unwrap().value_mm = 0.4;
    rebind(&mut altered);
    assert_eq!(
        l::audit(
            &p,
            altered.gcode.as_bytes(),
            &altered.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "subspan_mismatch"
    );
}

#[test]
fn saved_runtime_inputs_are_bound_assumptions_and_rehashed_tampering_fails() {
    let (t, p) = execution();
    let values = [
        ("enable_box", json!(1)),
        ("box_count", json!(1)),
        ("enable_polar_cooler", json!(1)),
        ("z_offset", json!(0.0)),
        ("value_t0", json!("slot0")),
        ("beep", json!(1)),
    ];
    for (key, value) in values {
        let pointer = format!("/status/save_variables/variables/{key}");
        let a = p
            .runtime_assumptions
            .iter()
            .find(|a| a.pointer == pointer)
            .unwrap();
        assert_eq!(a.captured_value, value);
        assert_eq!(a.snapshot_sha256, p.machine.snapshot_sha256);
        assert_eq!(a.predicate, l::RuntimePredicate::ExactValue);
        assert!(
            a.dispatch_requirement
                .contains("re-verified live before dispatch")
        );
    }
    let box_input = p
        .runtime_assumptions
        .iter()
        .find(|a| a.pointer == "/status/box_extras")
        .unwrap();
    assert_eq!(box_input.predicate, l::RuntimePredicate::NonemptyObject);
    assert!(!box_input.captured_value.as_object().unwrap().is_empty());
    assert_eq!(
        p.runtime_assumptions
            .iter()
            .find(|a| a.pointer == "/status/gcode_macro G29/k")
            .unwrap()
            .captured_value,
        json!(1)
    );
    let start = &p
        .machine_actions
        .iter()
        .find(|(_, a)| a.command.starts_with("PRINT_START "))
        .unwrap()
        .1;
    assert_eq!(start.runtime_assumptions, p.runtime_assumptions);
    let polar = start
        .source_commands
        .iter()
        .find(|c| c.template.contains("{Polar_cooler}"))
        .unwrap();
    assert_eq!(polar.command, "M106 P4 S1");
    assert!(
        start.effects[polar.effect_start..polar.effect_end]
            .iter()
            .all(|e| e.execution_uncertain
                && e.diagnostics
                    .iter()
                    .any(|d| d.contains("/status/save_variables/variables/enable_polar_cooler")))
    );
    let file = t.0.join("runtime-assumptions.json");
    fs::write(&file, serde_json::to_vec_pretty(&p).unwrap()).unwrap();
    assert_eq!(
        l::ExecutionPlan::read(&file, &d::Limits::default()).unwrap(),
        p
    );
    for mutation in 0..4 {
        let mut changed = p.clone();
        match mutation {
            0 => changed.runtime_assumptions[0].captured_value = json!(0),
            1 => {
                changed.runtime_assumptions.remove(0);
            }
            2 => changed.runtime_assumptions[0].snapshot_sha256 = "f".repeat(64),
            _ => changed
                .machine_actions
                .iter_mut()
                .find(|(_, a)| a.command.starts_with("PRINT_START "))
                .unwrap()
                .1
                .runtime_assumptions
                .clear(),
        }
        changed.sha256 = changed.content_hash().unwrap();
        fs::write(&file, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert_eq!(
            l::ExecutionPlan::read(&file, &d::Limits::default())
                .unwrap_err()
                .code,
            "execution_mismatch"
        );
    }
    let (_, report) = checked(&p);
    assert!(!report.complete);
    // Missing macro implementations are advisory macro rows (I10).
    assert!(
        report
            .advisory
            .iter()
            .any(|s| s.contains("Missing installed extension semantics")
                || s.contains("Missing machine implementation"))
    );
}

#[test]
fn contiguous_open_paths_that_close_geometrically_still_wipe_backward() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    let mut a = extra_path(&s, "open-half-a", 0.96);
    a.points = vec![
        d::PointMm([96., 96., 0.96]),
        d::PointMm([100., 96., 0.96]),
        d::PointMm([100., 97., 0.96]),
    ];
    a.memberships = vec![vec![], vec![]];
    recalculate_volume(&mut a);
    let mut b = extra_path(&s, "open-half-b", 0.96);
    b.points = vec![
        d::PointMm([100., 97., 0.96]),
        d::PointMm([96., 97., 0.96]),
        d::PointMm([96., 96., 0.96]),
    ];
    b.memberships = vec![vec![], vec![]];
    recalculate_volume(&mut b);
    paths.extend([a, b, extra_path(&s, "after-open-halves", 1.16)]);
    let p = with_operating(&reschedule(&s, paths), l::CoolingMode::Unchanged);
    let (out, report) = checked(&p);
    let wipes = out
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Wipe && c.event.layer == 5)
        .collect::<Vec<_>>();
    assert_eq!(wipes.len(), 2);
    assert_eq!(wipes[0].origin.native_path.as_deref(), Some("open-half-b"));
    assert_eq!(wipes[0].event.spans[0].end, d::PointMm([96., 97., 0.96]));
    assert_eq!(wipes[1].event.spans[0].end, d::PointMm([97., 97., 0.96]));
    let transition = report.native_process["operating_conformance"]["retraction"]["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["destination_path"] == "after-open-halves")
        .unwrap();
    assert_eq!(transition["wipe_direction"], "open_backward");
}

#[test]
fn cooling_accounts_for_the_actual_f_formatter_roundtrip() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    let mut long = analytic_cooling_path(&s);
    long.points.last_mut().unwrap().0[0] = 102.562502;
    recalculate_volume(&mut long);
    paths.push(long);
    // Exact numerical counterexample: the two divisions differ by one ULP.
    let length = 200.000002_f64;
    let naive = (length / 8. * 60. * 1e6).floor() / (60. * 1e6);
    let emitted = format!("{:.6}", naive * 60.).parse::<f64>().unwrap() / 60.;
    assert!(length / naive >= 8. && length / emitted < 8.);
    let p = with_operating(&reschedule(&s, paths), l::CoolingMode::ProfileSlowdown);
    let (_out, report) = checked(&p);
    let row = report.native_process["operating_conformance"]["cooling"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["group"] == 5)
        .unwrap();
    assert_eq!(row["state"], "declared_deposition_only_lower_bound");
    assert!(row["deposition_time_lower_bound_s"].as_f64().unwrap() >= 8.);
}

#[test]
fn altered_fan_channel_retraction_amount_and_missing_recovery_fail_byte_audit() {
    let (_t, p) = operating_execution();
    let out = l::emit(&p, &d::Limits::default()).unwrap();
    check_bad(
        &p,
        out.clone(),
        "M106 P2 S255.000000000",
        "M106 P3 S255.000000000",
        "fan_mismatch",
    );
    check_bad(
        &p,
        out.clone(),
        "M106 P0 S255.000000000",
        "M106 P0 S128.000000000",
        "fan_mismatch",
    );
    check_bad(
        &p,
        out.clone(),
        "G1 E-0.800000000 F1800.000000",
        "G1 E-0.900000000 F1800.000000",
        "retraction_mismatch",
    );
    check_bad(
        &p,
        out.clone(),
        "G1 E0.800000000 F1800.000000",
        "G1 E0.700000000 F1800.000000",
        "retraction_mismatch",
    );
    check_bad(
        &p,
        out.clone(),
        "G1 E0.800000000 F1800.000000",
        "G1 E0.800000000 F180.000000",
        "feed_mismatch",
    );
    // Retain command count and line/sidecar locations, but remove its physical
    // recovery. The independent parser must reject this inert substitution.
    check_bad(
        &p,
        out.clone(),
        "G1 E0.800000000 F1800.000000",
        "G4 P0",
        "retraction_mismatch",
    );
    check_bad(
        &p,
        out,
        "G1 E0.800000000 F1800.000000",
        "; removed recovery",
        "command_count",
    );
}

#[test]
fn ending_keeps_physical_shutdown_after_donor_end_marker_and_audits_final_target() {
    let (_t, p) = operating_execution();
    let limits = d::Limits::default();
    let out = l::emit(&p, &limits).unwrap();
    let report = l::audit(&p, out.gcode.as_bytes(), &out.sidecar, &limits).unwrap();
    let marker = p
        .machine
        .reference_gcode
        .lines()
        .position(|s| s == "; EXECUTABLE_BLOCK_END")
        .unwrap()
        + 1;
    assert_eq!(marker, 5433);
    // Independently enumerate all remaining non-comment bytes, rather than
    // reusing MachineProfile::ending's boundary implementation as the oracle.
    let tail: Vec<_> = p
        .machine
        .reference_gcode
        .lines()
        .enumerate()
        .skip(marker)
        .filter_map(|(i, s)| {
            let physical = s.split(';').next().unwrap().trim();
            (!physical.is_empty()).then_some((i + 1, physical))
        })
        .collect();
    assert_eq!(tail, vec![(5435, "M106 P3 S0")]);
    let bound_tail: Vec<_> = out
        .sidecar
        .commands
        .iter()
        .filter(|c| {
            c.origin.phase == l::Phase::Ending
                && c.origin.reference_line.is_some_and(|n| n > marker)
        })
        .map(|c| {
            (
                c.origin.reference_line.unwrap(),
                out.gcode.lines().nth(c.line - 1).unwrap(),
            )
        })
        .collect();
    assert_eq!(bound_tail, tail);
    let last = out.sidecar.commands.last().unwrap();
    assert_eq!(last.origin.phase, l::Phase::Ending);
    assert_eq!(last.origin.reference_line, Some(5435));
    assert!(matches!(
        last.event.kind,
        d::EventKind::Fan {
            channel: 3,
            fraction: 0.
        }
    ));
    assert_eq!(last.event.timing, d::Timing::OrderedState);
    let action = &p
        .machine_actions
        .iter()
        .find(|(i, _)| *i == last.event_index)
        .unwrap()
        .1;
    assert_eq!(action.snapshot_sha256, p.machine.snapshot_sha256);
    assert!(action.unresolved.is_empty());
    assert!(matches!(
        action.effects.as_slice(),
        [d::Event {
            kind: d::EventKind::Fan {
                channel: 3,
                fraction: 0.
            },
            ..
        }]
    ));
    assert!(action.source_sections.contains_key("gcode_macro M106"));

    // Recover the last explicit P3 target from actual bytes. This checks the
    // commanded shutdown target, not fan spin-down or unknown macro execution.
    let last_chamber_target = out
        .gcode
        .lines()
        .filter_map(|s| {
            let mut words = s.split_whitespace();
            if words.next() != Some("M106") {
                return None;
            }
            let args = words.collect::<Vec<_>>();
            if !args.contains(&"P3") {
                return None;
            }
            args.iter()
                .find_map(|w| w.strip_prefix('S'))
                .map(|v| v.parse::<f64>().unwrap() / 255.)
        })
        .last()
        .unwrap();
    assert_eq!(last_chamber_target, 0.);
    assert_eq!(report.checked_commands, p.events.len());
    let end_check = report.machine_comparison["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "ending")
        .unwrap();
    assert_eq!(
        end_check["reference"].as_array().unwrap().last().unwrap(),
        "M106 P3 S0"
    );
    assert_eq!(
        end_check["native"].as_array().unwrap().last().unwrap(),
        "M106 P3 S0"
    );
    assert!(!report.complete);
    assert!(report.advisory.iter().any(|s| s.contains("Box")));
    assert!(report.simulated_delivered_mm3.is_none());

    check_bad(
        &p,
        out.clone(),
        "M106 P3 S0\n",
        "M106 P3 S255\n",
        "machine_difference",
    );
    check_bad(
        &p,
        out.clone(),
        "M106 P3 S0\n",
        "M106 P2 S0\n",
        "machine_difference",
    );
    check_bad(
        &p,
        out,
        "M106 P3 S0\n",
        "; removed shutdown\n",
        "command_count",
    );
}

#[test]
fn operating_policy_cannot_change_bound_values_or_double_apply_a_pair() {
    let (_t, p) = operating_execution();
    let mut options = p.options.clone();
    options
        .operating_policy
        .as_mut()
        .unwrap()
        .retraction
        .length_mm = 0.9;
    assert_eq!(
        l::prepare(&p.schedule, &p.machine, &options, &d::Limits::default())
            .unwrap_err()
            .code,
        "operating_policy_changed"
    );
    let mut wrong_source = p.options.clone();
    wrong_source
        .operating_policy
        .as_mut()
        .unwrap()
        .fans
        .chamber_channel
        .effect_line = 14;
    assert_eq!(
        l::prepare(
            &p.schedule,
            &p.machine,
            &wrong_source,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "operating_policy_changed"
    );
    let mut changed = p.clone();
    let i = changed
        .origins
        .iter()
        .position(|o| o.phase == l::Phase::Retract)
        .unwrap();
    changed.events.insert(i, changed.events[i].clone());
    changed.origins.insert(i, changed.origins[i].clone());
    changed.sha256 = changed.content_hash().unwrap();
    assert_eq!(
        changed.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
    let d::ScheduleSource::Native { intent } = &p.schedule.source else {
        panic!("native")
    };
    let descending = d::ScheduledPlan::from_native(
        intent,
        &[
            "base".into(),
            "support".into(),
            "thin".into(),
            "ramp-a".into(),
            "ramp-b".into(),
        ],
        &d::Limits::default(),
    )
    .unwrap();
    assert_eq!(
        l::prepare(&descending, &p.machine, &p.options, &d::Limits::default())
            .unwrap_err()
            .code,
        "operating_layer_order"
    );
}

#[test]
fn missing_operating_field_is_not_a_default_and_profile_reads_are_bounded() {
    let (t, schedule) = setup();
    let d::ScheduleSource::Native { intent } = &schedule.source else {
        panic!("native")
    };
    let mut request = intent
        .manufacturing
        .single()
        .unwrap()
        .request()
        .declaration()
        .clone();
    let mut filament: serde_json::Value =
        serde_json::from_slice(&fs::read(&request.material.profile.path).unwrap()).unwrap();
    filament
        .as_object_mut()
        .unwrap()
        .remove("filament_deretraction_speed");
    let path = t.0.join("missing-recovery-profile.json");
    fs::write(&path, serde_json::to_vec(&filament).unwrap()).unwrap();
    request.material.profile = evidence::artifact(&path).unwrap();
    let frozen = m::freeze(&t.0, request).unwrap();
    let err = l::resolve_operating_policy(&frozen, &machine(), &d::Limits::default()).unwrap_err();
    assert_eq!(err.code, "operating_profile");
    assert!(err.message.contains("filament_deretraction_speed"));
    let mut tiny = d::Limits::default();
    tiny.max_document_bytes = 32;
    assert_eq!(
        l::resolve_operating_policy(intent.manufacturing.single().unwrap(), &machine(), &tiny)
            .unwrap_err()
            .code,
        "budget_exceeded"
    );
    fs::write(path, "{}").unwrap();
    assert_eq!(
        l::resolve_operating_policy(&frozen, &machine(), &d::Limits::default())
            .unwrap_err()
            .code,
        "stale_hash"
    );
}

fn artwork_source(root: &Path, r: &mut m::PlanRequest) {
    fs::create_dir(root.join("inputs")).unwrap();
    fs::copy(root.join("cad/opening.stl"), root.join("inputs/source.stl")).unwrap();
    let source = evidence::artifact(&root.join("inputs/source.stl")).unwrap();
    image::RgbImage::from_pixel(1, 1, image::Rgb([255, 255, 255]))
        .save(root.join("reference.png"))
        .unwrap();
    let reference = evidence::artifact(&root.join("reference.png")).unwrap();
    let recipe = json!({"schema":"3dp/recipe/1","name":"lowering-artwork-opening","references":[{"name":"nominal","direction":"-Y","image":reference}],
        "size":{"height_mm":2.,"tolerance_mm":0.2},"construction":{"kind":"solid","components":"preserve","cavities":"preserve","openings":"preserve"},
        "materials":[{"name":"example-polymer","display_rgb":"#ffffff"}],"regions":[],"protected_features":[{"name":"opening","kind":"opening","intent":"Preserve the four millimetre centre opening."}],
        "bed":{"floor_cut_mm":0},"repair":{"dilation_mm":0,"smooth_mm":0,"pitch_mm":0.1,"closing_steps":0,"remesh_mm":null,"rescale_input":false},"text":[],
        "process":{"nozzle_mm":0.4,"printer_profile":r.machine.profile,"process_profile":r.process.profile},"filaments":{"example":r.material.profile},
        "output":{"mode":"mapped","material_to_filament":{"example-polymer":"example"}},"budgets":{"max_iterations":1,"max_generations":0,"timeout_s":60,"memory_gib":1,"disk_gib":1}});
    evidence::write_json(&root.join("recipe.json"), &recipe).unwrap();
    let recipe = evidence::artifact(&root.join("recipe.json")).unwrap();
    threedp_rs::recipe::load(&recipe.path).unwrap();
    evidence::write_json(&root.join("job.json"),&json!({"schema":"3dp/job/1","units":"mm","up":"Z","height_mm":2.,"palette":"example-polymer:#ffffff","source":source,"colour_source":source,"references":{},"recipe":recipe})).unwrap();
    let lock = evidence::JobLock::acquire(root).unwrap();
    let attempt=evidence::Attempt::begin(root,"import",json!({"source":source,"scope":"authored analytic software input; no topology qualification"})).unwrap();
    let result = attempt.path.join("result.json");
    let mesh_path = attempt.path.join("normalized.stl");
    fs::copy(&source.path, &mesh_path).unwrap();
    let mesh = evidence::artifact(&mesh_path).unwrap();
    attempt.run(|_,record|{record["candidate"]=json!({"id":record["attempt"],"mesh":mesh,"source_matrix":m::IDENTITY,"checks_passed":false});record["ok"]=json!(false);Ok(())}).unwrap();
    drop(lock);
    r.source = m::WorkspaceSource::Artwork {
        job: evidence::artifact(&root.join("job.json")).unwrap(),
        candidate_record: evidence::artifact(&result).unwrap(),
        source_to_nominal: m::IDENTITY,
    };
    r.objects[0].geometry.artifact = mesh.clone();
    for f in &mut r.features {
        if f.object_id == "model" {
            if let m::FeatureMapping::Direct { geometry, .. } = &mut f.mapping {
                geometry.artifact = mesh.clone();
            }
        }
    }
    r.requirements = vec![r.requirements[2].clone()];
    r.requirements[0].origin.document = recipe;
    r.requirements[0].origin.pointer = "/protected_features/0/intent".into();
}

#[test]
fn print_start_accounts_for_every_source_command_and_all_loop_waits() {
    let m = machine();
    let action = l::resolve_machine_command(
        &m,
        "PRINT_START BED=45 HOTEND=220 CHAMBER=0 EXTRUDER=0",
        &d::Limits::default(),
    )
    .unwrap();
    let body = m.capture["config"]["gcode_macro PRINT_START"]["gcode"]
        .as_str()
        .unwrap();
    for (i, line) in body.lines().enumerate() {
        let template = line.trim();
        if template.is_empty() || template.starts_with("{%") || template.starts_with('#') {
            continue;
        }
        let sources: Vec<_> = action
            .source_commands
            .iter()
            .filter(|s| s.section == "gcode_macro PRINT_START" && s.line == i + 1)
            .collect();
        let count = if template.contains("{i}") || template == "G4 P100" {
            16
        } else {
            1
        };
        assert_eq!(
            sources.len(),
            count,
            "unaccounted source line {}: {}",
            i + 1,
            template
        );
        for source in sources {
            assert_eq!(source.template, template);
            assert!(source.effect_end > source.effect_start);
            assert!(source.effect_end <= action.effects.len());
        }
    }
    let writes: Vec<_> = action
        .source_commands
        .iter()
        .filter(|s| s.command.starts_with("SAVE_VARIABLE "))
        .collect();
    assert_eq!(writes.len(), 18);
    assert!(
        writes
            .iter()
            .any(|s| s.command == "SAVE_VARIABLE VARIABLE=retry_step VALUE=None")
    );
    let waits: Vec<_> = action
        .source_commands
        .iter()
        .filter(|s| s.section == "gcode_macro PRINT_START" && s.command == "G4 P100")
        .collect();
    let total: f64 = waits
        .iter()
        .map(|s| match action.effects[s.effect_start].timing {
            d::Timing::Dwell { seconds } => seconds,
            _ => panic!("lost known dwell"),
        })
        .sum();
    assert!((total - 1.6).abs() < 1e-12);
    assert!(waits.iter().all(|s| !s.conditions.is_empty()));
    assert!(action.effects.iter().any(
        |e| matches!(&e.kind,d::EventKind::Opaque{command,..} if command=="CLEAR_TOOLCHANGE_STATE")
    ));
    assert!(
        action
            .unresolved
            .iter()
            .any(|s| s.contains("CLEAR_TOOLCHANGE_STATE"))
    );
}

#[test]
fn selection_history_is_discoverable_without_any_gcode_file() {
    let temp = Temp::new();
    let parent = temp.0.join("print");
    fs::create_dir(&parent).unwrap();
    assert_eq!(
        readiness::current_selection_in(&parent).unwrap()["expected_selection"],
        "none"
    );
    fs::create_dir(parent.join("selections")).unwrap();
    let deleted = json!({"path":parent.join("0001-old/deleted.gcode"),"sha256":"f".repeat(64)});
    evidence::write_json(&parent.join("selections/000001.json"),&json!({"schema":"3dp/slice-selection/1","gcode":deleted,"summary":deleted,"record":deleted})).unwrap();
    assert_eq!(
        readiness::current_selection_in(&parent).unwrap()["expected_selection"],
        evidence::digest(&parent.join("selections/000001.json")).unwrap()
    );
    fs::create_dir(parent.join("0002-failed-no-output")).unwrap();
    assert_eq!(
        readiness::current_selection_in(&parent).unwrap()["selected"]["gcode"],
        deleted
    );
}

#[test]
fn actual_reference_fan_and_retraction_differences_are_unqualified_not_hidden() {
    let (_t, p) = execution();
    let limits = d::Limits::default();
    let out = l::emit(&p, &limits).unwrap();
    let audit = l::audit(&p, out.gcode.as_bytes(), &out.sidecar, &limits).unwrap();
    let checks = audit.machine_comparison["checks"].as_array().unwrap();
    for id in ["fan_policy", "retraction_policy"] {
        let row = checks.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(row["state"], "unqualified_difference");
        assert!(row["qualification"].is_null());
        assert!(
            audit
                .unresolved
                .iter()
                .any(|s| s.starts_with(&format!("reference_difference/{id}:")))
        );
    }
    let fans = audit.machine_comparison["reference"]["fan_changes"]
        .as_array()
        .unwrap();
    assert!(fans.iter().any(|f| f["at"]["line"] == 188
        && f["channel"] == 0
        && f["fraction"].as_f64() == Some(1.)));
    assert!(fans.iter().any(|f| f["at"]["line"] == 417
        && f["channel"] == 2
        && f["fraction"].as_f64() == Some(1.)));
    assert!(
        !audit.machine_comparison["reference"]["retractions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        audit.machine_comparison["native"]["retractions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let startup = checks
        .iter()
        .find(|r| r["id"] == "startup_and_prime")
        .unwrap();
    assert_eq!(startup["state"], "source_rule_conformant");
    assert_ne!(startup["reference"], startup["native"]);
    assert_eq!(startup["qualification"]["total_layers"], 4);
    let layer = checks.iter().find(|r| r["id"] == "first_layer").unwrap();
    assert_eq!(layer["reference"]["stratum_height_mm"].as_f64(), Some(0.2));
    assert_eq!(layer["native"]["z_mm"].as_f64(), Some(0.2));
    assert!(!audit.complete);
}

#[test]
fn artwork_publication_uses_real_attempt_lifecycle_and_keeps_status_healthy() {
    let (t, s) = setup_layout(true);
    let limits = d::Limits::default();
    let p = l::prepare(&s, &machine(), &l::ProcessOptions::default(), &limits).unwrap();
    let out = l::emit(&p, &limits).unwrap();
    let job_before = fs::read(t.0.join("job.json")).unwrap();
    let dir = t.0.join("attempts/0002-slice-native");
    let published = l::publish(&dir, &p, &out, &limits).unwrap();
    assert_eq!(published["selection_eligible"], false);
    assert!(dir.join("start.json").is_file());
    assert!(dir.join("result.json").is_file());
    let record = threedp_rs::jobs::attempt_record(&dir.join("result.json"));
    assert_eq!(record["schema"], "3dp/attempt/1");
    assert_eq!(record["command"], "slice-native");
    assert_eq!(record["state"], "needs_attention");
    assert_eq!(
        record["job_spec"],
        json!(evidence::artifact(&t.0.join("job.json")).unwrap())
    );
    assert_eq!(record["native_summary"], published["native_bundle"]);
    assert_eq!(fs::read(t.0.join("job.json")).unwrap(), job_before);
    assert_eq!(l::read_package(&dir, &limits).unwrap().output, out);
    let status = threedp_rs::status::report(&t.0, true, 100).unwrap();
    assert_eq!(status["history_healthy"], true);
    assert_eq!(status["attempt_count"], 2);
    assert_eq!(status["history_problems"], json!([]));
    let gcode = dir.join("native.gcode");
    assert_eq!(
        readiness::current_selection(&gcode).unwrap()["expected_selection"],
        "none"
    );
    assert_eq!(
        readiness::current_selection_in(&t.0.join("attempts")).unwrap()["expected_selection"],
        "none"
    );
    // A retained selection folder is metadata outside attempts, never a bogus
    // third engine attempt. This is a history fixture, not a native eligibility claim.
    fs::create_dir(t.0.join("slice-selections")).unwrap();
    evidence::write_json(&t.0.join("slice-selections/000001.json"),&json!({"schema":"3dp/slice-selection/1","gcode":evidence::artifact(&gcode).unwrap(),"summary":evidence::artifact(&dir.join("summary.json")).unwrap(),"record":evidence::artifact(&dir.join("slice-record.json")).unwrap()})).unwrap();
    assert_eq!(
        readiness::current_selection_in(&t.0.join("attempts")).unwrap()["expected_selection"],
        evidence::digest(&t.0.join("slice-selections/000001.json")).unwrap()
    );
    assert_eq!(
        threedp_rs::status::report(&t.0, true, 100).unwrap()["history_healthy"],
        true
    );
    assert_eq!(
        readiness::select_cas(
            &gcode,
            "offline review",
            &evidence::digest(&t.0.join("slice-selections/000001.json")).unwrap()
        )
        .unwrap_err()
        .code,
        "slice_not_ready"
    );
    assert_eq!(
        l::publish(&dir, &p, &out, &limits).unwrap_err().code,
        "publication_conflict"
    );
    let mut broken: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("result.json")).unwrap()).unwrap();
    broken["job_spec"]["sha256"] = json!("0".repeat(64));
    fs::write(
        dir.join("result.json"),
        serde_json::to_vec(&broken).unwrap(),
    )
    .unwrap();
    assert_eq!(
        l::read_package(&dir, &limits).err().unwrap().code,
        "attempt_mismatch"
    );
}
fn rebind(o: &mut l::LoweredOutput) {
    o.sidecar.gcode_sha256 = evidence::digest_bytes(o.gcode.as_bytes());
    o.sidecar.sha256 = o.sidecar.content_hash().unwrap();
}
fn check_bad(p: &l::ExecutionPlan, mut o: l::LoweredOutput, from: &str, to: &str, code: &str) {
    assert!(o.gcode.contains(from));
    o.gcode = o.gcode.replacen(from, to, 1);
    rebind(&mut o);
    assert_eq!(
        l::audit(p, o.gcode.as_bytes(), &o.sidecar, &d::Limits::default())
            .unwrap_err()
            .code,
        code
    );
}

#[test]
fn interleaved_model_support_width_ramp_reopens_with_independent_command_volumes() {
    let (_t, p) = execution();
    let limits = d::Limits::default();
    let out = l::emit(&p, &limits).unwrap();
    let report = l::audit(&p, out.gcode.as_bytes(), &out.sidecar, &limits).unwrap();
    assert!(report.nominal_geometry_verified);
    assert!(report.simulated_delivered_mm3.is_none());
    assert_eq!(
        report.native_process["operating_conformance"]["state"],
        "not_requested"
    );
    assert_eq!(
        report.native_process["operating_conformance"]["terminal_shutdown"]["state"],
        "source_rule_conformant"
    );
    let native: Vec<_> = out
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::Deposition)
        .collect();
    assert_eq!(
        native
            .iter()
            .map(|c| c.event.stratum.as_ref().unwrap().height_mm)
            .collect::<Vec<_>>(),
        vec![0.2, 0.12, 0.16, 0.2, 0.2]
    );
    assert_eq!(native[2].event.object_id.as_deref(), Some("pin"));
    assert_eq!(native[2].event.extrusion_role, d::ExtrusionRole::Support);
    assert_eq!(
        native[4].event.profile.width.as_ref().unwrap().value_mm,
        0.6
    );
    // Actual emitted/rounded nozzle Z minus explicit bead height minus pin Z;
    // this is command geometry, not a physically measured support gap.
    let z = |c: &l::CommandSpan| {
        out.gcode
            .lines()
            .nth(c.line - 1)
            .unwrap()
            .split_whitespace()
            .find_map(|w| w.strip_prefix('Z'))
            .unwrap()
            .parse::<f64>()
            .unwrap()
    };
    let gap = z(native[3])
        - native[3]
            .event
            .profile
            .extrusion_height
            .as_ref()
            .unwrap()
            .value_mm
        - z(native[2]);
    assert!((gap - 0.2).abs() < 1e-12);
    let expected: f64 = [(0.4, 0.2), (0.4, 0.12), (0.4, 0.16), (0.4, 0.2), (0.6, 0.2)]
        .into_iter()
        .map(|(w, h)| 4. * (w * h - (1. - std::f64::consts::PI / 4.) * h * h))
        .sum();
    assert!((report.deposited_command_mm3 - 0.98 * expected).abs() < 1e-8);
    assert!(!report.complete);
    assert!(
        report
            .advisory
            .iter()
            .any(|s| s.contains("BOX_PRINT_START"))
    );
    assert_eq!(out, l::emit(&p, &limits).unwrap());
}

#[test]
fn wrong_modes_resets_flow_bounds_and_metadata_cannot_be_rehashed_into_success() {
    let (_t, p) = execution();
    let o = l::emit(&p, &d::Limits::default()).unwrap();
    check_bad(&p, o.clone(), "G92 E0\n", "G92 E1\n", "state_reset");
    // The first M83 belongs to retained startup, so alter the explicit reset occurrence.
    check_bad(
        &p,
        o.clone(),
        "G90\nM83\nG92",
        "G90\nM82\nG92",
        "state_reset",
    );
    check_bad(&p, o.clone(), "M221 S100\n", "M221 S101\n", "state_reset");
    check_bad(
        &p,
        o.clone(),
        "; HEIGHT:0.12\n",
        "; HEIGHT:0.20\n",
        "profile_mismatch",
    );
    check_bad(
        &p,
        o.clone(),
        "; HEIGHT:0.12\n",
        "; absent height\n",
        "missing_profile",
    );
    let cmd = o
        .sidecar
        .commands
        .iter()
        .find(|c| c.origin.phase == l::Phase::Travel)
        .unwrap();
    let original = o.gcode.lines().nth(cmd.line - 1).unwrap();
    let altered = original.replacen("X158.000000", "X999.000000", 1);
    assert_ne!(original, altered);
    check_bad(&p, o.clone(), original, &altered, "geometry_mismatch");
    let mut shifted = o.clone();
    shifted.sidecar.commands[0].line += 1;
    shifted.sidecar.sha256 = shifted.sidecar.content_hash().unwrap();
    assert_eq!(
        l::audit(
            &p,
            shifted.gcode.as_bytes(),
            &shifted.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "subspan_mismatch"
    );
    let mut stale = o.clone();
    stale.gcode.push_str("; changed output\n");
    assert_eq!(
        l::audit(
            &p,
            stale.gcode.as_bytes(),
            &stale.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "stale_hash"
    );
}

#[test]
fn forged_execution_and_double_compensation_are_rejected() {
    let (_t, s) = setup();
    let mut options = l::ProcessOptions::default();
    options.planner_pressure_compensation = true;
    assert_eq!(
        l::prepare(&s, &machine(), &options, &d::Limits::default())
            .unwrap_err()
            .code,
        "double_compensation"
    );
    let mut p = l::prepare(
        &s,
        &machine(),
        &l::ProcessOptions::default(),
        &d::Limits::default(),
    )
    .unwrap();
    let i = p
        .origins
        .iter()
        .position(|o| o.phase == l::Phase::Deposition)
        .unwrap();
    p.events[i].spans[0].end.0[0] = 999.;
    p.sha256 = p.content_hash().unwrap();
    assert_eq!(
        p.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
}

#[test]
fn captured_macro_temperature_fan_acceleration_and_unknowns_have_real_events() {
    let m = machine();
    let limits = d::Limits::default();
    let nozzle = l::resolve_machine_command(&m, "M109 S220", &limits).unwrap();
    assert_eq!(nozzle.effects.len(), 2);
    assert!(nozzle.unresolved.is_empty());
    assert!(matches!(
        nozzle.effects[0].kind,
        d::EventKind::Temperature {
            target_c: 220.,
            wait: false,
            ..
        }
    ));
    assert!(
        matches!(nozzle.effects[1].kind,d::EventKind::Wait{ref condition} if condition.contains("[220,221]"))
    );
    assert!(matches!(
        nozzle.effects[1].timing,
        d::Timing::Barrier {
            duration_s: None,
            ..
        }
    ));
    let chamber = l::resolve_machine_command(&m, "M191 S30", &limits).unwrap();
    assert!(
        matches!(chamber.effects[1].kind,d::EventKind::Wait{ref condition} if condition.contains("28"))
    );
    let zero = l::resolve_machine_command(&m, "M191 S0", &limits).unwrap();
    assert_eq!(zero.effects.len(), 1);
    let fan = l::resolve_machine_command(&m, "M106 P4 S128", &limits).unwrap();
    assert!(matches!(
        fan.effects[0].kind,
        d::EventKind::Fan {
            channel: 4,
            fraction: 1.
        }
    ));
    let accel = l::resolve_machine_command(&m, "M204 S1000", &limits).unwrap();
    assert!(
        matches!(&accel.effects[1].kind,d::EventKind::State{parameters,..} if parameters["ACCEL_TO_DECEL"]==500.)
    );
    for command in ["M106 P1 S100", "M109 R220", "M141 S66", "M204 S20001"] {
        assert!(
            l::resolve_machine_command(&m, command, &limits).is_err(),
            "accepted {command}"
        );
    }
    let start = l::resolve_machine_command(
        &m,
        "PRINT_START BED=45 HOTEND=220 CHAMBER=0 EXTRUDER=0",
        &limits,
    )
    .unwrap();
    assert!(
        start.effects.iter().any(
            |e| matches!(&e.kind,d::EventKind::Opaque{command,..} if command=="BOX_PRINT_START")
        )
    );
    assert!(
        start
            .effects
            .iter()
            .any(|e| e.raw_command.as_deref() == Some("G1 E80 F300"))
    );
    assert!(start.effects.iter().any(
        |e| matches!(&e.kind,d::EventKind::Wait{condition} if condition.contains("[220,221]"))
    ));
    assert!(!start.unresolved.is_empty());
    assert!(
        start
            .source_sections
            .contains_key("gcode_macro CLEAR_NOZZLE")
    );
}

#[test]
fn bounded_persisted_package_is_atomic_and_blocking_rows_keep_selection_closed() {
    let (t, p) = execution();
    let limits = d::Limits::default();
    let out = l::emit(&p, &limits).unwrap();
    fs::create_dir(t.0.join("print")).unwrap();
    let dir = t.0.join("print/0001-native");
    let published = l::publish(&dir, &p, &out, &limits).unwrap();
    assert_eq!(published["selection_eligible"], false);
    // Default options declare no plate kind: the captured reference start
    // arguments are carried and plate_kind_undeclared blocks; macro runtime
    // rows are advisory and are not what keeps the package closed.
    assert!(
        p.unresolved
            .iter()
            .any(|s| s.starts_with("plate_kind_undeclared:"))
    );
    assert!(!p.advisory.is_empty());
    let saved = l::read_package(&dir, &limits).unwrap();
    assert_eq!(saved.output, out);
    assert_eq!(saved.execution, p);
    assert_eq!(readiness::slice_readiness(&dir)["state"], "blocked");
    assert_eq!(
        readiness::select_cas(&dir.join("native.gcode"), "reviewed offline", "none")
            .unwrap_err()
            .code,
        "slice_not_ready"
    );
    assert_eq!(
        l::publish(&dir, &p, &out, &limits).unwrap_err().code,
        "publication_conflict"
    );
    let mut tiny = limits.clone();
    tiny.max_document_bytes = 16;
    assert_eq!(
        l::read_package(&dir, &tiny).err().unwrap().code,
        "budget_exceeded"
    );
    fs::write(
        dir.join("native.gcode"),
        out.gcode.replace("G92 E0", "G92 E1"),
    )
    .unwrap();
    assert_eq!(
        l::read_package(&dir, &limits).err().unwrap().code,
        "stale_hash"
    );
}

#[test]
fn cas_compares_current_history_under_workspace_lock_before_publication() {
    let (t, p) = execution();
    let limits = d::Limits::default();
    let out = l::emit(&p, &limits).unwrap();
    fs::create_dir(t.0.join("print")).unwrap();
    let dir = t.0.join("print/0001-native");
    l::publish(&dir, &p, &out, &limits).unwrap();
    fs::create_dir(t.0.join("print/selections")).unwrap();
    let previous = t.0.join("print/selections/000001.json");
    // A constructed legacy history token, not a claim that this incomplete
    // package ever passed selection. All referenced bytes are actual outputs.
    fs::write(&previous,serde_json::to_vec(&json!({"schema":"3dp/slice-selection/1","reason":"history token regression only",
        "gcode":evidence::artifact(&dir.join("native.gcode")).unwrap(),"summary":evidence::artifact(&dir.join("summary.json")).unwrap(),"record":evidence::artifact(&dir.join("slice-record.json")).unwrap()})).unwrap()).unwrap();
    assert_eq!(
        readiness::select_cas(&dir.join("native.gcode"), "reviewed", "none")
            .unwrap_err()
            .code,
        "selection_conflict"
    );
    assert_eq!(
        fs::read_dir(t.0.join("print/selections")).unwrap().count(),
        1
    );
    let lock = evidence::JobLock::acquire(&t.0).unwrap();
    assert_eq!(
        readiness::select_cas(
            &dir.join("native.gcode"),
            "reviewed",
            &evidence::digest(&previous).unwrap()
        )
        .unwrap_err()
        .code,
        "job_busy"
    );
    drop(lock);
}

#[test]
fn rehashed_missing_profile_and_changed_model_feature_cannot_reopen() {
    let (_t, p) = execution();
    let mut out = l::emit(&p, &d::Limits::default()).unwrap();
    let c = out
        .sidecar
        .commands
        .iter_mut()
        .find(|c| {
            c.origin.native_path.as_deref() == Some("ramp-a")
                && c.origin.phase == l::Phase::Deposition
        })
        .unwrap();
    assert_eq!(c.origin.phase, l::Phase::Deposition);
    assert_eq!(c.origin.native_path.as_deref(), Some("ramp-a"));
    assert_eq!(c.origin.native_span, Some(0));
    assert_eq!(c.event.object_id.as_deref(), Some("model"));
    assert_eq!(c.event.kind, d::EventKind::Motion);
    assert_eq!(
        c.event.profile.extrusion_height.as_ref().unwrap().value_mm,
        0.2
    );
    assert_eq!(c.event.spans.len(), 1);
    c.event.profile.extrusion_height = None;
    out.sidecar.sha256 = out.sidecar.content_hash().unwrap();
    assert_eq!(
        l::audit(
            &p,
            out.gcode.as_bytes(),
            &out.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "subspan_mismatch"
    );
    let mut wire = serde_json::to_value(&p).unwrap();
    wire["events"][0]["execution_uncertain"] = json!(false);
    let mut changed: l::ExecutionPlan = serde_json::from_value(wire).unwrap();
    changed.unresolved.clear();
    changed.sha256 = changed.content_hash().unwrap();
    assert!(changed.validate(&d::Limits::default()).is_err());
    let roundtrip: l::ExecutionPlan =
        serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
    assert_eq!(roundtrip, p);
}

#[test]
fn current_selection_orders_numeric_history_and_reports_bad_history_in_assessment() {
    let (t, p) = execution();
    let limits = d::Limits::default();
    let out = l::emit(&p, &limits).unwrap();
    fs::create_dir(t.0.join("print")).unwrap();
    let dir = t.0.join("print/0001-native");
    l::publish(&dir, &p, &out, &limits).unwrap();
    let gcode = dir.join("native.gcode");
    assert_eq!(
        readiness::current_selection(&gcode).unwrap()["expected_selection"],
        "none"
    );
    assert_eq!(
        readiness::slice_readiness(&dir)["selection_state"]["expected_selection"],
        "none"
    );
    let folder = t.0.join("print/selections");
    fs::create_dir(&folder).unwrap();
    let mut record = json!({"schema":"3dp/slice-selection/1","reason":"constructed numeric history regression; no eligibility claim",
        "gcode":evidence::artifact(&gcode).unwrap(),"summary":evidence::artifact(&dir.join("summary.json")).unwrap(),"record":evidence::artifact(&dir.join("slice-record.json")).unwrap()});
    fs::write(
        folder.join("999999.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    record["reason"] = json!("newer numeric token");
    fs::write(
        folder.join("1000000.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let current = readiness::current_selection(&gcode).unwrap();
    assert_eq!(
        current["expected_selection"],
        evidence::digest(&folder.join("1000000.json")).unwrap()
    );
    assert_eq!(current["selected"]["reason"], "newer numeric token");
    fs::write(folder.join("invalid.json"), b"{}").unwrap();
    assert_eq!(
        readiness::current_selection(&gcode).unwrap_err().code,
        "invalid_history"
    );
    assert_eq!(
        readiness::slice_readiness(&dir)["selection_state"]["state"],
        "error"
    );
    assert_eq!(
        readiness::select_cas(&gcode, "reviewed", "none")
            .unwrap_err()
            .code,
        "invalid_history"
    );
}

#[test]
fn native_object_ranges_preserve_interleaved_pin_identity_and_end_before_terminal_controls() {
    let (t, s) = setup();
    let p = with_operating(&s, l::CoolingMode::Unchanged);
    let (out, report) = checked(&p);
    let markers: Vec<_> = out
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::ObjectBoundary)
        .collect();
    assert_eq!(markers.len(), 8); // four native visits; contiguous ramp remains one visit
    let expected = [
        ("model", true),
        ("model", false),
        ("model", true),
        ("model", false),
        ("pin", true),
        ("pin", false),
        ("model", true),
        ("model", false),
    ];
    for (c, (id, start)) in markers.iter().zip(expected) {
        let verb = if start { "START" } else { "END" };
        assert_eq!(
            out.gcode.lines().nth(c.line - 1).unwrap(),
            format!(
                "EXCLUDE_OBJECT_{verb} NAME=fslicer_{}",
                evidence::digest_bytes(id.as_bytes())
            )
        );
        assert_eq!(c.event.object_id.as_deref(), Some(id));
        assert_eq!(c.event.source_line, None);
        assert_eq!(c.origin.reference_line, None); // rule provenance is not donor command identity
        assert!(
            matches!(&c.event.kind, d::EventKind::State { command, parameters, raw_arguments } if command == &format!("EXCLUDE_OBJECT_{verb}") && parameters.is_empty() && raw_arguments.starts_with("NAME=fslicer_"))
        );
        assert_eq!(c.event.timing, d::Timing::OrderedState);
        assert!(c.event.execution_uncertain);
        assert!(c.event.spans.is_empty());
        assert_eq!(c.event.feed_mm_s, None);
        assert_eq!(c.event.volumes.desired_mm3, Some(0.));
        assert_eq!(c.event.volumes.commanded_mm3, Some(0.));
        assert_eq!(c.event.volumes.deposited_command_mm3, Some(0.));
        assert_eq!(c.event.volumes.simulated_delivered_mm3, None);
        let metadata = out.gcode.lines().nth(c.line - 2).unwrap();
        assert!(metadata.starts_with("; FSLICER_META "));
        let meta: serde_json::Value =
            serde_json::from_str(metadata.trim_start_matches("; FSLICER_META ")).unwrap();
        assert_eq!(meta["object"], id);
    }
    assert_eq!(markers[4].event.extrusion_role, d::ExtrusionRole::Support);
    let pin = p
        .object_markers
        .bindings
        .iter()
        .find(|b| b.object.id == "pin")
        .unwrap();
    assert_eq!(pin.object.role, d::ObjectRole::SacrificialPin);
    let last = out
        .sidecar
        .commands
        .iter()
        .rposition(|c| c.origin.phase == l::Phase::Deposition)
        .unwrap();
    assert_eq!(&out.sidecar.commands[last + 1], *markers.last().unwrap());
    assert_eq!(out.sidecar.commands[last + 2].origin.phase, l::Phase::Wipe);
    assert_eq!(
        out.sidecar.commands[last + 3].origin.phase,
        l::Phase::Retract
    );
    assert_eq!(out.sidecar.commands[last + 4].origin.phase, l::Phase::Lift);
    assert_eq!(out.sidecar.commands[last + 5].origin.phase, l::Phase::Lift);
    assert!(
        !out.sidecar.commands[last + 1..]
            .iter()
            .any(|c| c.origin.phase == l::Phase::Recover)
    );
    assert_eq!(
        report.native_process["terminal_outstanding_filament_mm"],
        0.8
    );
    assert!(
        (report.desired_mm3
            - s.events
                .iter()
                .map(|e| e.volumes.desired_mm3.unwrap())
                .sum::<f64>())
        .abs()
            < 1e-10
    );
    assert!((report.deposited_command_mm3 - 0.98 * report.desired_mm3).abs() < 1e-8);
    let conformance = &report.native_process["object_marker_conformance"];
    assert_eq!(conformance["balanced"], true);
    assert_eq!(conformance["markers"].as_array().unwrap().len(), 8);
    assert_eq!(
        conformance["source"]["config_sha256"],
        m::canonical_hash(&p.machine.capture["config"]["exclude_object"]).unwrap()
    );
    assert_eq!(conformance["source"]["schedule_sha256"], s.sha256);
    assert_eq!(conformance["source"]["final_end_reference_line"], 5398);
    assert!(
        p.machine
            .reference_gcode
            .lines()
            .nth(5397)
            .unwrap()
            .starts_with("EXCLUDE_OBJECT_END ")
    );
    assert!(
        p.machine
            .reference_gcode
            .lines()
            .nth(5408)
            .unwrap()
            .starts_with(';')
    );
    let check = report.machine_comparison["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "object_marker_derivation")
        .unwrap();
    assert_eq!(check["state"], "source_rule_conformant");
    assert_ne!(check["reference"], check["native"]);
    // Default options declare no plate kind (plate_kind_undeclared) and the
    // unconditional exclude_object runtime row stays blocking (I10 keeps it);
    // the marker bytes above were checked exactly.
    assert!(!report.complete);
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.starts_with("plate_kind_undeclared:"))
    );
    assert!(
        report
            .unresolved
            .iter()
            .any(|s| s.starts_with("object_exclusion_execution:"))
    );
    assert!(report.advisory.iter().any(|s| s.contains("Box")));
    let saved = t.0.join("object-markers-execution.json");
    fs::write(&saved, serde_json::to_vec_pretty(&p).unwrap()).unwrap();
    let reopened = l::ExecutionPlan::read(&saved, &d::Limits::default()).unwrap();
    assert_eq!(reopened, p);
    let sidecar: l::Sidecar =
        serde_json::from_slice(&serde_json::to_vec_pretty(&out.sidecar).unwrap()).unwrap();
    assert_eq!(sidecar, out.sidecar);
    assert_eq!(l::emit(&reopened, &d::Limits::default()).unwrap(), out);
    assert_eq!(
        l::audit(
            &reopened,
            out.gcode.as_bytes(),
            &sidecar,
            &d::Limits::default()
        )
        .unwrap(),
        report
    );
}

#[test]
fn object_marker_rehashed_name_balance_order_and_source_forgery_are_rejected() {
    let (_t, s) = setup();
    let p = with_operating(&s, l::CoolingMode::Unchanged);
    let out = l::emit(&p, &d::Limits::default()).unwrap();
    let markers: Vec<_> = out
        .sidecar
        .commands
        .iter()
        .filter(|c| c.origin.phase == l::Phase::ObjectBoundary)
        .collect();
    let first = markers[0];
    let end = markers[1];
    let lines: Vec<_> = out.gcode.lines().map(str::to_string).collect();
    for (line, raw, code) in [
        (
            first.line,
            format!(
                "EXCLUDE_OBJECT_START NAME=fslicer_{}",
                evidence::digest_bytes(b"pin")
            ),
            "object_markers",
        ),
        (first.line, lines[end.line - 1].clone(), "object_markers"),
        (end.line, lines[first.line - 1].clone(), "object_markers"),
        (
            first.line,
            format!("{} EXTRA=1", lines[first.line - 1]),
            "object_markers",
        ),
        (
            first.line,
            lines[first.line - 1].replacen(" NAME=", "  NAME=", 1),
            "object_markers",
        ),
        (
            first.line,
            lines[first.line - 1].replacen(" NAME=", "\tNAME=", 1),
            "object_markers",
        ),
        (
            first.line,
            format!(" {}", lines[first.line - 1]),
            "object_markers",
        ),
        (
            end.line,
            format!("{} ", lines[end.line - 1]),
            "object_markers",
        ),
        (
            end.line,
            format!("{} ; added comment", lines[end.line - 1]),
            "object_markers",
        ),
        (
            end.line,
            format!("{}\r", lines[end.line - 1]),
            "object_markers",
        ),
        (end.line, "; missing end".into(), "command_count"),
        (first.line, "; missing start".into(), "command_count"),
    ] {
        let mut bad = out.clone();
        let mut changed = lines.clone();
        changed[line - 1] = raw;
        bad.gcode = changed.join("\n") + "\n";
        rebind(&mut bad);
        assert_eq!(
            l::audit(
                &p,
                bad.gcode.as_bytes(),
                &bad.sidecar,
                &d::Limits::default()
            )
            .unwrap_err()
            .code,
            code
        );
    }
    let mut swapped = out.clone();
    let mut changed = lines.clone();
    changed.swap(markers[4].line - 1, markers[6].line - 1); // balanced names alone cannot establish sequence
    swapped.gcode = changed.join("\n") + "\n";
    rebind(&mut swapped);
    assert_eq!(
        l::audit(
            &p,
            swapped.gcode.as_bytes(),
            &swapped.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "object_markers"
    );
    let mut late_end = out.clone();
    let terminal_end = markers.last().unwrap();
    let following_wipe = &out.sidecar.commands[terminal_end.event_index + 1];
    assert_eq!(following_wipe.origin.phase, l::Phase::Wipe);
    let mut changed = lines.clone();
    changed.swap(terminal_end.line - 1, following_wipe.line - 1);
    late_end.gcode = changed.join("\n") + "\n";
    rebind(&mut late_end);
    assert_eq!(
        l::audit(
            &p,
            late_end.gcode.as_bytes(),
            &late_end.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "invalid_command"
    );
    let mut all_renamed = out.clone();
    all_renamed.gcode = all_renamed.gcode.replace(
        &format!("fslicer_{}", evidence::digest_bytes(b"model")),
        "fslicer_wrong_but_consistent",
    );
    rebind(&mut all_renamed);
    assert_eq!(
        l::audit(
            &p,
            all_renamed.gcode.as_bytes(),
            &all_renamed.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "machine_difference"
    ); // DEFINE also cannot be rebound through raw bytes
    let mut forged = p.clone();
    forged.object_markers.bindings[0].firmware_name = "donor_name".into();
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
    let mut forged = p.clone();
    forged.object_markers.source["config_sha256"] = json!("0".repeat(64));
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged.validate(&d::Limits::default()).unwrap_err().code,
        "execution_mismatch"
    );
    let mut bad_map = out.clone();
    bad_map.sidecar.commands[first.event_index].event.object_id = Some("pin".into());
    bad_map.sidecar.sha256 = bad_map.sidecar.content_hash().unwrap();
    assert_eq!(
        l::audit(
            &p,
            bad_map.gcode.as_bytes(),
            &bad_map.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "subspan_mismatch"
    );
}

#[test]
fn arbitrary_native_ids_are_digest_encoded_without_gcode_injection() {
    let (t, s) = setup();
    let d::ScheduleSource::Native { intent } = &s.source else {
        panic!("native")
    };
    let adversarial = "model \"quote\\\nG91; ünicode NAME=pin";
    let mut request = intent
        .manufacturing
        .single()
        .unwrap()
        .request()
        .declaration()
        .clone();
    for o in &mut request.objects {
        if o.id == "model" {
            o.id = adversarial.into();
        }
    }
    for f in &mut request.features {
        if f.object_id == "model" {
            f.object_id = adversarial.into();
        }
    }
    let frozen = m::freeze(&t.0, request).unwrap();
    let mut paths = native_paths(&s);
    for p in &mut paths {
        if p.object_id == "model" {
            p.object_id = adversarial.into();
        }
    }
    let order: Vec<_> = paths.iter().map(|p| p.id.clone()).collect();
    let intent = d::DepositionPlan::new(
        &frozen,
        paths.into_iter().map(|p| (p.id.clone(), p)).collect(),
        vec![],
        &d::Limits::default(),
    )
    .unwrap();
    let schedule = d::ScheduledPlan::from_native(&intent, &order, &d::Limits::default()).unwrap();
    let p = with_operating(&schedule, l::CoolingMode::Unchanged);
    let (out, report) = checked(&p);
    let binding = p
        .object_markers
        .bindings
        .iter()
        .find(|b| b.object.id == adversarial)
        .unwrap();
    assert_eq!(
        binding.firmware_name,
        format!("fslicer_{}", evidence::digest_bytes(adversarial.as_bytes()))
    );
    assert!(
        binding
            .firmware_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    );
    let mut marker_count = 0;
    for line in out.gcode.lines().filter(|line| !line.starts_with(';')) {
        assert!(!line.contains(adversarial));
        assert_ne!(line, "G91");
        if line.starts_with("EXCLUDE_OBJECT_START ") || line.starts_with("EXCLUDE_OBJECT_END ") {
            assert_eq!(line.split_whitespace().count(), 2);
            marker_count += 1;
        }
    }
    assert_eq!(marker_count, 8);
    let native_id = report.native_process["object_marker_conformance"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["firmware_name"] == binding.firmware_name)
        .unwrap();
    assert_eq!(native_id["object"]["id"], adversarial);
}

#[test]
fn unassociated_generated_support_label_is_not_silently_assigned_model_exclusion() {
    let (_t, s) = setup();
    let mut paths = native_paths(&s);
    paths[0].role = d::ExtrusionRole::Support;
    let unsupported = reschedule(&s, paths);
    let err = l::prepare(
        &unsupported,
        &machine(),
        &l::ProcessOptions::default(),
        &d::Limits::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, "unsupported_object_association");
    assert!(err.message.contains("model"));
    assert!(err.message.contains("source association"));
}

#[test]
fn same_layer_model_pin_model_visits_have_real_incoming_travel_boundaries() {
    let (_t, s) = setup();
    let original = native_paths(&s);
    let mut before = original[0].clone();
    before.id = "same-layer-before".into();
    before.stratum.id = "same-layer-model-0.36".into();
    before.stratum.top_z_mm = 0.36;
    before.stratum.height_mm = original[2].stratum.height_mm;
    before.bead.height_mm = before.stratum.height_mm;
    before.points = vec![d::PointMm([96., 95., 0.36]), d::PointMm([100., 95., 0.36])];
    recalculate_volume(&mut before);
    let mut after = before.clone();
    after.id = "same-layer-after".into();
    after.points = vec![d::PointMm([104., 95., 0.36]), d::PointMm([108., 95., 0.36])];
    let schedule = reschedule(
        &s,
        vec![
            original[0].clone(), // preserve the source/profile-bound first slab
            before,
            original[2].clone(),
            after,
            original[3].clone(),
            original[4].clone(),
        ],
    );
    assert_eq!(schedule.events[0], s.events[0]);
    let first_slab = schedule.events[0].stratum.as_ref().unwrap();
    assert_eq!(first_slab.top_z_mm, 0.2);
    assert_eq!(first_slab.height_mm, 0.2);
    let p = with_operating(&schedule, l::CoolingMode::Unchanged);
    let (out, report) = checked(&p);
    let commands = &out.sidecar.commands;
    let transition_layer: Vec<_> = commands
        .iter()
        .filter(|c| c.event.layer == 2 && c.origin.phase == l::Phase::ObjectBoundary)
        .collect();
    assert_eq!(transition_layer.len(), 6);
    let identities: Vec<_> = transition_layer
        .iter()
        .map(|c| c.event.object_id.as_deref().unwrap())
        .collect();
    assert_eq!(
        identities,
        ["model", "model", "pin", "pin", "model", "model"]
    );
    // Entry into Z0.36 follows layer-change ordering from the preserved first
    // slab. The two later visits at Z0.36 follow reference 104 -> 106 ->
    // 109/110 -> 112, retaining actual model -> pin -> model transitions.
    let first = transition_layer[0];
    assert_eq!(
        commands[first.event_index - 1].origin.phase,
        l::Phase::Retract
    );
    assert_eq!(
        commands[first.event_index + 1].origin.phase,
        l::Phase::Travel
    );
    for start in transition_layer.iter().step_by(2).skip(1) {
        assert_eq!(
            commands[start.event_index - 1].origin.phase,
            l::Phase::ObjectBoundary
        );
        assert!(
            commands[start.event_index - 1]
                .event
                .raw_command
                .as_ref()
                .unwrap()
                .starts_with("EXCLUDE_OBJECT_END NAME=")
        );
        let incoming = commands[start.event_index + 1..]
            .iter()
            .take_while(|c| c.origin.phase != l::Phase::Deposition)
            .collect::<Vec<_>>();
        assert_eq!(
            incoming.iter().map(|c| &c.origin.phase).collect::<Vec<_>>(),
            vec![
                &l::Phase::Wipe,
                &l::Phase::Retract,
                &l::Phase::Travel,
                &l::Phase::Travel,
                &l::Phase::Travel,
                &l::Phase::Recover
            ]
        );
        // Wipe geometry still belongs to its outgoing source object, despite
        // occurring inside the incoming object's firmware cancellation range.
        assert_eq!(
            incoming[0].event.object_id,
            commands[start.event_index - 1].event.object_id
        );
        assert_ne!(incoming[0].event.object_id, start.event.object_id);
        assert_eq!(incoming[0].event.volumes.desired_mm3, Some(0.));
        assert_eq!(incoming[0].event.volumes.deposited_command_mm3, Some(0.));
    }
    let next_layer_start = commands
        .iter()
        .find(|c| c.event.layer == 3 && c.origin.phase == l::Phase::ObjectBoundary)
        .unwrap();
    assert_eq!(
        commands[next_layer_start.event_index - 2].origin.phase,
        l::Phase::Wipe
    );
    assert_eq!(
        commands[next_layer_start.event_index - 1].origin.phase,
        l::Phase::Retract
    );
    assert_eq!(
        commands[next_layer_start.event_index + 1].origin.phase,
        l::Phase::Travel
    );
    for end in transition_layer.iter().skip(1).step_by(2) {
        assert_eq!(
            commands[end.event_index - 1].origin.phase,
            l::Phase::Deposition
        );
    }
    assert_eq!(
        report.native_process["object_marker_conformance"]["balanced"],
        true
    );
    // Move same-Z START past the outgoing wipe/retract: this was B1's invalid
    // scope. Balanced labels cannot authorize the changed command range.
    let start = transition_layer[2];
    let retract = &commands[start.event_index + 2];
    assert_eq!(retract.origin.phase, l::Phase::Retract);
    let mut bad = out.clone();
    let mut lines: Vec<_> = bad.gcode.lines().map(str::to_string).collect();
    lines.swap(start.line - 1, retract.line - 1);
    bad.gcode = lines.join("\n") + "\n";
    rebind(&mut bad);
    assert_eq!(
        l::audit(
            &p,
            bad.gcode.as_bytes(),
            &bad.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "invalid_command"
    );
}

#[test]
fn retained_qidi_marker_order_distinguishes_same_z_layer_and_terminal_transitions() {
    let m = machine(); // validates the complete retained file's SHA-256
    let lines: Vec<_> = m.reference_gcode.lines().collect();
    let at = |line: usize| lines[line - 1];
    // These located assertions are software source witnesses, not a claim of
    // installed firmware behavior or native/donor object identity equivalence.
    for (line, raw) in [
        (103, "G1 X113.6 Y105.54 E.11695"),
        (104, "EXCLUDE_OBJECT_END NAME=designed_pins_id_1_copy_0"),
        (106, "EXCLUDE_OBJECT_START NAME=model_id_0_copy_0"),
        (107, "; WIPE_START"),
        (109, "G1 X112.4 Y105.6 E-.45658"),
        (110, "G1 X112.4 Y104.802 E-.30343"),
        (112, "G1 E-.04 F1800"),
        (115, "M624 AQAAAAAAAAA="),
        (120, "G1 E.8 F1800"),
        (171, "EXCLUDE_OBJECT_END NAME=model_id_0_copy_0"),
        (172, "; CHANGE_LAYER"),
        (175, "; WIPE_START"),
        (177, "G1 X101.246 Y106.22 E-.39774"),
        (179, "G1 X101.452 Y105.766 E-.11108"),
        (181, "G1 E-.04 F1800"),
        (184, "TIMELAPSE_TAKE_FRAME"),
        (187, "SET_PRINT_STATS_INFO CURRENT_LAYER=2"),
        (191, "G17"),
        (192, "G3 Z.6 I1.217 J0 P1  F30000"),
        (194, "EXCLUDE_OBJECT_START NAME=designed_pins_id_1_copy_0"),
        (199, "G1 E.8 F1800"),
        (5398, "EXCLUDE_OBJECT_END NAME=model_id_0_copy_0"),
        (5399, "; WIPE_START"),
        (5406, "G1 E-.04 F1800"),
        (5407, "G17"),
        (5408, "G3 Z8.44 I1.217 J0 P1  F30000"),
        (5409, "; stop printing object, unique label id: 8"),
        (5410, "M106 S0"),
        (5411, "M106 P2 S0"),
    ] {
        assert_eq!(at(line), raw, "retained source line {line}");
    }
    let located = |lo: usize, hi: usize| {
        (lo..=hi)
            .filter_map(|line| {
                let raw = at(line);
                let action = if raw.starts_with("EXCLUDE_OBJECT_END ") {
                    Some("end")
                } else if raw.starts_with("EXCLUDE_OBJECT_START ") {
                    Some("start")
                } else if raw == "; WIPE_START" {
                    Some("wipe")
                } else if raw.starts_with("G1 E-.") {
                    Some("retract")
                } else {
                    None
                };
                action.map(|action| (line, action))
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        located(103, 115),
        vec![
            (104, "end"),
            (106, "start"),
            (107, "wipe"),
            (112, "retract")
        ]
    );
    assert_eq!(
        located(171, 199),
        vec![
            (171, "end"),
            (175, "wipe"),
            (181, "retract"),
            (194, "start")
        ]
    );
    assert_eq!(
        located(5398, 5411),
        vec![(5398, "end"), (5399, "wipe"), (5406, "retract")]
    );
}

#[test]
fn explicit_pin_identity_accepts_wall_or_support_roles_but_rejects_auxiliary_and_unknown() {
    let (_t, s) = setup();
    for role in [d::ExtrusionRole::Model, d::ExtrusionRole::Support] {
        let mut paths = native_paths(&s);
        paths[2].role = role.clone();
        let p = with_operating(&reschedule(&s, paths), l::CoolingMode::Unchanged);
        let (out, report) = checked(&p);
        let pin = p
            .object_markers
            .bindings
            .iter()
            .find(|b| b.object.id == "pin")
            .unwrap();
        assert_eq!(pin.object.role, d::ObjectRole::SacrificialPin);
        let boundaries: Vec<_> = out
            .sidecar
            .commands
            .iter()
            .filter(|c| {
                c.origin.phase == l::Phase::ObjectBoundary
                    && c.event.object_id.as_deref() == Some("pin")
            })
            .collect();
        assert_eq!(boundaries.len(), 2);
        assert!(boundaries.iter().all(|c| c.event.extrusion_role == role));
        assert_eq!(
            report.native_process["object_marker_conformance"]["balanced"],
            true
        );
        assert!(!report.complete);
    }
    let mut paths = native_paths(&s);
    paths[2].role = d::ExtrusionRole::Auxiliary;
    let s = reschedule(&s, paths);
    assert_eq!(
        l::prepare(
            &s,
            &machine(),
            &l::ProcessOptions::default(),
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "unsupported_object_association"
    );
    // Unknown is already rejected at the native IR gate. Rehash every mutable
    // carrier to exercise that semantic check rather than the hash mismatch.
    let mut s = s;
    let d::ScheduleSource::Native { intent } = &mut s.source else {
        panic!("native")
    };
    intent.paths.get_mut("support").unwrap().role = d::ExtrusionRole::Unknown;
    intent.sha256 = intent.content_hash().unwrap();
    s.events
        .iter_mut()
        .find(|e| e.id == "support")
        .unwrap()
        .extrusion_role = d::ExtrusionRole::Unknown;
    s.sha256 = s.content_hash().unwrap();
    assert_eq!(
        l::prepare(
            &s,
            &machine(),
            &l::ProcessOptions::default(),
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "invalid_role"
    );
}
