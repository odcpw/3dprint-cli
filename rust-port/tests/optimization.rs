//! FS10 algorithm and retained-command software tests. No physical superiority,
//! printer dispatch, complete target feasibility or full FS10 closure is claimed.
use serde_json::json;
use std::{sync::atomic::AtomicBool, time::Instant};
use threedp_rs::{
    deposition::{self, EventKind, ImportOptions, ObservedCommandPlan},
    evidence, manufacturing,
    optimization::{self, donor::*, simulator::*, *},
    sim_engine::{
        direct::{DirectOptions, DurationResolution},
        input,
        process::MotionMachine,
        run::SimOptions,
    },
};

const PROGRAM: &str = "G21\nG90\nM83\nT0\nM104 S220\nM140 S55\nM204 S1000\nM900 K0.034\nM106 S128\n; FEATURE: Outer wall\n; LINE_WIDTH: 0.45\n; LAYER_HEIGHT: 0.2\n; HEIGHT: 0.2\nG1 X10 Y10 Z0.2 F3000\nG1 X30 Y10 E1 F1800\nG1 X30 Y30 E1 F1800\nG1 X10 Y30 E1 F1800\nG1 X10 Y10 E1 F1800\nG1 E-0.8 F1800\nG1 X60 Y60 Z2 F3000\nG4 S0.1\nM106 S0\nM104 S0\nM204 S1000\nG1 X65 Y60 F3000\n";
fn import(code: &str) -> ObservedCommandPlan {
    let mut o = ImportOptions::default();
    o.filament_diameter_mm.insert(0, 1.75);
    deposition::import_reader(code.as_bytes(), &o).unwrap()
}
fn line(p: &ObservedCommandPlan, exact: &str) -> usize {
    p.source_text.lines().position(|s| s == exact).unwrap() + 1
}
fn policy() -> EditPolicy {
    EditPolicy {
        feed_mm_s: Range { min: 10., max: 50. },
        acceleration_mm_s2: Range {
            min: 250.,
            max: 2000.,
        },
        fan_fraction: Range { min: 0., max: 1. },
        nozzle_c: Range { min: 0., max: 240. },
        dwell_s: Range { min: 0., max: 5. },
        max_commanded_flow_mm3_s: 10.,
        max_edits: 8,
        clearance: Some(DwellClearance {
            envelope: envelope(),
            protected: vec![],
            resources: manufacturing::ResourceBudget {
                memory_bytes: 8_000_000,
                max_input_bytes: 8_000_000,
                wall_time_seconds: 5,
                max_candidates: 4,
            },
        }),
    }
}
fn envelope() -> threedp_rs::native_schedule::Envelope {
    use threedp_rs::native_schedule::*;
    Envelope {
        qualification: Qualification::Controlled {
            description: "constructed algorithm-only four-component head".into(),
        },
        machine_profile_sha256: evidence::digest_bytes(b"constructed four-component machine"),
        components: [
            ComponentKind::Nozzle,
            ComponentKind::Heater,
            ComponentKind::Shroud,
            ComponentKind::Gantry,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| HeadComponent {
            id: format!("component-{i}"),
            kind,
            local_bounds: BoxMm {
                min: [-1., -1., 0.],
                max: [1., 1., 8.],
            },
            frame: ComponentFrame {
                rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                translation_mm: [0.; 3],
                follows_nozzle_axis: [true; 3],
            },
            uncertainty_mm: [0.1; 3],
            source: "constructed test fixture, not Q2 dimensions".into(),
        })
        .collect(),
        static_obstacles: vec![],
        initial_occupied: vec![],
        nozzle_reach: BoxMm {
            min: [0.; 3],
            max: [200.; 3],
        },
        raster_cell_mm: 1.,
        max_raster_cells: 100_000,
        clearance_margin_mm: 0.,
        deposited_uncertainty_mm: [0.; 3],
    }
}
fn frozen() -> FrozenInputs {
    FrozenInputs::new(
        b"immutable square desired target; constructed software case",
        json!({"test":"command accounting model"}),
        json!({"scope":"constructed software command accounting"}),
        None,
    )
    .unwrap()
}
fn machine() -> MotionMachine {
    MotionMachine {
        square_corner_velocity_mm_s: 5.,
        default_accel_mm_s2: 1000.,
        max_accel_mm_s2: Some(2000.),
        max_velocity_mm_s: Some(50.),
        minimum_cruise_ratio: 0.,
        macro_seconds: Default::default(),
    }
}
fn direct(p: &ObservedCommandPlan) -> DirectOptions {
    let mut o = DirectOptions::default();
    o.duration_plan_sha256 = Some(p.sha256.clone());
    // Explicit constructed initial setup assumptions. The unknown starting move
    // retains a geometry diagnostic; this does not claim whole-job physical scope.
    for e in &p.events {
        if matches!(e.kind, EventKind::ToolChange { .. })
            || matches!(e.kind, EventKind::Motion) && e.spans.is_empty()
        {
            o.durations.insert(
                e.id.clone(),
                DurationResolution {
                    event_sha256: manufacturing::canonical_hash(e).unwrap(),
                    seconds: 0.,
                    source: "constructed initial-state timing assumption, no observed printer time"
                        .into(),
                },
            );
        }
    }
    o
}
fn simulator(request: &SearchRequest) -> Simulator {
    Simulator::new(
        &request.baseline,
        &request.inputs,
        SimOptions::default(),
        direct(&request.baseline),
        machine(),
        EvaluationMode::CommandAccounting,
        vec![],
    )
    .unwrap()
}
fn request() -> SearchRequest {
    let p = import(PROGRAM);
    let policy = policy();
    let alternatives = coordinate_candidates(
        &policy,
        &[Coordinate {
            line: line(&p, "G1 X30 Y10 E1 F1800"),
            control: Control::Feed,
            samples: 3,
        }],
        4,
    )
    .unwrap();
    SearchRequest {
        baseline: p,
        inputs: frozen(),
        policy,
        alternatives,
        objectives: vec!["command_time_s".into(), "peak_commanded_flow_mm3_s".into()],
        budget: SearchBudget {
            max_candidates: 16,
            screen_evaluations: 8,
            confirmation_evaluations: 8,
            max_retained_bytes: 8_000_000,
            max_elapsed_ms: 60_000,
            per_evaluation_ms: 5_000,
            max_tradeoffs: 4,
        },
    }
}
fn result(report: &SearchReport, i: usize, tier: Tier) -> &Evaluation {
    report
        .trials
        .iter()
        .find_map(|t| {
            if t.candidate == i && t.tier == tier {
                match &t.outcome {
                    EvaluationOutcome::Complete { result } => Some(result),
                    other => panic!("candidate {i}: {other:?}"),
                }
            } else {
                None
            }
        })
        .unwrap()
}
fn value(e: &Evaluation, name: &str) -> f64 {
    e.soft
        .iter()
        .find(|m| m.name == name)
        .unwrap()
        .interval
        .unwrap()
        .lower
}

#[test]
fn deterministic_real_coordinate_search_preserves_baseline_and_feasible_time_flow_tradeoffs() {
    let r = request();
    let a = optimization::search(&r, &mut simulator(&r), &AtomicBool::new(false)).unwrap();
    let b = optimization::search(&r, &mut simulator(&r), &AtomicBool::new(false)).unwrap();
    assert_eq!(
        serde_json::to_value(&a).unwrap(),
        serde_json::to_value(&b).unwrap()
    );
    assert_eq!(a.proposed_denominator, 4);
    assert_eq!(a.candidates[2].duplicate_of, Some(0));
    assert_eq!(a.evaluation_denominator, 5); // baseline + two screens + two confirmations
    let baseline = result(&a, 0, Tier::Confirm);
    let slower = result(&a, 1, Tier::Confirm);
    let faster = result(&a, 3, Tier::Confirm);
    assert!(value(slower, "command_time_s") > value(baseline, "command_time_s"));
    assert!(value(faster, "command_time_s") < value(baseline, "command_time_s"));
    assert!(
        value(faster, "peak_commanded_flow_mm3_s") > value(baseline, "peak_commanded_flow_mm3_s")
    );
    assert!(a.tradeoffs.contains(&0) && a.tradeoffs.contains(&3));
    assert!(
        a.tradeoffs
            .iter()
            .all(|i| a.candidates[*i].confirmed_feasible)
    );
    assert_eq!(
        value(faster, "commanded_material_mm3"),
        value(baseline, "commanded_material_mm3")
    );
    assert!(!a.dispatch_authorized && !a.physical_superiority_claimed);
    assert!(a.feasibility_scope.contains("finished-target geometry"));
    assert_eq!(a.inputs.target_bytes(), r.inputs.target_bytes());
    assert_eq!(a.candidates[3].plan.as_ref().unwrap().deltas[0].after, 50.);
}

#[test]
fn feed_acceleration_fan_temperature_and_clear_dwell_reparse_without_geometry_or_volume_change() {
    let p = import(PROGRAM);
    let edits = vec![
        ProcessEdit::Feed {
            line: line(&p, "G1 X30 Y10 E1 F1800"),
            mm_s: 20.,
        },
        ProcessEdit::Acceleration {
            line: line(&p, "M204 S1000"),
            mm_s2: 750.,
        },
        ProcessEdit::Fan {
            line: line(&p, "M106 S128"),
            fraction: 0.75,
        },
        ProcessEdit::NozzleTemperature {
            line: line(&p, "M104 S220"),
            celsius: 210.,
        },
        ProcessEdit::DwellAfter {
            line: line(&p, "G1 X60 Y60 Z2 F3000"),
            seconds: 2.,
        },
    ];
    let edited = apply(&p, &edits, &policy()).unwrap();
    process_gate(&edited.plan, &policy()).unwrap();
    assert_eq!(
        nominal_identity(&p).unwrap(),
        nominal_identity(&edited.plan).unwrap()
    );
    assert_eq!(edited.deltas.len(), 5);
    assert_eq!(edited.plan.source_text.matches("G4 S2\n").count(), 1);
    assert_eq!(
        edited
            .plan
            .source_text
            .matches("G1 X60 Y60 Z2 F3000")
            .count(),
        1
    );
    assert!(
        edited
            .plan
            .source_text
            .ends_with("M106 S0\nM104 S0\nM204 S1000\nG1 X65 Y60 F3000\n")
    );
    assert_eq!(
        deposition::import_reader(edited.plan.source_text.as_bytes(), &p.options).unwrap(),
        edited.plan
    );
}

#[test]
fn dwell_refuses_protected_position_missing_retraction_pressure_or_heater_state() {
    let p = import(PROGRAM);
    let edit = ProcessEdit::DwellAfter {
        line: line(&p, "G1 X60 Y60 Z2 F3000"),
        seconds: 1.,
    };
    let mut bounds = policy();
    bounds
        .clearance
        .as_mut()
        .unwrap()
        .protected
        .push(threedp_rs::native_schedule::Obstacle {
            id: "visible surface".into(),
            bounds: threedp_rs::native_schedule::BoxMm {
                min: [59., 59., 0.],
                max: [62., 62., 10.],
            },
            uncertainty_mm: [0.; 3],
        });
    assert_eq!(
        apply(&p, &[edit], &bounds).unwrap_err().code,
        "dwell_clearance_failed"
    );
    for removed in ["G1 E-0.8 F1800\n", "M900 K0.034\n", "M104 S220\n"] {
        let bad = import(&PROGRAM.replace(removed, ""));
        assert_eq!(
            apply(
                &bad,
                &[ProcessEdit::DwellAfter {
                    line: line(&bad, "G1 X60 Y60 Z2 F3000"),
                    seconds: 1.
                }],
                &policy()
            )
            .unwrap_err()
            .code,
            "dwell_state_unknown"
        );
    }
    let over = import(&PROGRAM.replace("G1 X60 Y60 Z2 F3000", "G1 X10 Y10 Z0.2 F3000"));
    assert_eq!(
        apply(
            &over,
            &[ProcessEdit::DwellAfter {
                line: over
                    .source_text
                    .lines()
                    .enumerate()
                    .filter(|(_, s)| *s == "G1 X10 Y10 Z0.2 F3000")
                    .last()
                    .unwrap()
                    .0
                    + 1,
                seconds: 1.
            }],
            &policy()
        )
        .is_err(),
        true
    );
}

#[test]
fn whole_scope_unknown_macro_or_missing_height_blocks_even_an_earlier_edit() {
    for code in [
        format!("{PROGRAM}OPAQUE_AFTER_ALL_EDITS\n"),
        PROGRAM.replace("; HEIGHT: 0.2\n", ""),
    ] {
        let p = import(&code);
        let err = apply(
            &p,
            &[ProcessEdit::Feed {
                line: line(&p, "G1 X30 Y10 E1 F1800"),
                mm_s: 20.,
            }],
            &policy(),
        )
        .unwrap_err();
        assert!(matches!(
            err.code.as_str(),
            "unknown_causal_scope" | "unknown_bead_scope"
        ));
    }
}

#[test]
fn unbounded_modal_edit_and_overflow_fail_without_changing_original_bytes() {
    let p = import(PROGRAM);
    let original = p.source_sha256.clone();
    let err = apply(
        &p,
        &[ProcessEdit::Feed {
            line: line(&p, "G1 X65 Y60 F3000"),
            mm_s: 20.,
        }],
        &policy(),
    )
    .unwrap_err();
    assert_eq!(err.code, "unbounded_modal_edit");
    assert!(
        apply(
            &p,
            &[ProcessEdit::Fan {
                line: line(&p, "M106 S128"),
                fraction: f64::NAN
            }],
            &policy()
        )
        .is_err()
    );
    assert_eq!(p.source_sha256, original);
    let mut r = request();
    r.policy.max_commanded_flow_mm3_s = 4.;
    let report = optimization::search(&r, &mut simulator(&r), &AtomicBool::new(false)).unwrap();
    assert!(
        report.trials.iter().any(
            |t| matches!(&t.outcome,EvaluationOutcome::Failed{error}if error.code=="flow_bound")
        )
    );
    assert_eq!(report.evaluation_denominator, report.trials.len());
    assert!(report.candidates[0].confirmed_feasible);
    assert!(!report.candidates[3].confirmed_feasible);
}

#[test]
fn retained_qidi_and_prusa_complete_jobs_keep_unknown_scope_and_all_attempts() {
    for retained in [
        include_str!("fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        include_str!("fixtures/fslicer_deposition/prusa-designed-pins.gcode"),
    ] {
        let p = import(retained);
        let original = p.source_sha256.clone();
        let mut r = request();
        r.baseline = p;
        r.budget.max_retained_bytes = 256_000_000;
        r.alternatives = vec![vec![ProcessEdit::Fan {
            line: r
                .baseline
                .events
                .iter()
                .find(|e| matches!(e.kind, EventKind::Fan { .. }))
                .unwrap()
                .source_line
                .unwrap(),
            fraction: 0.5,
        }]];
        let report = optimization::search(&r, &mut simulator(&r), &AtomicBool::new(false)).unwrap();
        assert_eq!(report.proposed_denominator, 2);
        assert_eq!(
            report.candidates[1].rejection.as_ref().unwrap().code,
            "unknown_causal_scope"
        );
        assert_eq!(
            report.candidates[0]
                .plan
                .as_ref()
                .unwrap()
                .plan
                .source_sha256,
            original
        );
        assert!(!report.candidates[0].confirmed_feasible);
        assert_eq!(report.evaluation_denominator, 1);
    }
}

#[test]
fn retained_real_donor_wall_excerpt_has_a_positive_explicit_replay_search() {
    // Real retained donor commands are replayed under declared constructed setup.
    // This is NOT modification/admission of the complete macro-bearing QIDI job.
    let retained = include_str!("fixtures/fslicer_deposition/qidi-designed-pins.gcode");
    let start = retained.find("G1 X112.857 Y105.143 E.01065").unwrap();
    let end = retained[start..].find("M204 S6000").unwrap() + start;
    let excerpt = &retained[start..end];
    assert_eq!(excerpt.lines().count(), 4);
    let source = format!(
        "G21\nG90\nM83\nT0\nM104 S220\nM204 S500\n; FEATURE: Inner wall\n; LINE_WIDTH: 0.5\n; LAYER_HEIGHT: 0.2\n; HEIGHT: 0.2\nG1 X113.143 Y105.143 Z0.2 F1200\nG1 F1200\n{excerpt}G1 X120 Y105.083 F2400\n"
    );
    let p = import(&source);
    let mut r = request();
    r.baseline = p;
    r.inputs=FrozenInputs::new(retained.as_bytes(),json!({"scope":"retained inner-wall software replay"}),json!({"retained_source_sha256":evidence::digest_bytes(retained.as_bytes()),"range":[start,end],"initial_position":[113.143,105.143,0.2],"height_evidence":"constructed explicit HEIGHT: 0.2 replay assumption; donor LAYER_HEIGHT is not local bead height evidence","width_evidence":"preceding explicit donor LINE_WIDTH: 0.5","full_job_eligible":false}),None).unwrap();
    r.alternatives = vec![vec![ProcessEdit::Feed {
        line: line(&r.baseline, "G1 F1200"),
        mm_s: 30.,
    }]];
    let report = optimization::search(&r, &mut simulator(&r), &AtomicBool::new(false)).unwrap();
    assert!(report.candidates[0].confirmed_feasible && report.candidates[1].confirmed_feasible);
    assert!(
        value(result(&report, 1, Tier::Confirm), "command_time_s")
            < value(result(&report, 0, Tier::Confirm), "command_time_s")
    );
    assert_eq!(
        nominal_identity(&r.baseline).unwrap(),
        report.candidates[1].plan.as_ref().unwrap().nominal_sha256
    );
    assert!(!report.physical_superiority_claimed);
}

#[test]
fn actual_coupled_engine_keeps_uncalibrated_feature_predictions_out_of_promotion() {
    let mut r = request();
    r.alternatives.truncate(1);
    r.objectives = vec!["command_time_s".into(), "length".into()];
    let opts = SimOptions {
        thermal: "lumped".into(),
        dynamics: true,
        ambient_c: Some(30.),
        features: Some(json!([{"id":"length","kind":"extent","axis":0}])),
        max_elements: 20_000,
        ..SimOptions::default()
    };
    let model =
        input::load_model(&opts.root, None, None, &json!({}), &json!({}), &json!({})).unwrap();
    r.inputs = FrozenInputs::new(
        b"unchanged square target",
        model,
        json!({"test_scope":"constructed"}),
        None,
    )
    .unwrap();
    let mut sim = Simulator::new(
        &r.baseline,
        &r.inputs,
        opts,
        direct(&r.baseline),
        machine(),
        EvaluationMode::Coupled,
        vec![ModelMetric {
            name: "length".into(),
            unit: "mm".into(),
            pointer: "/features/features/0/value".into(),
            absolute_error: Some(0.1),
            evidence_sha256: Some(evidence::digest_bytes(b"constructed discrepancy only")),
            required: true,
        }],
    )
    .unwrap();
    let report = optimization::search(&r, &mut sim, &AtomicBool::new(false)).unwrap();
    let e = result(&report, 0, Tier::Confirm);
    assert!(
        e.evidence["simulation"]["features"]["features"][0]["value"]
            .as_f64()
            .unwrap()
            > 0.
    );
    assert!(
        e.evidence["simulation"]["volume_accounting"]["simulated_delivered_mm3"]
            .as_f64()
            .unwrap()
            > 0.
    );
    assert_eq!(
        e.evidence["simulation"]["optimizer_eligibility"]["eligible"],
        false
    );
    assert!(!e.soft.iter().find(|m| m.name == "length").unwrap().eligible);
    assert!(!report.candidates[0].confirmed_feasible);
    assert!(!report.candidates[1].confirmed_feasible);
    assert!(!interval_dominates(
        result(&report, 1, Tier::Confirm),
        e,
        &r.objectives
    ));
}

// These fault injectors test orchestration boundaries. Positive behavior above
// always calls the real direct adapter/physical engine, never this evaluator.
struct Faults {
    inner: Simulator,
    mode: &'static str,
    calls: usize,
    baseline: String,
}
impl Evaluator for Faults {
    fn identity(&self) -> Result<String, OptimizationFailure> {
        self.inner.identity()
    }
    fn evaluate(
        &mut self,
        p: &ObservedCommandPlan,
        i: &FrozenInputs,
        t: Tier,
        d: Instant,
    ) -> EvaluationOutcome {
        self.calls += 1;
        if self.mode == "timeout" && p.source_sha256 != self.baseline {
            return EvaluationOutcome::Timeout { retained: None };
        }
        if matches!(self.mode, "failure" | "huge_failure") && p.source_sha256 != self.baseline {
            return EvaluationOutcome::Failed {
                error: OptimizationFailure {
                    code: "injected_failure".into(),
                    message: if self.mode == "huge_failure" {
                        "F".repeat(4_000_000)
                    } else {
                        "retained test failure".into()
                    },
                },
            };
        }
        let mut outcome = self.inner.evaluate(p, i, t, d);
        if let EvaluationOutcome::Complete { result } = &mut outcome {
            if self.mode == "coarse_winner" && p.source_sha256 != self.baseline {
                if t == Tier::Screen {
                    for m in &mut result.soft {
                        m.interval = Some(Interval::point(0.));
                    }
                } else {
                    result.hard.push(Gate {
                        name: "planted_protected_opening".into(),
                        state: GateState::Fail,
                        detail: "adverse final confirmation".into(),
                    });
                }
            }
            if self.mode == "nonfinite" {
                result.soft[0].interval = Some(Interval::point(f64::NAN));
            }
            if self.mode == "scope_changed" {
                result.inputs_sha256 = "changed".repeat(10);
            }
            if self.mode == "unqualified" {
                result.soft[0].evidence = MetricEvidence::UnqualifiedModel;
                result.soft[0].eligible = true;
            }
        }
        outcome
    }
}
#[test]
fn reserved_confirmation_catches_false_screen_winner_and_retains_all_outcomes() {
    for mode in [
        "coarse_winner",
        "timeout",
        "failure",
        "nonfinite",
        "scope_changed",
        "unqualified",
    ] {
        let mut r = request();
        r.budget.confirmation_evaluations = 2;
        let mut fault = Faults {
            inner: simulator(&r),
            mode,
            calls: 0,
            baseline: r.baseline.source_sha256.clone(),
        };
        let report = optimization::search(&r, &mut fault, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.evaluation_denominator, fault.calls);
        assert_eq!(report.trials[0].tier, Tier::Confirm);
        assert_eq!(report.trials[0].candidate, 0);
        assert!(
            report
                .trials
                .iter()
                .any(|t| t.tier == Tier::Confirm && t.candidate != 0)
        );
        assert!(
            report
                .candidates
                .iter()
                .skip(1)
                .all(|c| !c.confirmed_feasible)
        );
        assert_eq!(report.tradeoffs, vec![0]);
    }
}
#[test]
fn cancellation_and_retention_budget_leave_every_candidate_in_denominator() {
    let r = request();
    let report = optimization::search(&r, &mut simulator(&r), &AtomicBool::new(true)).unwrap();
    assert_eq!(report.proposed_denominator, 4);
    assert_eq!(report.evaluation_denominator, 0);
    assert_eq!(report.stop_reason, "cancelled");
    assert!(
        report
            .candidates
            .iter()
            .all(|c| c.rejection.as_ref().unwrap().code == "cancelled")
    );
    let mut limited = request();
    limited.budget.max_retained_bytes = 1;
    let error = optimization::search(&limited, &mut simulator(&limited), &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(error.code, "retention_budget");
}
#[test]
fn unknown_intervals_mismatched_units_and_overlap_cannot_dominate() {
    let r = request();
    let report = optimization::search(&r, &mut simulator(&r), &AtomicBool::new(false)).unwrap();
    let b = result(&report, 0, Tier::Confirm);
    let mut a = b.clone();
    let objectives = vec!["command_time_s".into()];
    a.soft[0].interval = Some(Interval {
        lower: 0.,
        upper: 0.1,
    });
    assert!(interval_dominates(&a, b, &objectives));
    for replacement in [
        None,
        Some(Interval {
            lower: 0.,
            upper: 1e9,
        }),
    ] {
        a.soft[0].interval = replacement;
        assert!(!interval_dominates(&a, b, &objectives));
    }
    a.soft[0].interval = Some(Interval::point(0.));
    a.soft[0].unit = "minutes".into();
    assert!(!interval_dominates(&a, b, &objectives));
}
#[test]
fn serialized_target_model_and_scope_mutations_fail_before_any_evaluation() {
    let mut r = request();
    let mut v = serde_json::to_value(&r.inputs).unwrap();
    v["target_bytes"] = json!([1, 2, 3]);
    r.inputs = serde_json::from_value(v).unwrap();
    assert_eq!(
        optimization::search(&r, &mut simulator(&r), &AtomicBool::new(false))
            .unwrap_err()
            .code,
        "frozen_input_changed"
    );
}

#[test]
fn alias_controls_and_incomplete_acceleration_forms_restrict_the_entire_causal_scope() {
    for command in [
        "SET_VELOCITY_LIMIT ACCEL=300",
        "SET_FAN_SPEED FAN=fan SPEED=0.1",
        "SET_HEATER_TEMPERATURE HEATER=extruder TARGET=220",
        "M204 P1000 T1200",
        "M220 S90",
    ] {
        let p = import(&PROGRAM.replace(
            "G1 X30 Y10 E1 F1800",
            &format!("G1 X30 Y10 E1 F1800\n{command}"),
        ));
        let err = apply(
            &p,
            &[ProcessEdit::Fan {
                line: line(&p, "M106 S128"),
                fraction: 0.75,
            }],
            &policy(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err.code.as_str(),
                "unknown_causal_scope" | "unknown_modal_scope"
            ),
            "{command}: {err}"
        );
    }
}

#[test]
fn canonical_model_context_keys_do_not_change_search_identity() {
    let first = FrozenInputs::new(
        b"same desired target",
        serde_json::from_str(r#"{"a":1,"b":2}"#).unwrap(),
        serde_json::from_str(r#"{"x":3,"y":4}"#).unwrap(),
        None,
    )
    .unwrap();
    let second = FrozenInputs::new(
        b"same desired target",
        serde_json::from_str(r#"{"b":2,"a":1}"#).unwrap(),
        serde_json::from_str(r#"{"y":4,"x":3}"#).unwrap(),
        None,
    )
    .unwrap();
    assert_eq!(first.sha256(), second.sha256());
}

#[test]
fn complete_report_and_reserved_staging_fit_a_measured_small_budget() {
    let initial = request();
    let full =
        optimization::search(&initial, &mut simulator(&initial), &AtomicBool::new(false)).unwrap();
    let wire = serde_json::to_vec(&full).unwrap().len();
    assert_eq!(full.retention.result_serialized_bytes, wire);
    let mut limited = request();
    limited.budget.max_retained_bytes = wire + full.retention.reserved_staging_bytes + 32_768;
    assert!(limited.budget.max_retained_bytes < initial.budget.max_retained_bytes);
    let report =
        optimization::search(&limited, &mut simulator(&limited), &AtomicBool::new(false)).unwrap();
    let measured = serde_json::to_vec(&report).unwrap().len();
    assert_eq!(report.retention.result_serialized_bytes, measured);
    assert!(
        measured + report.retention.reserved_staging_bytes <= limited.budget.max_retained_bytes
    );
    assert_eq!(report.proposed_denominator, 4);
    assert_eq!(report.evaluation_denominator, 5);
    assert!(report.candidates[0].confirmed_feasible);
    assert!(report.candidates[3].confirmed_feasible);
    assert!(report.tradeoffs.contains(&3));
}
#[test]
fn huge_failed_payload_is_summarized_without_losing_failure_or_baseline() {
    let mut r = request();
    r.budget.max_retained_bytes = 1_000_000;
    let mut faults = Faults {
        inner: simulator(&r),
        mode: "huge_failure",
        calls: 0,
        baseline: r.baseline.source_sha256.clone(),
    };
    let report = optimization::search(&r, &mut faults, &AtomicBool::new(false)).unwrap();
    assert_eq!(report.evaluation_denominator, faults.calls);
    assert_eq!(report.evaluation_denominator, 5);
    assert!(report.candidates[0].confirmed_feasible);
    for t in report.trials.iter().filter(|t| t.candidate != 0) {
        let EvaluationOutcome::Summarized { summary } = &t.outcome else {
            panic!("Large failure must have bounded summary")
        };
        assert_eq!(summary.disposition, Disposition::Failed);
        assert!(summary.serialized_bytes > 4_000_000);
        assert_eq!(summary.sha256.len(), 64);
    }
    let bytes = serde_json::to_vec(&report).unwrap().len();
    assert_eq!(report.retention.result_serialized_bytes, bytes);
    assert!(bytes + report.retention.reserved_staging_bytes <= r.budget.max_retained_bytes);
    assert_eq!(report.tradeoffs, vec![0]);
}
#[test]
fn large_frozen_target_and_tiny_budget_fail_preflight_before_evaluation() {
    let mut r = request();
    r.inputs = FrozenInputs::new(&vec![7; 2_000_000], json!({}), json!({}), None).unwrap();
    r.budget.max_retained_bytes = 4096;
    let mut faults = Faults {
        inner: simulator(&r),
        mode: "failure",
        calls: 0,
        baseline: r.baseline.source_sha256.clone(),
    };
    let error = optimization::search(&r, &mut faults, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(error.code, "retention_budget");
    assert_eq!(faults.calls, 0);
}
#[test]
fn extreme_deadlines_are_checked_without_panicking() {
    let mut r = request();
    r.budget.per_evaluation_ms = u64::MAX;
    r.budget.max_elapsed_ms = u64::MAX;
    let outcome = optimization::search(&r, &mut simulator(&r), &AtomicBool::new(true));
    match outcome {
        Err(error) => assert_eq!(error.code, "invalid_budget"),
        Ok(report) => {
            assert_eq!(report.evaluation_denominator, 0);
            assert_eq!(report.stop_reason, "cancelled");
        }
    }
}
#[test]
fn native_direct_emitted_agreement_uses_frozen_tolerances_and_preserves_unknowns() {
    use optimization::native::prediction_agreement;
    let reference = json!({"timing":{"total_time_s":10.},"volume_accounting":{"deposited_command_known_mm3":2.}});
    assert_eq!(
        prediction_agreement(&reference, &reference, &frozen())
            .unwrap()
            .state,
        GateState::Unknown
    );
    let input=FrozenInputs::new(b"same target",json!({}),json!({"native_prediction_agreement":[
        {"pointer":"/timing/total_time_s","absolute":0.1,"relative":0.},
        {"pointer":"/volume_accounting/deposited_command_known_mm3","absolute":0.01,"relative":0.}]}),None).unwrap();
    assert_eq!(
        prediction_agreement(&reference, &reference, &input)
            .unwrap()
            .state,
        GateState::Pass
    );
    let mut emitted = reference.clone();
    emitted["timing"]["total_time_s"] = json!(10.2);
    assert_eq!(
        prediction_agreement(&reference, &emitted, &input)
            .unwrap()
            .state,
        GateState::Fail
    );
    emitted["timing"]["total_time_s"] = json!(null);
    assert_eq!(
        prediction_agreement(&reference, &emitted, &input)
            .unwrap()
            .state,
        GateState::Unknown
    );
    for list in [
        json!([{"pointer":"/timing/total_time_s","absolute":-0.1,"relative":0.}]),
        json!([{"pointer":"/timing/total_time_s","absolute":0.,"relative":-1.}]),
        json!([{"pointer":"/timing/total_time_s","absolute":null,"relative":0.}]),
        json!([{"pointer":"not-a-pointer","absolute":0.,"relative":0.}]),
        json!([{"pointer":"/timing/total_time_s","absolute":0.,"relative":0.},
               {"pointer":"/timing/total_time_s","absolute":0.1,"relative":0.}]),
        json!({"pointer":"/timing/total_time_s","absolute":0.,"relative":0.}),
    ] {
        let invalid = FrozenInputs::new(
            b"same target",
            json!({}),
            json!({"native_prediction_agreement":list}),
            None,
        )
        .unwrap();
        assert_eq!(
            prediction_agreement(&reference, &reference, &invalid)
                .unwrap_err()
                .code,
            "invalid_prediction_tolerance"
        );
    }
}

fn captured_qidi_import_options() -> ImportOptions {
    ImportOptions {
        dialect: deposition::Dialect::Qidi,
        ..ImportOptions::default()
    }
}

#[test]
fn complete_retained_qidi_donor_has_real_source_bound_proposals_and_full_evaluation() {
    use optimization::bound_donor::{
        CampaignResources, CapturedDonor, campaign, simulation_binding,
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode");
    let captured = threedp_rs::lowering::MachineProfile::captured_q2(
        &path,
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &deposition::Limits::default(),
    )
    .unwrap();
    let donor = CapturedDonor::new(captured, captured_qidi_import_options()).unwrap();
    let original = donor.original();
    assert_eq!(original.options.dialect, deposition::Dialect::Qidi);
    assert_eq!(
        original.source_text.as_bytes(),
        include_bytes!("fixtures/fslicer_deposition/qidi-designed-pins.gcode")
    );
    assert!(
        donor
            .effects()
            .actions
            .keys()
            .any(|s| s.starts_with("PRINT_START "))
    );
    assert!(donor.effects().actions.keys().any(|s| s == "PRINT_END"));
    for action in donor
        .effects()
        .actions
        .values()
        .filter(|a| a.command.starts_with("PRINT_START") || a.command == "PRINT_END")
    {
        assert!(!action.source_commands.is_empty());
        assert!(!action.unresolved.is_empty());
        assert_eq!(action.snapshot_sha256, donor.machine().snapshot_sha256);
    }
    let fan_line = original
        .source_text
        .lines()
        .enumerate()
        .filter(|(_, s)| *s == "M106 S0")
        .nth(1)
        .unwrap()
        .0
        + 1;
    let feed_line = line(original, "G1 F1200");
    let mut policy = policy();
    policy.feed_mm_s = Range {
        min: 0.1,
        max: donor.machine().max_feed_mm_s(),
    };
    policy.acceleration_mm_s2 = Range {
        min: 1.,
        max: donor.machine().max_acceleration_mm_s2(),
    };
    policy.max_commanded_flow_mm3_s = 50.;
    let edits = vec![
        ProcessEdit::Fan {
            line: fan_line,
            fraction: 0.75,
        },
        ProcessEdit::Feed {
            line: feed_line,
            mm_s: 25.,
        },
    ];
    let proposal = donor.propose(&edits, &policy).unwrap();
    assert_eq!(
        proposal.edited().plan.source_text.lines().count(),
        original.source_text.lines().count()
    );
    assert_eq!(
        proposal.edited().nominal_sha256,
        nominal_identity(original).unwrap()
    );
    assert_eq!(proposal.edited().deltas.len(), 2);
    for (i, (a, b)) in original
        .source_text
        .split_inclusive('\n')
        .zip(proposal.edited().plan.source_text.split_inclusive('\n'))
        .enumerate()
    {
        if i + 1 != fan_line && i + 1 != feed_line {
            assert_eq!(a, b, "No source crop or outside-window rewrite");
        }
    }
    let prepared = threedp_rs::sim_engine::direct::prepare_machine_observed_timing(
        &proposal.edited().plan,
        donor.machine(),
        &DirectOptions::default(),
    )
    .unwrap();
    let changed_move = prepared
        .moves()
        .iter()
        .find(|m| {
            m.origin.source_line.is_some_and(|l| l > feed_line) && m.process.extrusion_mm > 0.
        })
        .unwrap();
    assert_eq!(changed_move.process.fan[0], 0.75);
    assert_eq!(changed_move.process.feed_mm_s, Some(25.));
    assert!(
        prepared
            .issues()
            .iter()
            .any(|v| v["code"] == "missing_local_bead_profile")
    );
    assert!(
        prepared
            .issues()
            .iter()
            .any(|v| v["code"] == "machine_effect_unresolved")
    );
    let mut motion = machine();
    motion.max_velocity_mm_s = Some(donor.machine().max_feed_mm_s());
    motion.max_accel_mm_s2 = Some(donor.machine().max_acceleration_mm_s2());
    let timing = threedp_rs::sim_engine::direct::time_prepared(&prepared, &motion).unwrap();
    assert!(!timing.complete && !timing.unresolved.is_empty());
    assert!(timing.known_time_s > 0.);
    let options = SimOptions {
        thermal: "lumped".into(),
        max_elements: 100_000,
        ..SimOptions::default()
    };
    let model = input::load_model(
        &options.root,
        None,
        None,
        &json!({}),
        &json!({}),
        &json!({}),
    )
    .unwrap();
    let inputs=FrozenInputs::new(original.source_text.as_bytes(),model,json!({"captured_donor_sha256":donor.sha256(),"captured_runtime_sha256":simulation_binding(&options,&motion,&original.options.limits).unwrap(),"scope":"full donor command/accounting invariants; actual bead/target geometry unresolved"}),None).unwrap();
    let mut budget = request().budget;
    budget.max_retained_bytes = 512 * 1024 * 1024;
    budget.max_elapsed_ms = 180_000;
    budget.per_evaluation_ms = 30_000;
    let other = vec![ProcessEdit::Feed {
        line: feed_line,
        mm_s: 15.,
    }];
    let scratch = std::env::temp_dir().join(format!("fs10-full-donor-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&scratch).unwrap();
    let resources = CampaignResources {
        memory_bytes: 2 * 1024 * 1024 * 1024,
        worker_memory_bytes: 512 * 1024 * 1024,
        worker: optimization::worker::Runtime::bind(
            std::path::PathBuf::from(env!("CARGO_BIN_EXE_fslicer-worker")),
            scratch.clone(),
        )
        .unwrap(),
    };
    let report = campaign(
        donor,
        inputs,
        &[
            edits,
            other,
            vec![ProcessEdit::Fan {
                line: fan_line,
                fraction: 1.1,
            }],
        ],
        &policy,
        &options,
        &motion,
        &budget,
        &resources,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(report.proposed_denominator, 4);
    assert_eq!(report.generation_denominator, 4);
    assert_eq!(report.evaluation_denominator, 5);
    assert!(
        report.records[..3]
            .iter()
            .all(|r| r.proposal.is_some() && r.rejection.is_none())
    );
    assert_eq!(
        report.records[3].rejection.as_ref().unwrap().code,
        "process_bound"
    );
    for trial in &report.trials {
        let EvaluationOutcome::Complete { result } = &trial.outcome else {
            panic!("Actual full donor evaluation required: {:?}", trial.outcome)
        };
        assert!(result.evidence["timing"]["known_time_s"].as_f64().unwrap() > 0.);
        assert_eq!(result.evidence["timing"]["complete"], false);
        assert_eq!(
            result.evidence["strict_physical_simulation"]["state"],
            "failed"
        );
        assert_eq!(
            result.evidence["strict_physical_simulation"]["code"],
            "missing_local_profile"
        );
        assert!(
            result
                .hard
                .iter()
                .any(|g| g.name == "full_final_donor_process" && g.state == GateState::Unknown)
        );
        assert!(!result.feasible());
        assert!(result.soft.iter().all(|m| !m.eligible));
    }
    assert!(report.feasible_tradeoffs.is_empty());
    assert!(!report.selection_eligible && !report.dispatch_authorized);
    let bytes = serde_json::to_vec(&report).unwrap().len();
    assert_eq!(report.retention.result_serialized_bytes, bytes);
    assert!(bytes + report.retention.reserved_staging_bytes <= budget.max_retained_bytes);
    assert!(report.memory.retained_charge_bytes >= bytes * 16);
    assert!(report.memory.peak_reserved_bytes <= resources.memory_bytes);
    assert!(std::fs::read_dir(&scratch).unwrap().next().is_none());
    let mut tiny = budget.clone();
    tiny.max_retained_bytes = 1;
    let error = campaign(
        report.donor,
        report.inputs,
        &[],
        &policy,
        &options,
        &motion,
        &tiny,
        &resources,
        &AtomicBool::new(false),
    )
    .err()
    .unwrap();
    assert_eq!(
        error.code, "memory_budget",
        "Never return cloned full source under a one-byte cap"
    );
    std::fs::remove_dir(&scratch).unwrap();
}
#[test]
fn captured_full_donor_refuses_positive_dwell_and_changed_context_without_inventing_travel() {
    use optimization::bound_donor::CapturedDonor;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode");
    let captured = threedp_rs::lowering::MachineProfile::captured_q2(
        &path,
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &deposition::Limits::default(),
    )
    .unwrap();
    for dialect in [deposition::Dialect::Generic, deposition::Dialect::Prusa] {
        let options = ImportOptions {
            dialect,
            ..ImportOptions::default()
        };
        let rejected = CapturedDonor::new(captured.clone(), options).err().unwrap();
        assert_eq!(rejected.code, "donor_dialect_mismatch");
    }
    let mut changed_source = captured.clone();
    changed_source.reference_gcode =
        changed_source
            .reference_gcode
            .replacen("PRINT_START", "PRINT_OTHER", 1);
    changed_source.reference_sha256 =
        evidence::digest_bytes(changed_source.reference_gcode.as_bytes());
    let rejected = CapturedDonor::new(changed_source, captured_qidi_import_options())
        .err()
        .unwrap();
    assert_eq!(
        rejected.code, "machine_mismatch",
        "A caller-chosen replacement hash is not captured source authority"
    );
    let donor = CapturedDonor::new(captured, captured_qidi_import_options()).unwrap();
    let error = donor
        .propose(
            &[ProcessEdit::DwellAfter {
                line: line(donor.original(), "G1 Z1 F600"),
                seconds: 1.,
            }],
            &policy(),
        )
        .unwrap_err();
    assert_eq!(error.code, "unknown_causal_scope");
    let baseline = donor.propose(&[], &policy()).unwrap();
    assert_eq!(
        baseline.edited().plan.options.dialect,
        deposition::Dialect::Qidi
    );
    let error = donor
        .evaluate(
            &baseline,
            &policy(),
            &frozen(),
            &SimOptions::default(),
            &machine(),
            Instant::now() + std::time::Duration::from_secs(1),
        )
        .unwrap_err();
    assert_eq!(error.code, "donor_binding_changed");
    assert_eq!(
        donor.original().source_text.as_bytes(),
        include_bytes!("fixtures/fslicer_deposition/qidi-designed-pins.gcode")
    );
}

// Full real FS08 pipeline fixture, paired with archive and runtime evaluation.
mod native_campaign {
    use serde_json::{Value, json};
    use std::{
        fmt::Write as _,
        fs,
        path::{Path, PathBuf},
    };
    use threedp_rs::{
        deposition as d, evidence, lowering as l, manufacturing as m, native_schedule as ns,
        native_slice as n, optimization, planar as p,
    };
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("fs08-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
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
    fn box_stl() -> String {
        let vertices = [
            [0., 0., 0.],
            [8., 0., 0.],
            [8., 4., 0.],
            [0., 4., 0.],
            [0., 0., 0.36],
            [8., 0., 0.36],
            [8., 4., 0.36],
            [0., 4., 0.36],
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
        brief["intent"] =
            json!("A complete 8 by 4 by 0.36 mm solid spacer; software evidence only.");
        brief["requirements"] = json!([{"id":"solid-spacer","text":"Keep the complete rectangular spacer","kind":"functional","verify":"exact nominal native geometry; physical fit unmeasured"}]);
        brief["interfaces"] = json!([]);
        brief["acceptance"] = json!([]);
        brief["tolerances"]["per_interface"] = json!({});
        for (name, value) in [("x_mm", 8.), ("y_mm", 4.), ("z_mm", 0.36)] {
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
        fs::write(temp.0.join("cad/spacer.stl"), box_stl()).unwrap();
        let mesh = evidence::artifact(&temp.0.join("cad/spacer.stl")).unwrap();
        let mut cad: Value =
            serde_json::from_slice(&fs::read(temp.0.join("cad/opening.cad-part.json")).unwrap())
                .unwrap();
        write(
            &temp.0.join("cad/spacer-source.json"),
            &json!({"kind":"analytical-fixture","dimensions_mm":[8.,4.,0.36],"physical_evidence":false}),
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
                    max_mm: [8., 4., 0.36],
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
    fn options(temp: &Temp, frozen: &m::FrozenPlan) -> n::RunOptions {
        // Formatting is deliberately not FrozenPlan::publish's formatting: the
        // package must preserve these exact original bytes, not regenerate JSON.
        let bytes = format!(" \n{}\n\n", serde_json::to_string(frozen).unwrap());
        fs::write(temp.0.join("frozen-input.json"), bytes).unwrap();
        write(&temp.0.join("native-policy.json"), &policy());
        fs::copy(
            root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
            temp.0.join("reference.gcode"),
        )
        .unwrap();
        n::RunOptions {
            workspace: temp.0.clone(),
            plan: temp.0.join("frozen-input.json"),
            policy: temp.0.join("native-policy.json"),
            reference_gcode: temp.0.join("reference.gcode"),
        }
    }

    fn scheduler_profile() -> ns::ScheduleProfile {
        let frame = json!({"rotation":[[1.,0.,0.],[0.,1.,0.],[0.,0.,1.]],"translation_mm":[0.,0.,0.],"follows_nozzle_axis":[true,true,true]});
        let component = |name: &str, min: [f64; 3], max: [f64; 3]| json!({"id":name,"kind":name,"local_bounds":{"min":min,"max":max},"frame":frame,"uncertainty_mm":[0.,0.,0.],"source":"Explicit synthetic algorithm envelope; not measured Q2 hardware"});
        serde_json::from_value(json!({
        "envelope":{"qualification":{"kind":"controlled","description":"Native FS10 analytical software test, not Q2 qualification"},
            "machine_profile_sha256":evidence::artifact(&root().join("../profiles/qidi-q2/machine-q2-0.4.json")).unwrap().sha256,
            "components":[component("nozzle",[-0.1,-0.1,0.],[0.1,0.1,0.8]),component("heater",[-0.4,-0.4,1.],[0.4,0.4,2.]),
                component("shroud",[-0.6,-0.6,2.],[0.6,0.6,3.]),component("gantry",[-1.,-1.,10.],[1.,1.,11.])],
            "static_obstacles":[],"initial_occupied":[],"nozzle_reach":{"min":[0.,0.,0.],"max":[270.,270.,270.]},
            "raster_cell_mm":1.,"max_raster_cells":100000,"clearance_margin_mm":0.,"deposited_uncertainty_mm":[0.,0.,0.]},
        "motion":{"deposition_feed_mm_s":30.,"path_feed_overrides_mm_s":{},"travel_feed_mm_s":100.,"minimum_deposition_feed_mm_s":10.,
            "max_axis_feed_mm_s":[100.,100.,15.],"acceleration_mm_s2":1000.,"max_axis_acceleration_mm_s2":[1000.,1000.,500.],
            "max_volumetric_mm3_s":14.,"square_corner_velocity_mm_s":5.,"minimum_cruise_ratio":0.5,"minimum_layer_time_s":0.,
            "duration_uncertainty_fraction":0.,"retraction":{"minimum_xy_travel_mm":1.,"on_layer_change":true,"length_mm":0.8,"retract_feed_mm_s":30.,"recover_feed_mm_s":30.},"max_width_change_without_stop_mm":0.1},
        "initial_position":[158.,2.5,1.],"cooling_park":[150.,50.,2.],"lift_heights_mm":[1.,2.],"avoidance_xy_mm":[],"protected_surfaces":[],"travel_crossing_cost_s":0.,"max_attempts":1
    })).unwrap()
    }

    fn cli_fixture(
        temp: &Temp,
        frozen: &m::FrozenPlan,
    ) -> (PathBuf, String, PathBuf, PathBuf, PathBuf) {
        use threedp_rs::{
            optimization::cli,
            sim_engine::{input, run::SimOptions},
        };
        let native = n::run(&options(temp, frozen)).unwrap();
        assert_eq!(native.payload["pipeline_completed"], true);
        let directory = PathBuf::from(native.payload["attempt"].as_str().unwrap());
        let sha = native.payload["native_package"]["sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut policy = cli::policy_contract()["example"].clone();
        policy["choices"]
            .as_array_mut()
            .unwrap()
            .push(json!({"deposition_feed_mm_s":5000.,"acceleration_mm_s2":500.}));
        policy["search"]["max_candidates"] = json!(4);
        policy["search"]["max_elapsed_ms"] = json!(120000);
        // Relative paths may leave the policy directory; identity still comes
        // from the exact declared hash, never from lexical path containment.
        let thresholds = temp.0.join("thresholds.toml");
        fs::copy(
            root().join("../profiles/thresholds-default.toml"),
            &thresholds,
        )
        .unwrap();
        policy["simulation"]["thresholds"] = json!({
            "path":"../thresholds.toml", "sha256":evidence::digest(&thresholds).unwrap()
        });
        let policy_dir = temp.0.join("policy");
        fs::create_dir(&policy_dir).unwrap();
        let policy_path = policy_dir.join("optimization-policy.json");
        write(&policy_path, &policy);
        let options = SimOptions::default();
        let model = input::load_model(
            &options.root,
            None,
            None,
            &json!({}),
            &json!({}),
            &json!({}),
        )
        .unwrap();
        let model_path = temp.0.join("optimization-model.json");
        let context_path = temp.0.join("optimization-context.json");
        write(&model_path, &model);
        write(&context_path, &cli::policy_contract()["context_example"]);
        (directory, sha, policy_path, model_path, context_path)
    }
    fn cli_args(
        directory: &Path,
        sha: &str,
        policy: &Path,
        model: &Path,
        context: &Path,
        output: &Path,
    ) -> Vec<String> {
        vec![
            "optimize-native".into(),
            directory.display().to_string(),
            "--sha256".into(),
            sha.into(),
            "--policy".into(),
            policy.display().to_string(),
            "--model".into(),
            model.display().to_string(),
            "--context".into(),
            context.display().to_string(),
            "--output".into(),
            output.display().to_string(),
        ]
    }
    fn cli_output(args: &[String], expected: i32) -> Value {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
            .args(args)
            .env("SOURCE_DATE_EPOCH", "0")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if args.first().is_some_and(|arg| arg == "optimize-native") {
            assert!(output.stdout.len() < 64 * 1024);
        }
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["schema"], "3dp/1");
        assert_eq!(value["contract_version"], "1.1");
        assert_eq!(value["ok"], expected == 0);
        assert!(value.get("errors").is_none());
        assert_eq!(value["meta"]["utc"], "1970-01-01T00:00:00Z");
        if expected != 0 {
            assert!(value["error"].is_object());
            assert!(!value["recovery"].as_array().unwrap().is_empty());
        }
        assert!(serde_json::from_slice::<Value>(&output.stderr).is_err());
        value
    }
    #[test]
    fn optimize_native_cli_discovers_policy_and_keeps_argument_contract() {
        for args in [
            vec!["optimize-native", "--help"],
            vec!["help", "optimize-native"],
        ] {
            let document = cli_output(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>(), 0);
            if args[0] == "help" {
                assert_eq!(
                    document["policy_contract"]["schema"],
                    "3dp/native-optimization-policy/1"
                );
                assert_eq!(document["policy_contract"]["timeout_exit"]["code"], 4);
                let flow = &document["policy_contract"]["flow_tolerance_scope"];
                assert_eq!(
                    flow["pointer"],
                    threedp_rs::optimization::flow::AGREEMENT_POINTER
                );
                assert!(
                    flow["application"]
                        .as_str()
                        .unwrap()
                        .contains("every matched")
                );
                assert!(
                    flow["example_scope"]
                        .as_str()
                        .unwrap()
                        .contains("spacer software fixture")
                );
                assert_eq!(
                    flow["process_cap_scope"],
                    threedp_rs::optimization::flow::CAP_SCOPE
                );
                assert!(
                    document["policy_contract"]["input_paths"]
                        .as_str()
                        .unwrap()
                        .contains("../")
                );
            }
        }
        for args in [vec!["optimize-native"], vec!["optimize-native", "--wrong"]] {
            cli_output(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>(), 2);
        }
        let document = cli_output(&["capabilities".into()], 0);
        assert!(
            document["commands"]
                .as_array()
                .unwrap()
                .contains(&json!("optimize-native"))
        );
        assert!(document["arguments"]["optimize-native"].is_array());
        assert_eq!(document["native_optimization"]["printer_dispatch"], false);
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn real_optimize_native_cli_retains_full_archive_campaign_and_refuses_bad_inputs() {
        let (temp, frozen) = source();
        let (directory, sha, policy_path, model_path, context_path) = cli_fixture(&temp, &frozen);
        let output = temp.0.join("native-optimization");
        let args = cli_args(
            &directory,
            &sha,
            &policy_path,
            &model_path,
            &context_path,
            &output,
        );
        let result = cli_output(&args, 1);
        assert_eq!(result["error"]["code"], "native_gates_pending");
        assert_eq!(result["campaign_completed"], true);
        assert_eq!(result["meta"]["deterministic"], false);
        assert!(
            result["scope"]
                .as_str()
                .unwrap()
                .contains("artifact SHA is per-run")
        );
        assert_eq!(result["counts"]["proposed"], 4);
        assert_eq!(result["counts"]["generated"], 3);
        assert_eq!(result["counts"]["evaluated"], 5);
        assert_eq!(result["counts"]["confirmed_feasible"], 0);
        assert_eq!(result["counts"]["tradeoffs"], json!([]));
        assert_eq!(result["selection_eligible"], false);
        assert_eq!(result["dispatch_authorized"], false);
        let report_path = PathBuf::from(result["report"]["path"].as_str().unwrap());
        let report_sha = evidence::digest(&report_path).unwrap();
        assert_eq!(result["report"]["sha256"], report_sha);
        assert_eq!(
            result["report_bytes"],
            fs::metadata(&report_path).unwrap().len()
        );
        let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
        assert_eq!(report["schema"], "3dp/native-optimization-run/1");
        assert!(
            report["meta"]["phase_timing_scope"]
                .as_str()
                .unwrap()
                .contains("artifact SHA is per-run")
        );
        assert_eq!(report["search"]["baseline"]["package_sha256"], sha);
        assert_eq!(result["target_sha256"], frozen.plan().target_sha256());
        assert_eq!(report["search"]["proposed_denominator"], 4);
        assert_eq!(report["search"]["trials"].as_array().unwrap().len(), 5);
        let opened: optimization::timing::WorkerObservation =
            serde_json::from_value(report["meta"]["package_open"].clone()).unwrap();
        assert_eq!(opened.total.calls.0, 1);
        assert_eq!(opened.completed.0, 1);
        assert_eq!(opened.child_profiles_received.0, 1);
        assert_eq!(opened.child.package_replay.calls.0, 1);
        assert_eq!(opened.child.package_bind.calls.0, 1);
        let measured: optimization::timing::WorkerObservation =
            serde_json::from_value(report["search"]["meta"]["worker_observation"].clone()).unwrap();
        assert_eq!(measured.total.calls.0, 8);
        assert_eq!(measured.completed.0, 7);
        assert_eq!(measured.failed.0, 1); // Real rejected process choice, full failed envelope.
        assert_eq!(measured.child_profiles_received.0, 8);
        assert_eq!(measured.child.native_compose.calls.0, 2);
        assert_eq!(measured.child.direct_simulation.calls.0, 5);
        assert_eq!(measured.child.emitted_simulation.calls.0, 5);
        assert_eq!(measured.child.emitted_audit_returns.reused.0, 5);
        assert_eq!(measured.child.emitted_audit_returns.cold.0, 0);
        assert_eq!(measured.child.emitted_audit_returns.saturated.0, 0);
        for row in &report["search"]["candidates"].as_array().unwrap()[1..3] {
            assert!(
                row["product"]["product"]["audit"]["nominal_geometry_verified"]
                    .as_bool()
                    .unwrap()
            );
            assert!(!row["product"]["deltas"].as_array().unwrap().is_empty());
        }
        assert_eq!(
            report["search"]["candidates"][3]["rejection"]["code"],
            "native_process_bound"
        );
        assert!(
            result["peak_reserved_bytes"].as_u64().unwrap()
                <= report["policy"]["memory_bytes"].as_u64().unwrap()
        );
        assert!(
            result["report_bytes"].as_u64().unwrap()
                <= report["policy"]["max_report_bytes"].as_u64().unwrap()
        );
        assert!(fs::read_dir(output.join("work")).unwrap().next().is_none());
        for input in report["inputs"].as_array().unwrap() {
            let path = PathBuf::from(input["snapshot"]["path"].as_str().unwrap());
            assert_eq!(
                input["snapshot"]["sha256"],
                evidence::digest(&path).unwrap()
            );
        }
        assert_eq!(cli_output(&args, 5)["error"]["code"], "output_exists");
        assert_eq!(evidence::digest(&report_path).unwrap(), report_sha);
        let isolated = temp.0.join("without-companion");
        fs::create_dir(&isolated).unwrap();
        let conductor = isolated.join("threedp-rs");
        fs::copy(env!("CARGO_BIN_EXE_threedp-rs"), &conductor).unwrap();
        let unbundled_args = cli_args(
            &directory,
            &sha,
            &policy_path,
            &model_path,
            &context_path,
            &temp.0.join("unbundled-output"),
        );
        let unbundled = std::process::Command::new(&conductor)
            .args(&unbundled_args)
            .output()
            .unwrap();
        assert_eq!(unbundled.status.code(), Some(3));
        let unbundled: Value = serde_json::from_slice(&unbundled.stdout).unwrap();
        assert_eq!(unbundled["schema"], "3dp/1");
        assert_eq!(unbundled["error"]["code"], "worker_unavailable");
        assert!(!unbundled["recovery"].as_array().unwrap().is_empty());
        let missing = cli_args(
            &directory,
            &sha,
            &temp.0.join("missing.json"),
            &model_path,
            &context_path,
            &temp.0.join("missing-output"),
        );
        assert_eq!(cli_output(&missing, 2)["error"]["code"], "missing_input");
        let fifo = temp.0.join("policy.fifo");
        let fifo_c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        let device = temp.0.join("policy-device.json");
        std::os::unix::fs::symlink("/dev/zero", &device).unwrap();
        for (name, path) in [("fifo", fifo), ("device", device)] {
            let special = cli_args(
                &directory,
                &sha,
                &path,
                &model_path,
                &context_path,
                &temp.0.join(format!("{name}-output")),
            );
            assert_eq!(cli_output(&special, 2)["error"]["code"], "invalid_input");
            assert!(!temp.0.join(format!("{name}-output")).exists());
        }

        // Same real native package and snapshotted inputs. Invalid context must
        // be refused before replay can discover the deliberately wrong hash.
        let mut invalid_context: Value =
            serde_json::from_slice(&fs::read(&context_path).unwrap()).unwrap();
        invalid_context["native_prediction_agreement"][0]["absolute"] = json!(-1.);
        let invalid_context_path = temp.0.join("invalid-tolerance-context.json");
        write(&invalid_context_path, &invalid_context);
        let refused_output = temp.0.join("context-refused-before-replay");
        let invalid_args = cli_args(
            &directory,
            &"0".repeat(64),
            &policy_path,
            &model_path,
            &invalid_context_path,
            &refused_output,
        );
        let invalid_result = cli_output(&invalid_args, 2);
        assert_eq!(
            invalid_result["error"]["code"],
            "invalid_prediction_tolerance"
        );
        assert_eq!(invalid_result["output"], json!(refused_output));
        assert_eq!(
            fs::read(refused_output.join("inputs/context.json")).unwrap(),
            fs::read(&invalid_context_path).unwrap()
        );
        assert!(
            fs::read_dir(refused_output.join("work"))
                .unwrap()
                .next()
                .is_none()
        );
        assert!(invalid_result.get("report").is_none());
        assert!(invalid_result.get("partial_report").is_none());
        let wrong = cli_args(
            &directory,
            &"0".repeat(64),
            &policy_path,
            &model_path,
            &context_path,
            &temp.0.join("wrong-hash"),
        );
        assert_eq!(cli_output(&wrong, 5)["error"]["code"], "stale_hash");
        let huge = temp.0.join("huge-policy.json");
        fs::write(
            &huge,
            vec![b' '; threedp_rs::optimization::cli::POLICY_MAX_BYTES + 1],
        )
        .unwrap();
        let oversized = cli_args(
            &directory,
            &sha,
            &huge,
            &model_path,
            &context_path,
            &temp.0.join("huge-output"),
        );
        assert_eq!(
            cli_output(&oversized, 1)["error"]["code"],
            "resource_budget"
        );
        let original_policy: Value =
            serde_json::from_slice(&fs::read(&policy_path).unwrap()).unwrap();
        let mut restricted = original_policy.clone();
        restricted["reader"]["memory_bytes"] = json!(1);
        let restricted_path = policy_path.parent().unwrap().join("restricted.json");
        write(&restricted_path, &restricted);
        let restricted_args = cli_args(
            &directory,
            &sha,
            &restricted_path,
            &model_path,
            &context_path,
            &temp.0.join("restricted-output"),
        );
        assert_eq!(
            cli_output(&restricted_args, 1)["error"]["code"],
            "resource_budget"
        );
        let mut tiny = original_policy.clone();
        tiny["max_input_bytes"] = json!(1);
        write(&restricted_path, &tiny);
        let small_input = cli_args(
            &directory,
            &sha,
            &restricted_path,
            &model_path,
            &context_path,
            &temp.0.join("small-input"),
        );
        assert_eq!(
            cli_output(&small_input, 1)["error"]["code"],
            "resource_budget"
        );
        let mut disk = original_policy.clone();
        disk["max_disk_bytes"] = json!(1);
        write(&restricted_path, &disk);
        let small_disk = cli_args(
            &directory,
            &sha,
            &restricted_path,
            &model_path,
            &context_path,
            &temp.0.join("small-disk"),
        );
        assert_eq!(cli_output(&small_disk, 1)["error"]["code"], "disk_budget");
        let mut timed = original_policy.clone();
        timed["replay_timeout_ms"] = json!(1);
        write(&restricted_path, &timed);
        let timed_args = cli_args(
            &directory,
            &sha,
            &restricted_path,
            &model_path,
            &context_path,
            &temp.0.join("timed"),
        );
        assert_eq!(cli_output(&timed_args, 4)["error"]["code"], "timeout");
        let mut overflow = original_policy;
        overflow["publication_ms"] = json!(u64::MAX);
        write(&restricted_path, &overflow);
        let overflow_args = cli_args(
            &directory,
            &sha,
            &restricted_path,
            &model_path,
            &context_path,
            &temp.0.join("overflow"),
        );
        // Platform Instant ranges differ; arithmetic overflow is separately
        // rejected using reader seconds, before any package engine starts.
        overflow["reader"]["wall_time_seconds"] = json!(u64::MAX);
        write(&restricted_path, &overflow);
        assert_eq!(
            cli_output(&overflow_args, 2)["error"]["code"],
            "invalid_budget"
        );
        let changed = temp.0.join("changed-package");
        copy(&directory, &changed);
        fs::write(changed.join("native.gcode"), "changed\n").unwrap();
        let changed_args = cli_args(
            &changed,
            &sha,
            &policy_path,
            &model_path,
            &context_path,
            &temp.0.join("changed-output"),
        );
        assert_eq!(cli_output(&changed_args, 5)["error"]["code"], "stale_hash");
        assert_eq!(evidence::digest(&report_path).unwrap(), report_sha);
        let thresholds = temp.0.join("thresholds.toml");
        fs::write(&thresholds, "changed relative input\n").unwrap();
        let changed_thresholds = cli_args(
            &directory,
            &sha,
            &policy_path,
            &model_path,
            &context_path,
            &temp.0.join("changed-thresholds"),
        );
        assert_eq!(
            cli_output(&changed_thresholds, 5)["error"]["code"],
            "stale_hash"
        );
        assert!(!temp.0.join("changed-thresholds").exists());
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn optimize_native_cli_refuses_original_budget_before_loading_execution() {
        let (temp, frozen) = source();
        let (directory, sha, policy, model, context) = cli_fixture(&temp, &frozen);
        let mut value: Value = serde_json::from_slice(&fs::read(&policy).unwrap()).unwrap();
        value["memory_bytes"] = json!(frozen.request().declaration().resources.memory_bytes + 1);
        write(&policy, &value);
        let incomplete = temp.0.join("missing-execution");
        copy(&directory, &incomplete);
        fs::remove_file(incomplete.join("execution.json")).unwrap();
        let output = temp.0.join("over-original");
        let document = cli_output(
            &cli_args(&incomplete, &sha, &policy, &model, &context, &output),
            1,
        );
        // If inventory or full replay started, the absent execution would fail
        // first. The exact original declaration must instead refuse admission.
        assert_eq!(document["error"]["code"], "memory_budget");
        assert!(
            document["error"]["message"]
                .as_str()
                .unwrap()
                .contains("replay was not started")
        );
        assert_eq!(document["output"], json!(output));
        assert!(document.get("report").is_none());
        assert!(document.get("partial_report").is_none());
        assert!(fs::read_dir(output.join("work")).unwrap().next().is_none());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn optimize_native_cli_cancels_actual_replay_child_without_claiming_a_report() {
        cancel_native_cli_child("open_native", false);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn optimize_native_cli_cancels_actual_child_and_publishes_all_started_search_evidence() {
        cancel_native_cli_child("generate", true);
    }

    #[cfg(target_os = "linux")]
    fn cancel_native_cli_child(task_kind: &str, expect_report: bool) {
        use std::io::Read as _;
        use std::time::{Duration, Instant};
        let (temp, frozen) = source();
        let (directory, sha, policy, model, context) = cli_fixture(&temp, &frozen);
        let output = temp.0.join("interrupted");
        let args = cli_args(&directory, &sha, &policy, &model, &context, &output);
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
            .args(&args)
            .env("SOURCE_DATE_EPOCH", "0")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut observed_child_pids = Vec::<u32>::new();
        let mut saw_requested_child = false;
        let task_marker = format!("\"kind\":\"{task_kind}\"");
        while Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            let children =
                fs::read_to_string(format!("/proc/{}/task/{}/children", child.id(), child.id()))
                    .unwrap_or_default();
            if !children.trim().is_empty() {
                if let Ok(entries) = fs::read_dir(output.join("work")) {
                    for entry in entries.flatten() {
                        if let Ok(mut file) = fs::File::open(entry.path().join("request.json")) {
                            let mut prefix = [0; 64];
                            let n = file.read(&mut prefix).unwrap_or(0);
                            if String::from_utf8_lossy(&prefix[..n]).contains(&task_marker) {
                                observed_child_pids = children
                                    .split_whitespace()
                                    .map(|pid| pid.parse::<u32>().expect("proc child PID"))
                                    .collect();
                                saw_requested_child = true;
                            }
                        }
                    }
                }
            }
            if saw_requested_child {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // Send only to this CLI; its bounded runner kills/reaps its own child.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGINT);
        }
        let result = child.wait_with_output().unwrap();
        assert!(
            saw_requested_child,
            "A real {task_kind} child must be running before interruption"
        );
        assert_eq!(
            result.status.code(),
            Some(130),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        assert!(!observed_child_pids.is_empty());
        for pid in observed_child_pids {
            assert!(
                !PathBuf::from(format!("/proc/{pid}")).exists(),
                "Interrupted {task_kind} worker {pid} must be killed and reaped before the CLI exits"
            );
        }
        let document: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(document["schema"], "3dp/1");
        assert_eq!(document["error"]["code"], "cancelled");
        assert!(!document["recovery"].as_array().unwrap().is_empty());
        assert!(serde_json::from_slice::<Value>(&result.stderr).is_err());
        if !expect_report {
            assert_eq!(
                document["error"]["message"],
                "Cancelled during bounded package replay."
            );
            assert_eq!(document["output"], json!(output));
            assert!(document.get("report").is_none());
            assert!(document.get("partial_report").is_none());
            assert!(!output.join("report.json").exists());
            assert!(!output.join("report.partial.json").exists());
            assert!(fs::read_dir(output.join("work")).unwrap().next().is_none());
            return;
        }
        let report_path = PathBuf::from(document["report"]["path"].as_str().unwrap());
        assert_eq!(
            document["report"]["sha256"],
            evidence::digest(&report_path).unwrap()
        );
        let report: Value = serde_json::from_slice(&fs::read(report_path).unwrap()).unwrap();
        assert_eq!(report["search"]["proposed_denominator"], 4);
        assert_eq!(report["search"]["candidates"].as_array().unwrap().len(), 4);
        assert!(report["search"]["generation_denominator"].as_u64().unwrap() >= 1);
        assert_eq!(
            report["search"]["evaluation_denominator"].as_u64().unwrap() as usize,
            report["search"]["trials"].as_array().unwrap().len()
        );
        assert!(fs::read_dir(output.join("work")).unwrap().next().is_none());
        assert_eq!(document["dispatch_authorized"], false);
    }

    // Full byte equality, with failure output independent of artifact length.
    // No canonicalization, field removal, float tolerance or numeric rewriting.
    fn assert_exact_bytes(label: &str, expected: &[u8], actual: &[u8]) {
        if expected == actual {
            return;
        }
        let first = expected
            .iter()
            .zip(actual)
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| expected.len().min(actual.len()));
        let start = first.saturating_sub(16);
        let end = first.saturating_add(17);
        panic!(
            "{label}: byte mismatch at {first}; lengths expected={} actual={}; SHA256 expected={} actual={}; expected[{start}..]={:?}; actual[{start}..]={:?}",
            expected.len(),
            actual.len(),
            evidence::digest_bytes(expected),
            evidence::digest_bytes(actual),
            &expected[start..end.min(expected.len())],
            &actual[start..end.min(actual.len())],
        );
    }

    #[test]
    fn exact_byte_diagnostic_rejects_first_last_and_length_changes_with_bounded_output() {
        let expected = vec![b'x'; 4096];
        assert_exact_bytes("equal", &expected, &expected);
        for at in [0, expected.len() - 1, expected.len()] {
            let mut actual = expected.clone();
            if at == actual.len() {
                actual.push(b'y');
            } else {
                actual[at] = b'y';
            }
            let failure = std::panic::catch_unwind(|| {
                assert_exact_bytes("complete report", &expected, &actual)
            })
            .unwrap_err();
            let message = failure.downcast_ref::<String>().unwrap();
            assert!(message.contains(&format!("byte mismatch at {at};")));
            assert!(message.contains(&format!("lengths expected=4096 actual={};", actual.len())));
            assert!(message.len() <= 1024, "Byte diagnostic must stay bounded");
        }
        let failure =
            std::panic::catch_unwind(|| assert_exact_bytes("empty", b"", b"x")).unwrap_err();
        assert!(
            failure
                .downcast_ref::<String>()
                .unwrap()
                .contains("byte mismatch at 0;")
        );
    }

    // Exercise the real final audit + independent FS02 + Engine routes on the
    // existing baseline and both generated process variants, without any new
    // corpus, synthetic report, normalization or physical eligibility claim.
    fn assert_audited_emitted_conformance(
        execution: &l::ExecutionPlan,
        output: &l::LoweredOutput,
        options: &threedp_rs::sim_engine::run::SimOptions,
        input: &threedp_rs::sim_engine::direct::DirectOptions,
    ) {
        use threedp_rs::sim_engine::direct;
        let cold_audit = l::audit(
            execution,
            output.gcode.as_bytes(),
            &output.sidecar,
            &input.limits,
        )
        .unwrap();
        let proof = l::audit_output(execution, output, &input.limits).unwrap();
        assert_exact_bytes(
            "full audit",
            &serde_json::to_vec(&cold_audit).unwrap(),
            &serde_json::to_vec(proof.report()).unwrap(),
        );
        let (reused, route) = direct::prepare_emitted_audited(proof, input).unwrap();
        assert_eq!(route, direct::AuditReuseDisposition::ReusedImmutableAudit);
        let cold = direct::prepare_emitted(execution, output, input).unwrap();
        assert_eq!(reused.sha256(), cold.sha256());
        assert_eq!(reused.identity(), cold.identity());
        assert_eq!(reused.accounting(), cold.accounting());
        assert_eq!(reused.issues(), cold.issues());
        assert_exact_bytes(
            "all prepared moves",
            &serde_json::to_vec(cold.moves()).unwrap(),
            &serde_json::to_vec(reused.moves()).unwrap(),
        );
        assert!(
            reused
                .issues()
                .iter()
                .any(|v| v["code"] == "execution_unresolved")
        );
        drop((cold, reused, cold_audit));
        let cold = direct::simulate_emitted(execution, output, options, input).unwrap();
        let proof = l::audit_output(execution, output, &input.limits).unwrap();
        let (reused, route) = direct::simulate_emitted_audited(proof, options, input).unwrap();
        assert_eq!(route, direct::AuditReuseDisposition::ReusedImmutableAudit);
        assert!(
            !cold.view.is_empty(),
            "Real native physics deposition is required"
        );
        assert_exact_bytes(
            "full simulation report",
            &serde_json::to_vec(&cold.report).unwrap(),
            &serde_json::to_vec(&reused.report).unwrap(),
        );
        assert_exact_bytes(
            "full SimView",
            &serde_json::to_vec(&cold.view).unwrap(),
            &serde_json::to_vec(&reused.view).unwrap(),
        );
    }

    fn assert_audited_emitted_boundaries(
        execution: &l::ExecutionPlan,
        output: &l::LoweredOutput,
        input: &threedp_rs::sim_engine::direct::DirectOptions,
        source_mesh: &Path,
        donor_capture_file: &Path,
    ) {
        use threedp_rs::sim_engine::direct;
        // A different (even looser) single limit triggers a cold audit. The
        // entire struct is compared, not just the fields touched by this file.
        // The default line limit is already the absolute parser ceiling.
        // Produce a valid proof at one byte below that ceiling, then loosen
        // only that field back to the unchanged original admissible limit.
        let mut proof_input = input.clone();
        proof_input.limits.max_line_bytes -= 1;
        assert!(
            output
                .gcode
                .lines()
                .all(|line| line.len() + 1 <= proof_input.limits.max_line_bytes)
        );
        let unequal = input.clone();
        let proof = l::audit_output(execution, output, &proof_input.limits).unwrap();
        let (cold_fallback, route) = direct::prepare_emitted_audited(proof, &unequal).unwrap();
        assert_eq!(route, direct::AuditReuseDisposition::ColdAudit);
        let cold = direct::prepare_emitted(execution, output, &unequal).unwrap();
        assert_eq!(cold_fallback.sha256(), cold.sha256());
        assert_exact_bytes(
            "cold fallback prepared moves",
            &serde_json::to_vec(cold.moves()).unwrap(),
            &serde_json::to_vec(cold_fallback.moves()).unwrap(),
        );
        drop((cold_fallback, cold));
        // Crossing the actual hard ceiling must refuse identically on the
        // audited and cold paths; a matching prior audit cannot admit it.
        let mut invalid = input.clone();
        invalid.limits.max_line_bytes += 1;
        let proof = l::audit_output(execution, output, &input.limits).unwrap();
        let invalid_reused = direct::prepare_emitted_audited(proof, &invalid).unwrap_err();
        let invalid_cold = direct::prepare_emitted(execution, output, &invalid).unwrap_err();
        assert!(invalid_cold.message.contains("invalid_budget"));
        assert_eq!(invalid_reused.code, invalid_cold.code);
        assert_eq!(invalid_reused.message, invalid_cold.message);
        assert_eq!(invalid_reused.exit_code, invalid_cold.exit_code);
        let proof = l::audit_output(execution, output, &input.limits).unwrap();
        let mut strict = input.clone();
        strict.limits.max_line_bytes = 1;
        let reused_error = direct::prepare_emitted_audited(proof, &strict).unwrap_err();
        let cold_error = direct::prepare_emitted(execution, output, &strict).unwrap_err();
        assert_eq!(reused_error.code, cold_error.code);
        assert_eq!(reused_error.message, cold_error.message);
        assert_eq!(reused_error.exit_code, cold_error.exit_code);

        // Both routes consume the SAME owned captured donor bytes. The original
        // capture path is not part of MachineProfile and is not reopened by
        // either route. This states existing snapshot scope, not fresh disk proof.
        let original_capture = fs::read(donor_capture_file).unwrap();
        assert_eq!(
            evidence::digest_bytes(&original_capture),
            execution.machine.reference_sha256
        );
        let proof = l::audit_output(execution, output, &input.limits).unwrap();
        fs::write(donor_capture_file, b"changed original capture path\n").unwrap();
        let reused = direct::prepare_emitted_audited(proof, input);
        let cold = direct::prepare_emitted(execution, output, input);
        fs::write(donor_capture_file, original_capture).unwrap();
        let (reused, route) = reused.unwrap();
        let cold = cold.unwrap();
        assert_eq!(route, direct::AuditReuseDisposition::ReusedImmutableAudit);
        assert_eq!(reused.sha256(), cold.sha256());
        drop((reused, cold));

        // A real source file IS reopened by use-time plan.validate. Errors must
        // be identical including mapping, not merely both refusals.
        let proof = l::audit_output(execution, output, &input.limits).unwrap();
        let original_mesh = fs::read(source_mesh).unwrap();
        fs::write(source_mesh, b"changed bound geometry\n").unwrap();
        let reused_error = direct::prepare_emitted_audited(proof, input).unwrap_err();
        let cold_error = direct::prepare_emitted(execution, output, input).unwrap_err();
        fs::write(source_mesh, original_mesh).unwrap();
        assert_eq!(reused_error.code, "lowering_audit");
        assert_eq!(reused_error.code, cold_error.code);
        assert_eq!(reused_error.message, cold_error.message);
        assert_eq!(reused_error.exit_code, cold_error.exit_code);

        // Rehashed snapshots and sidecars never mint capabilities for forged
        // source or final command data; no test-only constructor exists.
        let mut changed = execution.clone();
        changed.machine.reference_gcode.push_str("; changed\n");
        changed.machine.reference_sha256 =
            evidence::digest_bytes(changed.machine.reference_gcode.as_bytes());
        changed.sha256 = changed.content_hash().unwrap();
        let a = l::audit_output(&changed, output, &input.limits)
            .err()
            .unwrap();
        let b = l::audit(
            &changed,
            output.gcode.as_bytes(),
            &output.sidecar,
            &input.limits,
        )
        .unwrap_err();
        assert_eq!(a, b);
        let mut changed = output.clone();
        changed.gcode.push_str("G1 X0 Y0 Z0 E1 F1\n");
        changed.sidecar.gcode_sha256 = evidence::digest_bytes(changed.gcode.as_bytes());
        changed.sidecar.sha256 = changed.sidecar.content_hash().unwrap();
        let a = l::audit_output(execution, &changed, &input.limits)
            .err()
            .unwrap();
        let b = l::audit(
            execution,
            changed.gcode.as_bytes(),
            &changed.sidecar,
            &input.limits,
        )
        .unwrap_err();
        assert_eq!(a, b);
    }

    #[test]
    fn real_native_archive_baseline_and_bounded_variants_retain_all_attempts() {
        use std::sync::atomic::AtomicBool;
        use threedp_rs::optimization::{self, native, native_search};
        use threedp_rs::sim_engine::{direct::DirectOptions, input, run::SimOptions};
        let (temp, frozen) = source();
        let run = n::run(&options(&temp, &frozen)).unwrap();
        assert_eq!(run.payload["pipeline_completed"], true);
        let directory = PathBuf::from(run.payload["native_package"]["path"].as_str().unwrap());
        // FS08 returns manifest path; reopening requires its containing directory.
        let directory = if directory.is_file() {
            directory.parent().unwrap().to_path_buf()
        } else {
            directory
        };
        let sha = run.payload["native_package"]["sha256"].as_str().unwrap();
        let opts = SimOptions {
            thermal: "lumped".into(),
            max_elements: 100_000,
            ..SimOptions::default()
        };
        let model =
            input::load_model(&opts.root, None, None, &json!({}), &json!({}), &json!({})).unwrap();
        let scope = json!({"test_scope":"native analytical geometry; no physical acceptance", "native_prediction_agreement":[
        {"pointer":"/timing/total_time_s","absolute":0.001,"relative":0.000001},
        {"pointer":"/volume_accounting/deposited_command_known_mm3","absolute":0.0001,"relative":0.000001},
        // Predeclared nominal arithmetic agreement for these finite native
        // segments: micrometre XYZ and nanometre E serialization, not calibration.
        {"pointer":"/command_accounting/native_body_peak_commanded_flow_mm3_s","absolute":0.0001,"relative":0.000001}]});
        let binding = native::open_package(
            &directory,
            sha,
            model.clone(),
            scope.clone(),
            &d::Limits::default(),
            &n::ReaderResources {
                memory_bytes: 2 * 1024 * 1024 * 1024,
                wall_time_seconds: 120,
            },
        )
        .unwrap();
        assert_eq!(
            binding.inspection["request_sha256"],
            frozen.request_sha256()
        );
        assert_eq!(
            binding.inspection["candidate_sha256"],
            frozen.candidate_sha256()
        );
        assert_eq!(
            binding.inputs.target_sha256(),
            frozen.plan().target_sha256()
        );
        assert_eq!(binding.inspection["selection_eligible"], false);
        assert!(
            binding.inspection["gates"]
                .as_array()
                .unwrap()
                .iter()
                .any(|g| g["code"] == "comparative_bounds_unverified")
        );
        let choices = vec![
            native::NativeProcessChoice {
                deposition_feed_mm_s: 20.,
                acceleration_mm_s2: 500.,
            },
            native::NativeProcessChoice {
                deposition_feed_mm_s: 40.,
                acceleration_mm_s2: 500.,
            },
            native::NativeProcessChoice {
                deposition_feed_mm_s: 5000.,
                acceleration_mm_s2: 500.,
            },
        ];
        let mut budget = super::request().budget;
        budget.max_retained_bytes = 64 * 1024 * 1024;
        budget.max_elapsed_ms = 240_000;
        budget.per_evaluation_ms = 20_000;
        let request = native_search::NativeSearchRequest {
            choices,
            bounds: super::policy(),
            budget,
            generation_memory_bytes: 512 * 1024 * 1024,
            memory_bytes: 2 * 1024 * 1024 * 1024,
            worker: optimization::worker::Runtime::bind(
                PathBuf::from(env!("CARGO_BIN_EXE_fslicer-worker")),
                temp.0.clone(),
            )
            .unwrap(),
        };
        // The same real archive and model, but a malformed NON-flow entry.
        // A deliberately unavailable evaluator input makes ordering observable:
        // whole-list validation must refuse before runtime binding or workers.
        let mut invalid_scope = scope.clone();
        invalid_scope["native_prediction_agreement"][0]["relative"] = json!(-1.);
        let bad_binding = native::open_package(
            &directory,
            sha,
            model.clone(),
            invalid_scope,
            &d::Limits::default(),
            &binding.reader_resources,
        )
        .unwrap();
        let mut unavailable_options = opts.clone();
        unavailable_options.thresholds = Some(temp.0.join("preflight-never-open-thresholds.toml"));
        let invalid = native_search::search(
            bad_binding,
            &request,
            &unavailable_options,
            &DirectOptions::default(),
            &AtomicBool::new(false),
        )
        .err()
        .expect("Invalid frozen list must refuse preflight");
        assert_eq!(invalid.code, "invalid_prediction_tolerance");
        assert!(!fs::read_dir(&temp.0).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("fs10-")
        }));
        let mut report = native_search::search(
            binding,
            &request,
            &opts,
            &DirectOptions::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let comparison = report.command_comparison.as_ref().unwrap();
        {
            let mut complete = report
                .trials
                .iter()
                .filter(|trial| trial.tier == optimization::Tier::Confirm)
                .filter_map(|trial| match &trial.outcome {
                    optimization::EvaluationOutcome::Complete { result } => {
                        Some((trial.candidate, &result.evidence))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            complete.sort_by_key(|(candidate, _)| *candidate);
            assert_eq!(complete.len(), 3);
            assert_eq!(
                complete.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
                vec![0, 1, 2]
            );
            let baseline = complete[0].1;
            let baseline_rows = baseline["command_accounting"]["rows"].as_array().unwrap();
            assert_eq!(baseline_rows.len(), 54);
            for (_, evidence) in complete.iter().skip(1) {
                let rows = evidence["command_accounting"]["rows"].as_array().unwrap();
                assert_eq!(rows.len(), baseline_rows.len());
                for (before, after) in baseline_rows.iter().zip(rows) {
                    assert_eq!(before["origin"], after["origin"]);
                    for route in ["direct", "emitted"] {
                        for field in ["volume_mm3", "length_mm"] {
                            assert_eq!(before[route][field], after[route][field]);
                        }
                    }
                }
                assert_eq!(
                    baseline["command_geometry_sha256"],
                    evidence["command_geometry_sha256"]
                );
            }
            let uncertain = |evidence: &serde_json::Value| {
                evidence["simulation"]["execution_scope"]["reasons"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["code"] == "execution_uncertain")
                    .unwrap()["count"]
                    .as_u64()
                    .unwrap()
            };
            assert_eq!(
                (
                    uncertain(complete[0].1),
                    uncertain(complete[1].1),
                    uncertain(complete[2].1)
                ),
                (229, 228, 229)
            );
        }
        assert_eq!(comparison.schema, "3dp/native-command-comparison/1");
        assert_eq!(comparison.faster_variant, Some(2));
        assert_eq!(comparison.rows.len(), 4);
        assert_eq!(comparison.rows[0].disposition, "baseline");
        assert_eq!(comparison.rows[1].disposition, "excluded");
        assert_eq!(
            comparison.rows[1].reason,
            "physics_or_execution_scope_changed"
        );
        assert_eq!(comparison.rows[2].disposition, "comparable");
        assert_eq!(comparison.rows[3].disposition, "excluded");
        assert!(
            comparison.rows[2].nominal_body_feed_time_s.unwrap()
                < comparison.rows[0].nominal_body_feed_time_s.unwrap()
        );
        assert_eq!(
            comparison.rows[0].commanded_body_material_mm3,
            comparison.rows[2].commanded_body_material_mm3
        );
        assert!(!comparison.selection_eligible && !comparison.physical_superiority_claimed);
        assert!(
            report
                .candidates
                .iter()
                .all(|candidate| !candidate.confirmed_feasible)
        );

        // The same retained real evaluations cannot choose a variant after a
        // physics-mode change, geometry change or lost command agreement.
        let confirmed = report
            .trials
            .iter()
            .position(|trial| trial.candidate == 2 && trial.tier == optimization::Tier::Confirm)
            .unwrap();
        let optimization::EvaluationOutcome::Complete { result } =
            &mut report.trials[confirmed].outcome
        else {
            panic!("Actual confirmation required")
        };
        let original_mode = result.evidence["simulation"]["numerical_mode"].clone();
        result.evidence["simulation"]["numerical_mode"]["element_mm"] = json!(0.9);
        let changed_mode = native_search::compare_verified_commands(
            &report,
            request.bounds.max_commanded_flow_mm3_s,
        );
        assert_ne!(changed_mode.faster_variant, Some(2));
        assert_eq!(changed_mode.rows[2].reason, "physics_scope_mismatch");
        let optimization::EvaluationOutcome::Complete { result } =
            &mut report.trials[confirmed].outcome
        else {
            unreachable!()
        };
        result.evidence["simulation"]["numerical_mode"] = original_mode;
        let original_scope = result.evidence["simulation"]["execution_scope"].clone();
        result.evidence["simulation"]["execution_scope"]["reasons"]
            .as_array_mut()
            .unwrap()
            .push(json!({"code":"planted_scope_change"}));
        let changed_scope = native_search::compare_verified_commands(
            &report,
            request.bounds.max_commanded_flow_mm3_s,
        );
        assert_ne!(changed_scope.faster_variant, Some(2));
        assert_eq!(
            changed_scope.rows[2].reason,
            "physics_or_execution_scope_changed"
        );
        let optimization::EvaluationOutcome::Complete { result } =
            &mut report.trials[confirmed].outcome
        else {
            unreachable!()
        };
        result.evidence["simulation"]["execution_scope"] = original_scope;
        let original_scope = result.evidence["simulation"]["execution_scope"].clone();
        for field in ["code", "count", "reason"] {
            let optimization::EvaluationOutcome::Complete { result } =
                &mut report.trials[confirmed].outcome
            else {
                unreachable!()
            };
            result.evidence["simulation"]["execution_scope"] = original_scope.clone();
            let row = result.evidence["simulation"]["execution_scope"]["reasons"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|row| {
                    row["code"].as_str().is_some()
                        && row["count"].as_u64().is_some()
                        && row["reason"].as_str().is_some()
                })
                .expect("Actual issue with code, count and reason required");
            let changed_value = if field == "count" {
                json!(row[field].as_u64().unwrap() + 1)
            } else {
                json!(format!("{} changed", row[field].as_str().unwrap()))
            };
            row[field] = changed_value;
            let changed = native_search::compare_verified_commands(
                &report,
                request.bounds.max_commanded_flow_mm3_s,
            );
            assert_eq!(changed.rows[2].reason, "physics_or_execution_scope_changed");
            assert_ne!(changed.faster_variant, Some(2));
        }
        let optimization::EvaluationOutcome::Complete { result } =
            &mut report.trials[confirmed].outcome
        else {
            unreachable!()
        };
        result.evidence["simulation"]["execution_scope"] = original_scope.clone();
        let rows = result.evidence["simulation"]["execution_scope"]["reasons"]
            .as_array_mut()
            .unwrap();
        let row = rows
            .iter_mut()
            .find(|row| {
                row["last_event_id"]
                    .as_str()
                    .is_some_and(|id| id.contains("/effect/"))
            })
            .unwrap();
        let id = row["last_event_id"].as_str().unwrap().to_owned();
        let (head, effect) = id.rsplit_once("/effect/").unwrap();
        row["last_event_id"] = json!(format!(
            "{head}/effect/{}",
            effect.parse::<usize>().unwrap() + 1
        ));
        let changed_effect = native_search::compare_verified_commands(
            &report,
            request.bounds.max_commanded_flow_mm3_s,
        );
        assert_eq!(
            changed_effect.rows[2].reason,
            "physics_or_execution_scope_changed"
        );
        assert_ne!(changed_effect.faster_variant, Some(2));
        let id = original_scope["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|row| row["first_event_id"].as_str())
            .expect("Actual source-located issue required");
        let (prefix, _) = id.split_once(':').unwrap();
        let changed_first = if id.starts_with('0') { '1' } else { '0' };
        for malformed in [
            format!("{changed_first}{}", &id[1..]),
            format!("{prefix}:not-a-line"),
        ] {
            let optimization::EvaluationOutcome::Complete { result } =
                &mut report.trials[confirmed].outcome
            else {
                unreachable!()
            };
            result.evidence["simulation"]["execution_scope"] = original_scope.clone();
            let row = result.evidence["simulation"]["execution_scope"]["reasons"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|row| row["first_event_id"].as_str().is_some())
                .unwrap();
            row["first_event_id"] = json!(malformed);
            let malformed_id = native_search::compare_verified_commands(
                &report,
                request.bounds.max_commanded_flow_mm3_s,
            );
            assert_eq!(
                malformed_id.rows[2].reason,
                "execution_scope_event_id_invalid"
            );
            assert_ne!(malformed_id.faster_variant, Some(2));
        }
        let optimization::EvaluationOutcome::Complete { result } =
            &mut report.trials[confirmed].outcome
        else {
            unreachable!()
        };
        result.evidence["simulation"]["execution_scope"] = original_scope;
        let original_geometry = result.evidence["command_geometry_sha256"].clone();
        result.evidence["command_geometry_sha256"] =
            json!(if original_geometry == json!("f".repeat(64)) {
                "e".repeat(64)
            } else {
                "f".repeat(64)
            });
        let changed_geometry = native_search::compare_verified_commands(
            &report,
            request.bounds.max_commanded_flow_mm3_s,
        );
        assert_ne!(changed_geometry.faster_variant, Some(2));
        assert_eq!(
            changed_geometry.rows[2].reason,
            "deposition_geometry_or_material_changed"
        );
        let optimization::EvaluationOutcome::Complete { result } =
            &mut report.trials[confirmed].outcome
        else {
            unreachable!()
        };
        result.evidence["command_geometry_sha256"] = original_geometry;
        let agreement = result
            .hard
            .iter_mut()
            .find(|gate| gate.name == "native_command_flow_agreement")
            .unwrap();
        agreement.state = optimization::GateState::Unknown;
        let missing_agreement = native_search::compare_verified_commands(
            &report,
            request.bounds.max_commanded_flow_mm3_s,
        );
        assert_ne!(missing_agreement.faster_variant, Some(2));
        assert_eq!(missing_agreement.rows[2].reason, "command_gate_not_passed");
        let optimization::EvaluationOutcome::Complete { result } =
            &mut report.trials[confirmed].outcome
        else {
            unreachable!()
        };
        result
            .hard
            .iter_mut()
            .find(|gate| gate.name == "native_command_flow_agreement")
            .unwrap()
            .state = optimization::GateState::Pass;
        let too_tight = native_search::compare_verified_commands(&report, 0.000001);
        assert_eq!(too_tight.faster_variant, None);
        assert_eq!(too_tight.rows[0].reason, "command_quantity_outside_bound");
        assert_eq!(report.proposed_denominator, 4);
        assert_eq!(report.generation_denominator, 3);
        assert_eq!(report.evaluation_denominator, 5);
        let measured = report.meta.worker_observation;
        assert_eq!(measured.total.calls.0, 8);
        assert_eq!(measured.completed.0, 7);
        assert_eq!(measured.failed.0, 1);
        assert_eq!(
            measured.timeout.0 + measured.cancelled.0 + measured.runner_errors.0,
            0
        );
        assert_eq!(measured.children_started.0, 8);
        assert_eq!(measured.child_profiles_received.0, 8);
        assert_eq!(measured.child.task_decode.calls.0, 8);
        assert_eq!(measured.child.task_execute.calls.0, 8);
        assert_eq!(measured.child.task_execute.failed.0, 1);
        assert_eq!(measured.child.native_compose.calls.0, 2);
        assert_eq!(measured.child.final_audit.calls.0, 7);
        assert_eq!(measured.child.commanded_flow.calls.0, 7);
        assert_eq!(measured.child.direct_simulation.calls.0, 5);
        assert_eq!(measured.child.emitted_simulation.calls.0, 5);
        assert_eq!(measured.child.emitted_audit_returns.reused.0, 5);
        assert_eq!(measured.child.emitted_audit_returns.cold.0, 0);
        assert_eq!(measured.child.emitted_audit_returns.saturated.0, 0);
        assert_eq!(measured.child.layer_projection.calls.0, 5);
        // Inclusive clocks enclose these calls; no speed/relative-cost threshold.
        assert!(
            measured.child.task_execute.elapsed_ns.0
                >= measured.child.direct_simulation.elapsed_ns.0
        );
        assert!(
            measured.child.task_execute.elapsed_ns.0
                >= measured.child.emitted_simulation.elapsed_ns.0
        );
        // Compact, bounded actual observation retained in root's existing
        // --nocapture log, even when this test's temporary full report is removed.
        let phase_summary = json!({
            "schema":"3dp/native-phase-observation/1",
            "package_sha256":report.baseline.package_sha256,
            "target_sha256":frozen.plan().target_sha256(),
            "request_sha256":frozen.request_sha256(),
            "manufacturing_candidate_sha256":frozen.candidate_sha256(),
            "baseline_gcode_sha256":report.baseline.audit.gcode_sha256,
            "search_sha256":report.search_sha256,
            "inputs_sha256":report.baseline.inputs.sha256(),
            "worker_sha256":request.worker.sha256,
            "proposed":report.proposed_denominator,
            "generated":report.generation_denominator,
            "evaluated":report.evaluation_denominator,
            "confirmed_feasible":report.candidates.iter().filter(|c| c.confirmed_feasible).count(),
            "meta":report.meta,
        });
        let phase_summary = serde_json::to_string(&phase_summary).unwrap();
        assert!(phase_summary.len() <= 8192);
        eprintln!("FS11_PHASE_OBSERVATION {phase_summary}");
        assert_eq!(report.trials[0].candidate, 0);
        assert_eq!(report.trials[0].tier, optimization::Tier::Confirm);
        assert_eq!(
            report.candidates[3].rejection.as_ref().unwrap().code,
            "native_process_bound"
        );
        for candidate in &report.candidates[1..3] {
            let product = candidate
                .product
                .as_ref()
                .expect("Real complete native variant required");
            assert_eq!(product["target_sha256"], frozen.plan().target_sha256());
            assert_eq!(
                product["manufacturing_candidate_sha256"],
                frozen.candidate_sha256()
            );
            assert_eq!(
                product["product"]["audit"]["nominal_geometry_verified"],
                true
            );
            assert!(
                product["product"]["audit"]["deposited_command_mm3"]
                    .as_f64()
                    .unwrap()
                    > 0.
            );
            assert!(
                candidate
                    .stages
                    .iter()
                    .any(|s| s.name == "lowered-output.json")
            );
            assert_ne!(
                product["product"]["output"]["gcode"],
                report.baseline.output.gcode
            );
            let audit: l::AuditReport =
                serde_json::from_value(product["product"]["audit"].clone()).unwrap();
            let original_gates: Vec<n::Gate> =
                serde_json::from_value(product["product"]["gates"].clone()).unwrap();
            let gates = native::candidate_gates(&original_gates, &audit);
            assert!(
                !gates
                    .iter()
                    .any(|g| g.name.contains("comparative_bounds_unverified"))
            );
            assert!(
                original_gates
                    .iter()
                    .any(|g| g.code == "comparative_bounds_unverified")
            );
            assert!(
                report
                    .trials
                    .iter()
                    .any(|t| t.candidate == candidate.ordinal
                        && t.tier == optimization::Tier::Confirm)
            );
        }
        let conformance_options = SimOptions {
            model: None,
            model_value: Some(model.clone()),
            context: scope.clone(),
            ..opts.clone()
        };
        let conformance_input = DirectOptions::default();
        assert_audited_emitted_conformance(
            &report.baseline.execution,
            &report.baseline.output,
            &conformance_options,
            &conformance_input,
        );
        assert_audited_emitted_boundaries(
            &report.baseline.execution,
            &report.baseline.output,
            &conformance_input,
            &temp.0.join("cad/spacer.stl"),
            &temp.0.join("reference.gcode"),
        );
        use optimization::flow;
        assert_eq!(
            report.objectives,
            native_search::OBJECTIVES
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        let mut command_flows = Vec::new();
        let mut flow_metrics = Vec::new();
        for candidate in &report.candidates[1..3] {
            let product = candidate.product.as_ref().unwrap();
            let execution: l::ExecutionPlan =
                serde_json::from_value(product["product"]["execution"].clone()).unwrap();
            let output: l::LoweredOutput =
                serde_json::from_value(product["product"]["output"].clone()).unwrap();
            let cached: flow::CommandedFlow =
                serde_json::from_value(product["command_accounting"].clone()).unwrap();
            assert_audited_emitted_conformance(
                &execution,
                &output,
                &conformance_options,
                &conformance_input,
            );
            // Repeat the real complete audit and independent whole-byte import;
            // cached numbers do not get to authorize their own consistency.
            let actual =
                flow::account(&execution, &output, &report.baseline.policy.limits).unwrap();
            assert_eq!(actual, cached);
            assert_eq!(actual.target_sha256, frozen.plan().target_sha256());
            assert_eq!(
                actual.gcode_sha256,
                evidence::digest_bytes(output.gcode.as_bytes())
            );
            assert_eq!(actual.execution_sha256, execution.sha256);
            assert_eq!(
                actual.rows.len() + actual.excluded_non_deposition_commands,
                execution.events.len()
            );
            assert!(!actual.rows.is_empty());
            for row in &actual.rows {
                assert_eq!(row.origin.phase, l::Phase::Deposition);
                assert_eq!(row.event_id, execution.events[row.event_index].id);
                // Independent direct parse of actual emitted G1 E/F/XYZ. FS03
                // emits relative E and a feed for every depositing command.
                let line = output.gcode.lines().nth(row.source_line - 1).unwrap();
                let numeric = |letter: char| {
                    line.split_whitespace()
                        .find_map(|word| {
                            word.strip_prefix(letter)
                                .and_then(|v| v.parse::<f64>().ok())
                        })
                        .unwrap()
                };
                let area =
                    std::f64::consts::PI * (execution.machine.filament_diameter_mm() / 2.).powi(2);
                let span = &execution.events[row.event_index].spans[0];
                let length = [numeric('X'), numeric('Y'), numeric('Z')]
                    .iter()
                    .zip(span.start.0)
                    .map(|(end, start)| (end - start).powi(2))
                    .sum::<f64>()
                    .sqrt();
                let explicit = numeric('E') * area * (numeric('F') / 60.) / length;
                assert!((explicit - row.emitted.flow_mm3_s).abs() <= 0.0001);
            }
            let (metric, agreement) = flow::assess(&actual, &report.baseline.inputs).unwrap();
            assert_eq!(agreement.state, optimization::GateState::Pass);
            assert!(agreement.detail.contains("failed_count=0;"));
            assert!(
                agreement
                    .detail
                    .contains(&format!("checked_count={};", actual.rows.len()))
            );
            assert_eq!(metric.unit, "mm3/s");
            assert_eq!(metric.basis, flow::BASIS);
            assert_eq!(metric.evidence, optimization::MetricEvidence::CommandModel);
            assert!(metric.eligible);
            let mut unbound = actual.clone();
            unbound.target_sha256 = "0".repeat(64);
            assert_eq!(
                flow::assess(&unbound, &report.baseline.inputs)
                    .unwrap_err()
                    .code,
                "native_flow_binding"
            );
            let mut malformed = actual.clone();
            malformed.rows[0].source_line = 0;
            assert_eq!(
                flow::assess(&malformed, &report.baseline.inputs)
                    .unwrap_err()
                    .code,
                "native_flow_binding"
            );
            let unknown_inputs = optimization::FrozenInputs::from_native(
                &frozen,
                model.clone(),
                json!({}),
                Some(sha.into()),
            )
            .unwrap();
            let (missing_metric, missing_gate) = flow::assess(&actual, &unknown_inputs).unwrap();
            assert_eq!(missing_gate.state, optimization::GateState::Unknown);
            assert!(!missing_metric.eligible);
            let strict_inputs = optimization::FrozenInputs::from_native(
                &frozen,
                model.clone(),
                json!({"native_prediction_agreement":[
                    {"pointer":flow::AGREEMENT_POINTER,"absolute":0.,"relative":0.}
                ]}),
                Some(sha.into()),
            )
            .unwrap();
            assert!(
                actual
                    .rows
                    .iter()
                    .any(|r| r.direct.flow_mm3_s != r.emitted.flow_mm3_s),
                "Real serialized E/XYZ must exercise independent numeric disagreement"
            );
            let (strict_metric, strict_gate) = flow::assess(&actual, &strict_inputs).unwrap();
            assert_eq!(strict_gate.state, optimization::GateState::Fail);
            assert!(!strict_metric.eligible);
            let failed_rows: Vec<_> = actual
                .rows
                .iter()
                .filter(|r| r.direct.flow_mm3_s != r.emitted.flow_mm3_s)
                .collect();
            assert!(
                failed_rows.len() > 8,
                "Actual quantized commands must exercise sample truncation"
            );
            assert!(
                strict_gate
                    .detail
                    .contains(&format!("failed_count={};", failed_rows.len()))
            );
            assert_eq!(strict_gate.detail.matches("event ").count(), 8);
            let samples: Vec<_> = failed_rows
                .iter()
                .take(8)
                .map(|r| format!("event {} line {}", r.event_index, r.source_line))
                .collect();
            assert!(
                strict_gate
                    .detail
                    .contains(&format!("failed_samples={samples:?}"))
            );
            assert!(strict_gate.detail.contains(&format!(
                "peak_failed={};",
                actual.direct.peak_mm3_s != actual.emitted.peak_mm3_s
            )));
            let invalid_inputs = optimization::FrozenInputs::from_native(
                &frozen,
                model.clone(),
                json!({"native_prediction_agreement":[
                    {"pointer":flow::AGREEMENT_POINTER,"absolute":-1.,"relative":0.}
                ]}),
                Some(sha.into()),
            )
            .unwrap();
            assert_eq!(
                flow::assess(&actual, &invalid_inputs).unwrap_err().code,
                "invalid_prediction_tolerance"
            );
            let mut changed = output.clone();
            let mut lines: Vec<String> = changed.gcode.lines().map(str::to_owned).collect();
            let index = actual.rows[0].source_line - 1;
            lines[index] = lines[index]
                .split_whitespace()
                .map(|w| if w.starts_with('F') { "F1" } else { w })
                .collect::<Vec<_>>()
                .join(" ");
            changed.gcode = lines.join("\n") + "\n";
            changed.sidecar.gcode_sha256 = evidence::digest_bytes(changed.gcode.as_bytes());
            changed.sidecar.sha256 = changed.sidecar.content_hash().unwrap();
            assert!(
                flow::account(&execution, &changed, &report.baseline.policy.limits).is_err(),
                "Rehashed final feed tampering is not authority"
            );
            let mut changed_execution = execution.clone();
            changed_execution.origins[actual.rows[0].event_index].phase = l::Phase::Travel;
            changed_execution.sha256 = changed_execution.content_hash().unwrap();
            assert!(
                flow::account(&changed_execution, &output, &report.baseline.policy.limits).is_err(),
                "A rehashed changed origin cannot exclude a real deposition command"
            );
            command_flows.push(actual);
            flow_metrics.push(metric);
        }
        let slow = &command_flows[0];
        let fast = &command_flows[1];
        assert_eq!(slow.direct.volume_mm3, fast.direct.volume_mm3);
        assert_eq!(slow.emitted.volume_mm3, fast.emitted.volume_mm3);
        assert_eq!(slow.target_sha256, fast.target_sha256);
        assert_eq!(
            slow.rows.iter().map(|r| &r.origin).collect::<Vec<_>>(),
            fast.rows.iter().map(|r| &r.origin).collect::<Vec<_>>()
        );
        assert!(fast.emitted.nominal_feed_time_s < slow.emitted.nominal_feed_time_s);
        assert!(flow_metrics[1].interval.unwrap().lower > flow_metrics[0].interval.unwrap().upper);
        // Genuine command tradeoff only; unknown Q2/native gates still prevent
        // promotion and no model score silently replaces an actual failed trial.
        assert!(report.candidates.iter().all(|c| !c.confirmed_feasible));
        let mut tight = request.bounds.clone();
        tight.max_commanded_flow_mm3_s = slow.emitted.peak_mm3_s / 2.;
        let mut limited_budget =
            threedp_rs::planar::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
        let rejection = native::generate(
            &frozen,
            &report.baseline.policy,
            &report.baseline.execution.machine,
            &native::NativeProcessChoice {
                deposition_feed_mm_s: 20.,
                acceleration_mm_s2: 500.,
            },
            &tight,
            &mut limited_budget,
            |_, _| Ok(()),
        )
        .err()
        .expect("Actual final flow over original process cap must refuse");
        assert_eq!(rejection.code, "native_command_flow_bound");
        assert!(rejection.message.contains(flow::CAP_SCOPE));
        // Runtime simulation may fail on currently unresolved macro/volume input;
        // that actual disposition remains in every trial, never replaced by a score.
        for trial in &report.trials {
            if let optimization::EvaluationOutcome::Complete { result } = &trial.outcome {
                assert_eq!(result.inputs_sha256, report.baseline.inputs.sha256());
                assert!(result.evidence.get("direct_simulation").is_some());
                assert!(result.evidence.get("simulation").is_some());
                assert!(result.soft.iter().any(|m| m.name == flow::METRIC));
                assert_eq!(
                    result.evidence["direct_simulation"].pointer(flow::AGREEMENT_POINTER),
                    Some(&result.evidence["command_accounting"]["direct"]["peak_mm3_s"])
                );
                assert_eq!(
                    result.evidence["simulation"].pointer(flow::AGREEMENT_POINTER),
                    Some(&result.evidence["command_accounting"]["emitted"]["peak_mm3_s"])
                );
                assert!(
                    result
                        .hard
                        .iter()
                        .any(|g| g.name == "native_command_flow_agreement")
                );
                assert!(
                    result
                        .hard
                        .iter()
                        .any(|g| g.name == "native_command_flow_bound")
                );
                let cap = result
                    .hard
                    .iter()
                    .find(|g| g.name == "native_command_flow_bound")
                    .unwrap();
                assert!(cap.detail.contains(flow::CAP_SCOPE));
                assert!(!result.feasible());
            }
        }
        let bytes = serde_json::to_vec(&report).unwrap().len();
        assert_eq!(report.retention.result_serialized_bytes, bytes);
        // Replacing only observations cannot change byte admission. Frozen
        // source, search, products, gates and objective inputs remain untouched.
        report.meta.worker_observation = Default::default();
        assert_eq!(serde_json::to_vec(&report).unwrap().len(), bytes);
        report.meta.worker_observation = measured;
        assert!(
            bytes + report.retention.reserved_staging_bytes <= request.budget.max_retained_bytes
        );
        assert!(
            !report.selection_eligible
                && !report.dispatch_authorized
                && !report.physical_superiority_claimed
        );
        assert!(report.tradeoffs.contains(&0));
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn bounded_real_native_worker_cancels_after_spawn_and_honors_admission_deadline() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        use std::time::{Duration, Instant};
        use threedp_rs::optimization::{
            native::NativeProcessChoice,
            worker::{self, Reply, Runtime, Task},
        };
        let (temp, frozen) = source();
        let runtime = Runtime::bind(
            PathBuf::from(env!("CARGO_BIN_EXE_fslicer-worker")),
            temp.0.clone(),
        )
        .unwrap();
        let machine = machine();
        let policy = policy();
        let bounds = super::policy();
        let choice = NativeProcessChoice {
            deposition_feed_mm_s: 20.,
            acceleration_mm_s2: 500.,
        };
        let mut resources = frozen.request().declaration().resources.clone();
        resources.memory_bytes = 256 * 1024 * 1024;
        let task = Task::Generate {
            frozen: &frozen,
            policy: &policy,
            machine: &machine,
            choice: &choice,
            bounds: &bounds,
            resources: &resources,
        };
        let mut rejected = optimization::timing::WorkerObservation::default();
        let refused = worker::run_observed(
            &runtime,
            &task,
            512 * 1024 * 1024,
            1024,
            Instant::now() + Duration::from_secs(5),
            &AtomicBool::new(false),
            None,
            &mut rejected,
        )
        .unwrap_err();
        assert_eq!(refused.code, "retention_budget");
        assert_eq!(rejected.total.calls.0, 1);
        assert_eq!(rejected.runner_errors.0, 1);
        assert_eq!(rejected.children_started.0, 0);
        assert_eq!(rejected.child_profiles_received.0, 0);
        assert!(!fs::read_dir(&temp.0).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("fs10-")
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        let s = started.clone();
        let watcher = std::thread::spawn(move || {
            let stop = Instant::now() + Duration::from_secs(5);
            while !s.load(Ordering::Acquire) && Instant::now() < stop {
                std::thread::yield_now();
            }
            c.store(true, Ordering::Release);
        });
        let began = Instant::now();
        let mut measured = optimization::timing::WorkerObservation::default();
        let reply = worker::run_observed(
            &runtime,
            &task,
            512 * 1024 * 1024,
            32 * 1024 * 1024,
            began + Duration::from_secs(5),
            &cancel,
            Some(&started),
            &mut measured,
        )
        .unwrap();
        watcher.join().unwrap();
        assert!(
            started.load(Ordering::Acquire),
            "Must exercise a real spawned native worker"
        );
        assert!(matches!(reply, Reply::Cancelled), "{reply:?}");
        assert_eq!(measured.total.calls.0, 1);
        assert_eq!(measured.children_started.0, 1);
        assert_eq!(measured.cancelled.0, 1);
        assert_eq!(measured.child_profiles_received.0, 0);
        assert_eq!(measured.child, optimization::timing::ChildPhases::default());
        assert!(began.elapsed() < Duration::from_secs(5));
        assert!(
            !fs::read_dir(&temp.0).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("fs10-")),
            "Child/temp scope must be reaped and removed"
        );
        assert!(matches!(
            worker::run_observed(
                &runtime,
                &task,
                512 * 1024 * 1024,
                32 * 1024 * 1024,
                Instant::now(),
                &AtomicBool::new(false),
                None,
                &mut measured,
            )
            .unwrap(),
            Reply::Timeout
        ));
        assert_eq!(measured.total.calls.0, 2);
        assert_eq!(measured.timeout.0, 1);
        assert_eq!(measured.children_started.0, 1); // Admission expiry did not spawn.
        assert_eq!(measured.child_profiles_received.0, 0);
        let limited = worker::run_observed(
            &runtime,
            &task,
            16 * 1024 * 1024,
            32 * 1024 * 1024,
            Instant::now() + Duration::from_secs(5),
            &AtomicBool::new(false),
            None,
            &mut measured,
        )
        .unwrap();
        assert!(
            matches!(limited, Reply::Failed { .. }),
            "Address-space-limited real worker must retain a failed disposition"
        );
        assert_eq!(measured.total.calls.0, 3);
        assert_eq!(measured.failed.0, 1);
        assert_eq!(measured.children_started.0, 2);
        // Resource rejection may return an envelope, or the OS may kill the
        // worker before one is complete. Never fabricate a profile for the latter.
        assert!(measured.child_profiles_received.0 <= 1);
        if measured.child_profiles_received.0 == 0 {
            assert_eq!(measured.child, optimization::timing::ChildPhases::default());
        } else {
            assert_eq!(
                measured.child.task_decode.failed.0 + measured.child.task_execute.failed.0,
                1
            );
        }
    }
}

#[test]
fn native_layer_cooling_checks_actual_policy_partition_and_frozen_tolerance() {
    use optimization::native::layer_prediction_gate;
    use threedp_rs::native_schedule::LayerTiming;
    let inputs = FrozenInputs::new(
        b"original",
        json!({}),
        json!({"native_prediction_agreement":[
        {"pointer":"/timing/layers/0/total_time_s","absolute":0.01,"relative":0.},
        {"pointer":"/timing/layers/1/total_time_s","absolute":0.01,"relative":0.}]}),
        None,
    )
    .unwrap();
    let rows = vec![
        LayerTiming {
            top_z_mm: 0.2,
            minimum_time_required: true,
            nominal_motion_s: 11.,
            modeled_lower_bound_s: 9.9,
            wait_s: 0.,
        },
        LayerTiming {
            top_z_mm: 0.4,
            minimum_time_required: false,
            nominal_motion_s: 0.1,
            modeled_lower_bound_s: 0.09,
            wait_s: 0.,
        },
    ];
    let report = |rows: &[LayerTiming], minimum: f64| {
        json!({"timing":{
            "layer_projection":{"complete":true,"partition_complete":true},
            "layers":rows.iter().enumerate().map(|(i,l)| json!({"layer":i+1,"top_z_mm":l.top_z_mm,
                "minimum_time_required":l.minimum_time_required,"minimum_layer_time_s":minimum,
                "scheduled_motion_s":l.nominal_motion_s,"scheduled_wait_s":l.wait_s,
                "total_time_s":l.nominal_motion_s+l.wait_s,"modeled_lower_bound_s":l.modeled_lower_bound_s+l.wait_s,
                "source_events":[[format!("actual-source-{i}"),format!("source-hash-{i}")]]})).collect::<Vec<_>>()
        }})
    };
    let direct = report(&rows, 9.);
    // Final-layer exception follows the verified row flag; final timing remains compared.
    assert_eq!(
        layer_prediction_gate(&direct, &direct, &inputs, &rows, 9.)
            .unwrap()
            .state,
        GateState::Pass
    );
    let mut emitted = direct.clone();
    emitted["timing"]["layers"][0]["total_time_s"] = json!(0.1);
    emitted["timing"]["layers"][1]["total_time_s"] = json!(11.);
    assert_eq!(
        layer_prediction_gate(&direct, &emitted, &inputs, &rows, 9.)
            .unwrap()
            .state,
        GateState::Fail
    );
    let short = report(&rows, 10.);
    assert_eq!(
        layer_prediction_gate(&short, &short, &inputs, &rows, 10.)
            .unwrap()
            .state,
        GateState::Fail
    );
    let mut missing = direct.clone();
    missing["timing"]["layers"].as_array_mut().unwrap().pop();
    assert_eq!(
        layer_prediction_gate(&direct, &missing, &inputs, &rows, 9.)
            .unwrap()
            .state,
        GateState::Unknown
    );
    assert_eq!(
        layer_prediction_gate(&direct, &direct, &frozen(), &rows, 9.)
            .unwrap()
            .state,
        GateState::Unknown
    );
    let mut mislayered = direct.clone();
    mislayered["timing"]["layer_projection"]["partition_complete"] = json!(false);
    mislayered["timing"]["layer_projection"]["issues"] =
        json!([{"code":"layer_origin_out_of_range","prepared_line":17,"layer":99}]);
    assert_eq!(
        layer_prediction_gate(&mislayered, &mislayered, &inputs, &rows, 9.)
            .unwrap()
            .state,
        GateState::Unknown
    );
    let mut forged = direct.clone();
    forged["timing"]["layers"][0]["layer"] = json!(99);
    assert_eq!(
        layer_prediction_gate(&direct, &forged, &inputs, &rows, 9.)
            .unwrap()
            .state,
        GateState::Unknown
    );
    let mut cooled = rows.clone();
    cooled[0].nominal_motion_s = 1.;
    cooled[0].modeled_lower_bound_s = 0.9;
    cooled[0].wait_s = 9.;
    let exact_dwell = report(&cooled, 9.5);
    assert_eq!(
        layer_prediction_gate(&exact_dwell, &exact_dwell, &inputs, &cooled, 9.5)
            .unwrap()
            .state,
        GateState::Pass,
        "The actual projector's exact dwell is not multiplied by motion uncertainty again"
    );
    let mut changed_policy = exact_dwell.clone();
    changed_policy["timing"]["layers"][0]["minimum_time_required"] = json!(false);
    assert_eq!(
        layer_prediction_gate(&exact_dwell, &changed_policy, &inputs, &cooled, 9.5)
            .unwrap()
            .state,
        GateState::Unknown
    );
}

#[test]
fn companion_entrypoint_returns_contract_without_waiting_on_stdin_for_argv() {
    use std::process::{Command, Stdio};
    let exe = env!("CARGO_BIN_EXE_fslicer-worker");
    for (args, exit, error) in [
        (vec!["--help"], 0, None),
        (vec!["--json", "--help"], 0, None),
        (vec![], 2, Some("missing_input")),
        (vec!["--wrong-flag"], 2, Some("invalid_arguments")),
    ] {
        // Leave the stdin pipe OPEN: these branches must not read or wait on it.
        let mut child = Command::new(exe)
            .args(&args)
            .env("SOURCE_DATE_EPOCH", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if child.try_wait().unwrap().is_none() {
            child.kill().unwrap();
            panic!("Worker argv waited on stdin: {args:?}");
        }
        drop(input);
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(exit));
        assert!(output.stderr.is_empty());
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["schema"], "3dp/1");
        assert_eq!(value["contract_version"], "1.1");
        assert_eq!(value["ok"], exit == 0);
        assert_eq!(value["meta"]["utc"], "1970-01-01T00:00:00Z");
        assert_eq!(value["meta"]["deterministic"], true);
        assert!(value.get("errors").is_none());
        if let Some(code) = error {
            assert_eq!(value["error"]["code"], code);
            assert!(!value["recovery"].as_array().unwrap().is_empty());
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new(exe);
        command
            .arg("--stdin-json")
            .env("SOURCE_DATE_EPOCH", "0")
            .stdin(Stdio::null());
        unsafe {
            command.pre_exec(|| {
                let limit = libc::rlimit {
                    rlim_cur: 512 * 1024 * 1024,
                    rlim_max: 512 * 1024 * 1024,
                };
                if libc::setrlimit(libc::RLIMIT_AS, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["error"]["code"], "invalid_worker_input");
        assert_eq!(value["meta"]["utc"], "1970-01-01T00:00:00Z");
        assert_eq!(value["meta"]["deterministic"], false);
        let phases: optimization::timing::ChildPhases =
            serde_json::from_value(value["meta"]["native_phase_timing"].clone()).unwrap();
        assert_eq!(phases.task_decode.calls.0, 1);
        assert_eq!(phases.task_decode.failed.0, 1);
        assert_eq!(phases.task_execute.calls.0, 0);
        assert!(!value["recovery"].as_array().unwrap().is_empty());
        assert!(output.stderr.is_empty());
    }
}
