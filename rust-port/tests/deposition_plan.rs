//! Analytic command/geometry checks and exact retained complete donor outputs.
//! No live slicer, firmware execution, physical volume or physical gap is claimed.
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use threedp_rs::{deposition::*, evidence};

fn options() -> ImportOptions {
    let mut o = ImportOptions::default();
    o.filament_diameter_mm
        .insert(0, 2.0 / std::f64::consts::PI.sqrt());
    o
}
fn object(id: &str, role: ObjectRole) -> ObjectIdentity {
    ObjectIdentity {
        id: id.into(),
        instance_id: format!("{id}-1"),
        role,
        geometry_sha256: evidence::digest_bytes(id.as_bytes()),
    }
}
fn import(code: &str) -> ObservedCommandPlan {
    import_reader(code.as_bytes(), &options()).unwrap()
}
fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-8, "{a} != {b}");
}
const START: &str = "G21\nG90\nM83\nT0\nG1 X0 Y0 Z0.2 F600\n";
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fs02-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn absolute_relative_reset_flow_recovery_and_tools_are_distinct_from_delivery() {
    let mut o = options();
    o.filament_diameter_mm
        .insert(1, 2.0 / std::f64::consts::PI.sqrt());
    let p=import_reader(format!("{START}M82\nG92 E0\nG1 X10 E2\nG1 E1\nG1 X15 E1.5\nG1 X20 E3\nM83\nM221 S200\nG1 X21 E0.5\nT1\nG92 E0\nM82\nG1 X22 E1\n").as_bytes(),&o).unwrap();
    let sum: f64 = p
        .events
        .iter()
        .filter_map(|e| e.volumes.deposited_command_mm3)
        .sum();
    near(sum, 6.0); // 2 + recovery(.5+.5), then 1 + flow-scaled 1 + tool1 2.
    assert!(
        p.events
            .iter()
            .any(|e| e.volumes.commanded_mm3.is_some_and(|v| v < 0.0))
    );
    assert_eq!(p.events.last().unwrap().tool, Some(1));
    assert!(p.events.iter().all(|e|e.volumes.desired_mm3.is_none()&&e.volumes.simulated_delivered_mm3.is_none()));
    p.validate(&o.limits).unwrap();
}

#[test]
fn ordered_state_temperature_queue_drain_pause_and_macro_survive_without_motion() {
    let p = import(&format!(
        "{START}M104 S200\nM109 R210\nM190 S45\nM191 S30\nM400\nG4 S1.25\nM0\nM106 P2 S128\nM107 P2\nCUSTOM_MOTION X=7\nG1 X1 Y1 Z1\nG1 X2 E1\n"
    ));
    let waits: Vec<_> = p
        .events
        .iter()
        .filter(|e| matches!(e.timing, Timing::Barrier { .. }))
        .collect();
    assert!(waits.len() >= 7); // T0, three heaters, queue, pause, macro
    assert!(
        p.events
            .iter()
            .any(|e| matches!(e.timing,Timing::Dwell {seconds} if seconds==1.25))
    );
    let macro_index = p
        .events
        .iter()
        .position(|e| matches!(&e.kind,EventKind::Opaque {command,..} if command=="CUSTOM_MOTION"))
        .unwrap();
    assert!(
        p.events[macro_index..]
            .iter()
            .all(|e| e.execution_uncertain)
    );
    assert!(
        !p.events.last().unwrap().spans.is_empty(),
        "later nominal geometry remains inspectable"
    );
    assert!(
        p.events
            .windows(2)
            .all(|w| w[0].source_line < w[1].source_line)
    );
}

#[test]
fn named_controls_preserve_numeric_and_raw_arguments_without_hidden_noops() {
    let p = import(
        "SET_PRESSURE_ADVANCE ADVANCE=0.034 SMOOTH_TIME=0.04 EXTRUDER=extruder\nSET_PRINT_STATS_INFO TOTAL_LAYER=50 CURRENT_LAYER=2\n",
    );
    match &p.events[0].kind {
        EventKind::State {
            command,
            parameters,
            raw_arguments,
        } => {
            assert_eq!(command, "SET_PRESSURE_ADVANCE");
            near(parameters["ADVANCE"], 0.034);
            near(parameters["SMOOTH_TIME"], 0.04);
            assert_eq!(
                raw_arguments,
                "ADVANCE=0.034 SMOOTH_TIME=0.04 EXTRUDER=extruder"
            );
        }
        _ => panic!("pressure control must remain an ordered state event"),
    }
    match &p.events[1].kind {
        EventKind::State { parameters, .. } => {
            near(parameters["TOTAL_LAYER"], 50.0);
            near(parameters["CURRENT_LAYER"], 2.0);
        }
        _ => panic!("print stats command lost"),
    }
    assert!(import_reader("SET_PRESSURE_ADVANCE ADVANCE=-1\n".as_bytes(), &options()).is_err());
}

#[test]
fn deposition_and_full_circle_travel_arcs_have_bounded_geometry_and_conserved_volume() {
    let p = import(&format!("{START}G2 X10 Y0 I5 J0 E2\nG3 I-5 J0\n"));
    let deposit = &p.events[p.events.len() - 2];
    let travel = p.events.last().unwrap();
    let length = |e: &Event| {
        e.spans
            .iter()
            .map(|s| {
                (0..3)
                    .map(|i| (s.end.0[i] - s.start.0[i]).powi(2))
                    .sum::<f64>()
                    .sqrt()
            })
            .sum::<f64>()
    };
    assert!(deposit.spans.len() > 10 && travel.spans.len() > 10);
    assert!((length(deposit) - 5.0 * std::f64::consts::PI).abs() < 0.02);
    assert!((length(travel) - 10.0 * std::f64::consts::PI).abs() < 0.03);
    near(
        deposit
            .spans
            .iter()
            .filter_map(|s| s.volumes.deposited_command_mm3)
            .sum(),
        2.0,
    );
    near(travel.volumes.deposited_command_mm3.unwrap(), 0.0);
    assert_eq!(
        travel.spans.first().unwrap().start,
        travel.spans.last().unwrap().end
    );
}

#[test]
fn qidi_single_turn_helical_lift_preserves_rotation_and_rise() {
    let p = import(&format!("{START}G3 Z0.6 I1.217 J0 P1 F30000\n"));
    let event = p.events.last().unwrap();
    assert!(event.spans.len() > 10);
    assert_eq!(event.spans.first().unwrap().start, PointMm([0.0, 0.0, 0.2]));
    assert_eq!(event.spans.last().unwrap().end, PointMm([0.0, 0.0, 0.6]));
    assert!(event.spans.iter().any(|s| s.end.0[0] > 2.4));
    assert!(event.spans.windows(2).all(|s| s[0].end == s[1].start));
    assert!(event.spans.iter().all(|s| s.end.0[2] > s.start.0[2]));
    let length: f64 = event
        .spans
        .iter()
        .map(|s| {
            (0..3)
                .map(|i| (s.end.0[i] - s.start.0[i]).powi(2))
                .sum::<f64>()
                .sqrt()
        })
        .sum();
    let exact = (std::f64::consts::TAU * 1.217).hypot(0.4);
    assert!(exact - length < 0.03 && length <= exact + 1e-10);
    assert_eq!(
        import_reader(
            format!("{START}G3 Z0.6 I1.217 J0 P2\n").as_bytes(),
            &options()
        )
        .unwrap_err()
        .code,
        "unsupported_arc"
    );
}

#[test]
fn units_malformed_commands_invalid_arcs_and_invalid_explicit_tools_are_actionable() {
    for (code, expected) in [
        ("", "invalid_gcode"),
        ("G20\n", "unit_mismatch"),
        ("G1 XNaN\n", "invalid_command"),
        ("G1 X1 X2\n", "invalid_command"),
        ("M104 T0.5 S210\n", "invalid_tool"),
        ("M109 T-1 S210\n", "invalid_tool"),
        ("M106 P0.5 S10\n", "invalid_fan"),
        ("G4 P10 S1\n", "invalid_dwell"),
        ("G1 F0\n", "invalid_feed"),
    ] {
        assert_eq!(
            import_reader(code.as_bytes(), &options()).unwrap_err().code,
            expected,
            "{code}"
        );
    }
    for arc in [
        "G2 X10 R5 E1",
        "G2 X10 I1 J0 E1",
        "G18\nG2 X10 I5 J0 E1",
        "G91\nG2 X10 I5 J0 E1",
    ] {
        assert_eq!(
            import_reader(format!("{START}{arc}\n").as_bytes(), &options())
                .unwrap_err()
                .code,
            "unsupported_arc"
        );
    }
    let huge = "9".repeat(308);
    assert_eq!(
        import_reader(
            format!("{START}G91\nG1 X{huge}\nG1 X{huge}\n").as_bytes(),
            &options()
        )
        .unwrap_err()
        .code,
        "numeric_overflow"
    );
}

#[test]
fn supported_arc_after_unknown_macro_remains_an_explicit_unresolved_command() {
    let p = import(&format!(
        "{START}TIMELAPSE_TAKE_FRAME\nG3 Z0.6 I1.217 J0 P1 F30000\nG1 X2 Y2 Z0.6\nG1 X3 E1\n"
    ));
    let arc = p
        .events
        .iter()
        .find(|e| e.raw_command.as_deref() == Some("G3 Z0.6 I1.217 J0 P1 F30000"))
        .unwrap();
    assert_eq!(arc.kind, EventKind::Motion);
    assert_eq!(arc.geometry_status, GeometryStatus::Unresolved);
    assert!(arc.spans.is_empty() && arc.execution_uncertain);
    assert!(arc.diagnostics.iter().any(|s| s.contains("starting frame")));
    assert_eq!(
        p.events.last().unwrap().geometry_status,
        GeometryStatus::Known
    );
    assert!(p.events.last().unwrap().execution_uncertain);
    p.validate(&p.options.limits).unwrap();
}

#[test]
fn unknown_local_profiles_diameter_and_absolute_e_baseline_are_not_invented() {
    let p = import_reader(
        "G90\nM82\nT0\nG1 X0 Y0 Z1\nG1 X10 E5\n".as_bytes(),
        &ImportOptions::default(),
    )
    .unwrap();
    let e = p.events.last().unwrap();
    assert_eq!(e.profile, LocalProfile::default());
    assert_eq!(e.volumes, Volumes::default());
    assert!(e.diagnostics.iter().any(|s| s.contains("baseline")));
}

fn feature(
    id: &str,
    object: &ObjectIdentity,
    min: [f64; 3],
    max: [f64; 3],
    rule: CoverageRule,
) -> FeatureSelector {
    FeatureSelector {
        id: id.into(),
        object_id: object.id.clone(),
        geometry_sha256: object.geometry_sha256.clone(),
        bounds: BoundsMm {
            min: PointMm(min),
            max: PointMm(max),
        },
        rule,
    }
}
fn model_import() -> (ObservedCommandPlan, ObjectIdentity) {
    let mut o = options();
    let model = object("part", ObjectRole::FinishedModel);
    o.object_bindings.insert("part".into(), model.clone());
    let p=import_reader(format!("{START}EXCLUDE_OBJECT_START NAME='part'\n;TYPE:Perimeter\n;WIDTH:0.4\n;HEIGHT:0.2\nG1 X10 E1\n").as_bytes(),&o).unwrap();
    (p, model)
}

#[test]
fn same_object_feature_swaps_fail_independent_geometry_even_with_valid_ids_and_volumes() {
    let (p, model) = model_import();
    let f = FeatureSet {
        features: vec![
            feature(
                "left",
                &model,
                [0.0, -1.0, 0.0],
                [5.0, 1.0, 1.0],
                CoverageRule::Model {
                    minimum_path_mm: 5.0,
                },
            ),
            feature(
                "right",
                &model,
                [5.0, -1.0, 0.0],
                [10.0, 1.0, 1.0],
                CoverageRule::Model {
                    minimum_path_mm: 5.0,
                },
            ),
            feature(
                "crossing",
                &model,
                [4.0, -1.0, 0.0],
                [6.0, 1.0, 1.0],
                CoverageRule::Region,
            ),
        ],
    };
    let p = p.with_features(f).unwrap();
    p.validate(&p.options.limits).unwrap();
    let s = &p.events.last().unwrap().spans[0];
    assert_eq!(s.memberships.len(), 3);
    near(s.memberships[0].start_fraction, 0.0);
    near(s.memberships[0].end_fraction, 0.5);
    near(s.memberships[1].start_fraction, 0.5);
    near(s.memberships[1].end_fraction, 1.0);
    near(s.memberships[2].start_fraction, 0.4);
    near(s.memberships[2].end_fraction, 0.6);
    let mut wrong = p.clone();
    let map = &mut wrong.events.last_mut().unwrap().spans[0].memberships;
    map[0].feature_id = "right".into();
    map[1].feature_id = "left".into();
    wrong.sha256 = wrong.content_hash().unwrap();
    assert_eq!(
        wrong.events.last().unwrap().volumes,
        p.events.last().unwrap().volumes
    );
    assert_eq!(
        wrong.validate(&p.options.limits).unwrap_err().code,
        "geometry_mapping_mismatch"
    );
}

#[test]
fn support_only_contact_is_valid_without_model_extrusion_and_wrong_role_cannot_satisfy_it() {
    let mut o = options();
    let model = object("model", ObjectRole::FinishedModel);
    let pin = object("pin", ObjectRole::SacrificialPin);
    o.object_bindings.insert("model".into(), model.clone());
    o.object_bindings.insert("pin".into(), pin.clone());
    let p=import_reader(format!("{START}EXCLUDE_OBJECT_START NAME=pin\n;TYPE:Perimeter\n;WIDTH:0.4\n;HEIGHT:0.2\nG1 X10 E1\n").as_bytes(),&o).unwrap();
    let f = FeatureSet {
        features: vec![
            feature(
                "model-contact",
                &model,
                [0.0, -1.0, 0.4],
                [10.0, 1.0, 0.6],
                CoverageRule::Region,
            ),
            feature(
                "pin-top",
                &pin,
                [0.0, -1.0, 0.0],
                [10.0, 1.0, 0.3],
                CoverageRule::SacrificialContact {
                    model_object_id: "model".into(),
                    model_feature_id: "model-contact".into(),
                    minimum_path_mm: 10.0,
                },
            ),
        ],
    };
    let p = p.with_features(f.clone()).unwrap();
    near(p.coverage.covered_path_mm["pin-top"], 10.0);
    assert!(
        p.events
            .iter()
            .filter(|e| !e.spans.is_empty())
            .all(|e| e.object_id.as_deref() != Some("model"))
    );
    let mut wrong = p.options.clone();
    wrong.object_bindings.get_mut("pin").unwrap().role = ObjectRole::FinishedModel;
    let wrong = import_reader(p.source_text.as_bytes(), &wrong).unwrap();
    assert_eq!(wrong.with_features(f).unwrap_err().code, "contact_mismatch");
}

#[test]
fn shared_actual_pin_selector_keeps_every_model_association_and_role_gate() {
    let mut o = options();
    let model = object("model", ObjectRole::FinishedModel);
    let pin = object("pin", ObjectRole::SacrificialPin);
    o.object_bindings.insert("model".into(), model.clone());
    o.object_bindings.insert("pin".into(), pin.clone());
    let p = import_reader(format!("{START}EXCLUDE_OBJECT_START NAME=pin\n;TYPE:Perimeter\n;WIDTH:0.4\n;HEIGHT:0.2\nG1 X10 E1\n").as_bytes(), &o).unwrap();
    let associations = vec![
        ContactAssociation {
            model_object_id: "model".into(),
            model_feature_id: "model-bottom".into(),
        },
        ContactAssociation {
            model_object_id: "model".into(),
            model_feature_id: "model-edge".into(),
        },
    ];
    let f = FeatureSet {
        features: vec![
            feature(
                "model-bottom",
                &model,
                [0., -1., 0.4],
                [10., 1., 0.6],
                CoverageRule::Region,
            ),
            feature(
                "model-edge",
                &model,
                [0., -1., 0.4],
                [5., 1., 0.6],
                CoverageRule::Region,
            ),
            feature(
                "pin-top",
                &pin,
                [0., -1., 0.],
                [10., 1., 0.3],
                CoverageRule::SacrificialContacts {
                    associations: associations.clone(),
                    minimum_path_mm: 10.,
                },
            ),
        ],
    };
    let qualified = p.with_features(f.clone()).unwrap();
    near(qualified.coverage.covered_path_mm["pin-top"], 10.);
    assert_eq!(
        qualified.features.features[2].rule,
        CoverageRule::SacrificialContacts {
            associations: associations.clone(),
            minimum_path_mm: 10.
        }
    );
    let mut forged = f.clone();
    let CoverageRule::SacrificialContacts { associations, .. } = &mut forged.features[2].rule
    else {
        panic!("multi-contact rule");
    };
    associations[1].model_feature_id = "missing-edge".into();
    assert_eq!(
        p.with_features(forged).unwrap_err().code,
        "contact_mismatch"
    );
    let mut duplicate = f.clone();
    let CoverageRule::SacrificialContacts { associations, .. } = &mut duplicate.features[2].rule
    else {
        panic!("multi-contact rule");
    };
    associations[1] = associations[0].clone();
    assert_eq!(
        p.with_features(duplicate).unwrap_err().code,
        "contact_mismatch"
    );
    let mut truncated = f.clone();
    let CoverageRule::SacrificialContacts { associations, .. } = &mut truncated.features[2].rule
    else {
        panic!("multi-contact rule");
    };
    associations.pop();
    assert_eq!(
        p.with_features(truncated).unwrap_err().code,
        "invalid_coverage"
    );
    let no_pin_bead = import_reader(START.as_bytes(), &o).unwrap();
    assert_eq!(
        no_pin_bead.with_features(f.clone()).unwrap_err().code,
        "required_coverage_missing"
    );
    let mut wrong = o.clone();
    wrong.object_bindings.get_mut("pin").unwrap().role = ObjectRole::FinishedModel;
    let wrong = import_reader(p.source_text.as_bytes(), &wrong).unwrap();
    assert_eq!(wrong.with_features(f).unwrap_err().code, "contact_mismatch");
}

#[test]
fn empty_opening_checks_swept_width_and_unknown_height_remains_unresolved() {
    let (p, model) = model_import();
    let f = FeatureSet {
        features: vec![feature(
            "opening",
            &model,
            [4.0, 0.5, 0.0],
            [6.0, 1.0, 0.2],
            CoverageRule::Empty {
                forbidden_roles: vec![ObjectRole::FinishedModel],
            },
        )],
    };
    let valid = p.with_features(f.clone()).unwrap();
    assert!(valid.coverage.unresolved.is_empty());
    let wider = import_reader(
        p.source_text.replace("WIDTH:0.4", "WIDTH:1.2").as_bytes(),
        &p.options,
    )
    .unwrap();
    assert_eq!(
        wider.with_features(f.clone()).unwrap_err().code,
        "opening_obstructed"
    );
    let unknown = import_reader(
        p.source_text
            .replace(";HEIGHT:0.2\n", ";LAYER_HEIGHT:0.2\n")
            .as_bytes(),
        &p.options,
    )
    .unwrap();
    let unresolved = unknown.with_features(f).unwrap();
    assert!(
        unresolved
            .coverage
            .unresolved
            .iter()
            .any(|s| s.contains("local bead profile unknown"))
    );
}

#[test]
fn roundtrip_rejects_rehashed_false_observation_and_preserves_attributed_objects() {
    let (p, model) = model_import();
    let p = p
        .with_features(FeatureSet {
            features: vec![feature(
                "whole",
                &model,
                [0.0, -1.0, 0.0],
                [10.0, 1.0, 1.0],
                CoverageRule::Model {
                    minimum_path_mm: 10.0,
                },
            )],
        })
        .unwrap();
    let temp = Temp::new();
    let file = temp.0.join("observation.json");
    p.publish(&file).unwrap();
    assert_eq!(
        ObservedCommandPlan::read(&file, &p.options.limits).unwrap(),
        p
    );
    assert_eq!(p.publish(&file).unwrap_err().exit_code, 5);
    let mut false_volume = p.clone();
    false_volume
        .events
        .last_mut()
        .unwrap()
        .volumes
        .deposited_command_mm3 = Some(100.0);
    false_volume.sha256 = false_volume.content_hash().unwrap();
    assert_eq!(
        false_volume.validate(&p.options.limits).unwrap_err().code,
        "observation_mismatch"
    );
    let mut false_order = p.clone();
    false_order.events.swap(0, 1);
    assert_ne!(false_order.content_hash().unwrap(), p.sha256);
    false_order.sha256 = false_order.content_hash().unwrap();
    assert_eq!(
        false_order.validate(&p.options.limits).unwrap_err().code,
        "observation_mismatch"
    );
    let mut stale = p.clone();
    stale.source_text.push_str("M400\n");
    assert_eq!(
        stale.validate(&p.options.limits).unwrap_err().code,
        "stale_hash"
    );
    let schedule = ScheduledPlan::from_observed(&p, &p.options.limits).unwrap();
    let file = temp.0.join("scheduled.json");
    schedule.publish(&file, &p.options.limits).unwrap();
    assert_eq!(
        ScheduledPlan::read(&file, &p.options.limits).unwrap(),
        schedule
    );
    let mut reordered = schedule;
    reordered.events.swap(0, 1);
    reordered.sha256 = reordered.content_hash().unwrap();
    assert_eq!(
        reordered.validate(&p.options.limits).unwrap_err().code,
        "chronology_mismatch"
    );
}

#[test]
fn tool_map_json_keys_roundtrip_inside_tagged_schedule_and_reject_ambiguous_ids() {
    let mut o = options();
    o.filament_diameter_mm.insert(17, 1.75);
    let observed = import_reader(format!("{START}G1 X10 E1\n").as_bytes(), &o).unwrap();
    let schedule = ScheduledPlan::from_observed(&observed, &o.limits).unwrap();
    let temp = Temp::new();
    let file = temp.0.join("multi-tool-schedule.json");
    schedule.publish(&file, &o.limits).unwrap();
    let wire: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        wire["source"]["observation"]["options"]["filament_diameter_mm"]["17"],
        1.75
    );
    let reopened = ScheduledPlan::read(&file, &o.limits).unwrap();
    assert_eq!(reopened, schedule);
    for invalid in ["0.5", "-1", "4294967296", "00", "+0"] {
        let mut malformed = wire.clone();
        let map = malformed["source"]["observation"]["options"]["filament_diameter_mm"]
            .as_object_mut()
            .unwrap();
        let diameter = map.remove("0").unwrap();
        map.insert(invalid.into(), diameter);
        assert!(
            serde_json::from_value::<ScheduledPlan>(malformed).is_err(),
            "accepted invalid tool key {invalid}"
        );
    }
}

fn copy_tree(source: &std::path::Path, destination: &std::path::Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let e = entry.unwrap();
        let target = destination.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &target);
        } else {
            fs::copy(e.path(), target).unwrap();
        }
    }
}
fn native() -> (Temp, DepositionPlan) {
    use threedp_rs::manufacturing as m;
    let temp = Temp::new();
    let initialized = threedp_rs::brief::init(&threedp_rs::brief::InitOptions {
        name: "native-ring".into(),
        intent: "Preserve the centre opening".into(),
        refs: vec![],
        route: "parametric".into(),
        base: temp.0.clone(),
    })
    .unwrap();
    let project = PathBuf::from(initialized["project"].as_str().unwrap());
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example"),
        &project,
    );
    let mut request: m::PlanRequest =
        serde_json::from_slice(&fs::read(project.join("request.json")).unwrap()).unwrap();
    for (id, a, b) in [("left", -4.0, 0.0), ("right", 0.0, 4.0)] {
        let mut feature = request.features[0].clone();
        feature.id = id.into();
        feature.description = format!("Declared {id} wall-strip region");
        if let m::FeatureMapping::Direct { selector, .. } = &mut feature.mapping {
            *selector = m::Selector::Bounds {
                min_mm: [a, -3.5, 0.0],
                max_mm: [b, -2.5, 1.0],
            };
        }
        request.features.push(feature);
    }
    let source = m::freeze(&project, request).unwrap();
    let path = |id: &str, y: f64| NativePath {
        id: id.into(),
        object_id: "model".into(),
        material_id: "example-polymer".into(),
        tool: 0,
        role: ExtrusionRole::Model,
        stratum: Stratum {
            id: "model-0".into(),
            top_z_mm: 0.2,
            height_mm: 0.2,
        },
        points: vec![PointMm([-4.0, y, 0.2]), PointMm([4.0, y, 0.2])],
        bead: DesiredBead {
            width_mm: 0.4,
            height_mm: 0.2,
            cross_section: CrossSection::RoundedRectangle,
        },
        desired_volume_mm3: 8.0 * (0.2 * (0.4 - 0.2) + std::f64::consts::PI * 0.2 * 0.2 / 4.0),
        memberships: vec![if y < 0.0 {
            vec![
                FeatureMembership {
                    feature_id: "left".into(),
                    start_fraction: 0.0,
                    end_fraction: 0.5,
                },
                FeatureMembership {
                    feature_id: "right".into(),
                    start_fraction: 0.5,
                    end_fraction: 1.0,
                },
            ]
        } else {
            vec![]
        }],
    };
    let paths = BTreeMap::from([("a".into(), path("a", -3.0)), ("b".into(), path("b", 3.0))]);
    let plan = DepositionPlan::new(&source, paths, vec![], &Limits::default()).unwrap();
    (temp, plan)
}

#[test]
fn native_intent_is_unordered_schedules_change_identity_and_dependencies_are_enforced() {
    let (_source, p) = native();
    let limits = Limits::default();
    let a = ScheduledPlan::from_native(&p, &["a".into(), "b".into()], &limits).unwrap();
    let b = ScheduledPlan::from_native(&p, &["b".into(), "a".into()], &limits).unwrap();
    assert_ne!(a.sha256, b.sha256);
    assert_eq!(a.events[0].volumes.commanded_mm3, None);
    assert!(a.events[0].volumes.desired_mm3.unwrap() > 0.0);
    let temp = Temp::new();
    let file = temp.0.join("intent.json");
    p.publish(&file, &limits).unwrap();
    assert_eq!(DepositionPlan::read(&file, &limits).unwrap(), p);
    let mut constrained = p.clone();
    constrained.dependencies.push(Dependency {
        before: "a".into(),
        after: "b".into(),
        reason: "anchor before bridge".into(),
    });
    constrained.sha256 = constrained.content_hash().unwrap();
    constrained.validate(&limits).unwrap();
    assert_eq!(
        ScheduledPlan::from_native(&constrained, &["b".into(), "a".into()], &limits)
            .unwrap_err()
            .code,
        "dependency_order"
    );
    constrained.dependencies.push(Dependency {
        before: "b".into(),
        after: "a".into(),
        reason: "planted cycle".into(),
    });
    constrained.sha256 = constrained.content_hash().unwrap();
    assert_eq!(
        constrained.validate(&limits).unwrap_err().code,
        "dependency_cycle"
    );
}

#[test]
fn native_volume_integral_and_profile_scope_are_checked() {
    let (_source, mut p) = native();
    p.paths.get_mut("a").unwrap().desired_volume_mm3 *= 2.0;
    p.sha256 = p.content_hash().unwrap();
    assert_eq!(
        p.validate(&Limits::default()).unwrap_err().code,
        "volume_mismatch"
    );
    let (_source, mut p) = native();
    p.paths.get_mut("a").unwrap().role = ExtrusionRole::Bridge;
    p.sha256 = p.content_hash().unwrap();
    assert_eq!(
        p.validate(&Limits::default()).unwrap_err().code,
        "invalid_profile"
    );
}

#[test]
fn native_selectors_opening_rules_and_request_hash_are_bound_to_verified_fs01() {
    let (_source, p) = native();
    let limits = Limits::default();
    assert!(matches!(
        p.features
            .features
            .iter()
            .find(|f| f.id == "opening")
            .unwrap()
            .rule,
        CoverageRule::Empty { .. }
    ));
    let mut swapped = p.clone();
    let a = swapped
        .features
        .features
        .iter()
        .position(|f| f.id == "left")
        .unwrap();
    let b = swapped
        .features
        .features
        .iter()
        .position(|f| f.id == "right")
        .unwrap();
    let bounds = swapped.features.features[a].bounds.clone();
    swapped.features.features[a].bounds = swapped.features.features[b].bounds.clone();
    swapped.features.features[b].bounds = bounds;
    // Make the forged memberships agree with the forged bounds, preserving IDs,
    // interval widths and volume. Only the independent FS01 binding can catch it.
    let map = &mut swapped.paths.get_mut("a").unwrap().memberships[0];
    map[0].feature_id = "right".into();
    map[1].feature_id = "left".into();
    swapped.sha256 = swapped.content_hash().unwrap();
    assert_eq!(
        swapped.validate(&limits).unwrap_err().code,
        "source_binding_mismatch"
    );
    let mut demoted = p.clone();
    demoted
        .features
        .features
        .iter_mut()
        .find(|f| f.id == "opening")
        .unwrap()
        .rule = CoverageRule::Region;
    demoted.sha256 = demoted.content_hash().unwrap();
    assert_eq!(
        demoted.validate(&limits).unwrap_err().code,
        "source_binding_mismatch"
    );
    let mut invented = p.clone();
    invented.manufacturing_request_sha256 = "a".repeat(64);
    invented.sha256 = invented.content_hash().unwrap();
    assert_eq!(
        invented.validate(&limits).unwrap_err().code,
        "source_binding_mismatch"
    );
}

#[test]
fn native_unsupported_selector_keeps_its_identity_without_inventing_a_box() {
    use threedp_rs::manufacturing as m;
    let (_source, p) = native();
    let mut request = p
        .manufacturing
        .single()
        .unwrap()
        .request()
        .declaration()
        .clone();
    if let m::FeatureMapping::Direct { selector, .. } = &mut request.features[1].mapping {
        *selector = m::Selector::Faces { indices: vec![0] };
    }
    let project = match &request.source {
        m::WorkspaceSource::Engineered { brief, .. } => {
            brief.path.parent().unwrap().parent().unwrap()
        }
        _ => panic!("engineered example"),
    }
    .to_path_buf();
    let source = m::freeze(&project, request).unwrap();
    assert_eq!(
        DepositionPlan::new(&source, p.paths, vec![], &Limits::default())
            .unwrap_err()
            .code,
        "unsupported_selector"
    );
}

#[test]
fn unknown_absolute_e_at_span_level_cannot_certify_an_empty_opening() {
    let mut o = options();
    o.filament_diameter_mm
        .insert(1, 2.0 / std::f64::consts::PI.sqrt());
    let model = object("m", ObjectRole::FinishedModel);
    o.object_bindings.insert("m".into(), model.clone());
    let p=import_reader("M82\nT0\nG92 E0\nEXCLUDE_OBJECT_START NAME=m\nG1 X0 Y0 Z0.2 F600\nT1\n;TYPE:Perimeter\n;WIDTH:0.4\n;HEIGHT:0.2\nG1 X20 Y0 E3\n".as_bytes(),&o).unwrap();
    let last = p.events.last().unwrap();
    assert!(last.volumes.deposited_command_mm3.is_none());
    assert!(!last.spans.is_empty());
    assert!(last.spans.iter().all(|s|s.volumes.commanded_mm3.is_none()&&s.volumes.deposited_command_mm3.is_none()));
    let p = p
        .with_features(FeatureSet {
            features: vec![feature(
                "opening",
                &model,
                [5.0, -0.1, 0.0],
                [6.0, 0.1, 0.2],
                CoverageRule::Empty {
                    forbidden_roles: vec![ObjectRole::FinishedModel],
                },
            )],
        })
        .unwrap();
    assert!(
        p.coverage
            .unresolved
            .iter()
            .any(|s| s.contains("deposition amount unknown"))
    );
}

#[test]
fn positive_stationary_extrusion_is_unresolved_not_known_zero() {
    let mut o = options();
    let model = object("m", ObjectRole::FinishedModel);
    o.object_bindings.insert("m".into(), model.clone());
    let p = import_reader(
        format!("{START}EXCLUDE_OBJECT_START NAME=m\nG1 E2\n").as_bytes(),
        &o,
    )
    .unwrap();
    let last = p.events.last().unwrap();
    near(last.volumes.commanded_mm3.unwrap(), 2.0);
    assert_eq!(last.geometry_status, GeometryStatus::Unresolved);
    assert!(last.volumes.deposited_command_mm3.is_none());
    assert!(matches!(
        last.kind,
        EventKind::Extruder {
            filament_delta_mm: Some(2.0),
            recovered_mm: Some(0.0)
        }
    ));
    let p = p
        .with_features(FeatureSet {
            features: vec![feature(
                "opening",
                &model,
                [-1.0, -1.0, 0.0],
                [1.0, 1.0, 1.0],
                CoverageRule::Empty {
                    forbidden_roles: vec![ObjectRole::FinishedModel],
                },
            )],
        })
        .unwrap();
    assert!(
        p.coverage
            .unresolved
            .iter()
            .any(|s| s.contains("stationary/unknown extrusion"))
    );
}

#[test]
fn donor_support_label_cannot_create_sacrificial_identity() {
    let mut o = options();
    let model = object("m", ObjectRole::FinishedModel);
    o.object_bindings.insert("m".into(), model.clone());
    let p=import_reader(format!("{START}EXCLUDE_OBJECT_START NAME=m\n;TYPE:Support material\n;WIDTH:0.4\n;HEIGHT:0.2\nG1 X10 E1\n").as_bytes(),&o).unwrap();
    let f = FeatureSet {
        features: vec![
            feature(
                "surface",
                &model,
                [0.0, -1.0, 0.0],
                [10.0, 1.0, 1.0],
                CoverageRule::Region,
            ),
            feature(
                "fake-contact",
                &model,
                [0.0, -1.0, 0.0],
                [10.0, 1.0, 1.0],
                CoverageRule::SacrificialContact {
                    model_object_id: "m".into(),
                    model_feature_id: "surface".into(),
                    minimum_path_mm: 1.0,
                },
            ),
        ],
    };
    assert_eq!(p.with_features(f).unwrap_err().code, "contact_mismatch");
}

struct Counted {
    reads: Arc<AtomicUsize>,
}
impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        buffer.fill(b' ');
        self.reads.fetch_add(buffer.len(), Ordering::SeqCst);
        Ok(buffer.len())
    }
}
#[test]
fn byte_line_event_span_and_document_limits_bound_loading_and_expansion() {
    let reads = Arc::new(AtomicUsize::new(0));
    let mut o = options();
    o.limits.max_input_bytes = 100;
    assert_eq!(
        import_reader(
            Counted {
                reads: reads.clone()
            },
            &o
        )
        .unwrap_err()
        .code,
        "budget_exceeded"
    );
    assert_eq!(reads.load(Ordering::SeqCst), 101);
    for which in 0..3 {
        let mut o = options();
        match which {
            0 => o.limits.max_lines = 2,
            1 => o.limits.max_events = 2,
            _ => o.limits.max_spans = 1,
        }
        assert_eq!(
            import_reader(format!("{START}G2 X10 I5 J0 E2\n").as_bytes(), &o)
                .unwrap_err()
                .code,
            "budget_exceeded"
        );
    }
    let temp = Temp::new();
    let path = temp.0.join("too-large.json");
    fs::write(&path, " ".repeat(128)).unwrap();
    let mut l = Limits::default();
    l.max_document_bytes = 64;
    assert_eq!(
        ObservedCommandPlan::read(&path, &l).unwrap_err().code,
        "budget_exceeded"
    );
}

// Independent narrow accounting for the retained files: they explicitly select
// relative E and never change M221. This oracle does not use either Rust parser.
fn reference_relative_accounting(text: &str) -> (f64, f64) {
    let mut held = 0.0f64;
    let mut net = 0.0;
    let mut placed = 0.0;
    for line in text.lines() {
        let code = line.split(';').next().unwrap().trim();
        let words: Vec<_> = code.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        assert_ne!(words[0], "M82", "narrow oracle requires relative E");
        assert_ne!(words[0], "M221", "narrow oracle requires unscaled E");
        if !["G0", "G1", "G2", "G3"].contains(&words[0]) {
            continue;
        }
        let e = words[1..]
            .iter()
            .find_map(|v| v.strip_prefix('E').and_then(|v| v.parse::<f64>().ok()))
            .unwrap_or(0.0);
        net += e;
        if e < 0.0 {
            held -= e;
        }
        let recovery = e.max(0.0).min(held);
        held -= recovery;
        if words[1..]
            .iter()
            .any(|v| v.starts_with(['X', 'Y', 'Z', 'I', 'J']))
        {
            placed += (e - recovery).max(0.0);
        }
    }
    (net, placed)
}

#[test]
fn retained_complete_qidi_and_prusa_outputs_preserve_pin_role_and_metadata_semantics() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fslicer_deposition");
    let provenance: Value =
        serde_json::from_slice(&fs::read(root.join("provenance.json")).unwrap()).unwrap();
    let declaration: Value =
        serde_json::from_slice(&fs::read(root.join("designed-pins.json")).unwrap()).unwrap();
    for route in ["qidi", "prusa"] {
        let record = provenance["captures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["route"] == route)
            .unwrap();
        let bytes = fs::read(root.join(record["file"].as_str().unwrap())).unwrap();
        assert_eq!(evidence::digest_bytes(&bytes), record["sha256"]);
        assert_eq!(bytes.len() as u64, record["bytes"].as_u64().unwrap());
        let text = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(
            text.lines().count() as u64,
            record["lines"].as_u64().unwrap()
        );
        let mut o = options();
        o.dialect = if route == "qidi" {
            Dialect::Qidi
        } else {
            Dialect::Prusa
        };
        o.filament_diameter_mm.insert(0, 1.75);
        o.profile_sha256.insert(
            "effective_settings".into(),
            record["source_profile"]["sha256"].as_str().unwrap().into(),
        );
        o.donor_implementation = Some(
            if route == "qidi" {
                "QIDIStudio 02.07.02.60"
            } else {
                "PrusaSlicer 2.9.6"
            }
            .into(),
        );
        for (name, id) in record["emitted_name_mapping"].as_object().unwrap() {
            let id = id.as_str().unwrap();
            let mut identity = object(
                id,
                if id == "model" {
                    ObjectRole::FinishedModel
                } else {
                    ObjectRole::SacrificialPin
                },
            );
            identity.geometry_sha256 = declaration["input"]["sha256"].as_str().unwrap().into();
            o.object_bindings.insert(name.clone(), identity);
        }
        let p = import_gcode(&root.join(record["file"].as_str().unwrap()), &o).unwrap();
        p.validate(&o.limits).unwrap();
        assert_eq!(p.source_sha256, record["sha256"]);
        assert!(p.events.len() > 3000);
        let (net, placed) = reference_relative_accounting(text);
        let area = std::f64::consts::PI * 1.75 * 1.75 / 4.0;
        near(
            p.events
                .iter()
                .filter_map(|e| e.volumes.commanded_mm3)
                .sum(),
            net * area,
        );
        near(
            p.events
                .iter()
                .filter_map(|e| e.volumes.deposited_command_mm3)
                .sum(),
            placed * area,
        );
        let pin_events: Vec<_> = p
            .events
            .iter()
            .filter(|e| {
                e.object_id.as_deref() == Some("designed_pins")
                    && e.volumes.deposited_command_mm3.is_some_and(|v| v > 0.0)
            })
            .collect();
        assert!(!pin_events.is_empty());
        assert!(pin_events.iter().all(|e| !matches!(
            e.extrusion_role,
            ExtrusionRole::Support | ExtrusionRole::SupportInterface
        )));
        let top = pin_events
            .iter()
            .flat_map(|e| &e.spans)
            .map(|s| s.end.0[2])
            .fold(f64::NEG_INFINITY, f64::max);
        near(top, 5.8);
        let first_contact = p
            .events
            .iter()
            .filter(|e| e.object_id.as_deref() == Some("model"))
            .filter(|e| e.volumes.deposited_command_mm3.is_some_and(|v| v > 0.0))
            .filter(|e| {
                e.spans.iter().any(|s| {
                    s.start.0[0].min(s.end.0[0]) <= 114.0
                        && s.start.0[0].max(s.end.0[0]) >= 112.0
                        && s.start.0[1].min(s.end.0[1]) <= 106.0
                        && s.start.0[1].max(s.end.0[1]) >= 102.0
                })
            })
            .min_by(|a, b| a.spans[0].end.0[2].total_cmp(&b.spans[0].end.0[2]))
            .unwrap();
        near(first_contact.spans[0].end.0[2], 6.28);
        assert!(
            pin_events
                .iter()
                .all(|e| e.source_line < first_contact.source_line)
        );
        if route == "qidi" {
            near(
                first_contact
                    .profile
                    .stratum_height
                    .as_ref()
                    .unwrap()
                    .value_mm,
                0.16,
            );
            assert!(first_contact.profile.extrusion_height.is_none());
        } else {
            near(
                first_contact
                    .profile
                    .extrusion_height
                    .as_ref()
                    .unwrap()
                    .value_mm,
                0.4,
            );
            assert!(first_contact.profile.stratum_height.is_none());
        }
        assert!(
            p.events.last().unwrap().execution_uncertain,
            "startup/end macros cannot become proven execution"
        );
        assert!(p.events.iter().all(
            |e| e.volumes.simulated_delivered_mm3.is_none() && e.volumes.desired_mm3.is_none()
        ));
    }
}
