//! Whole original analytic and retained bridge geometry, actual scheduler and
//! emitted bytes. Controlled head/software proof; no physical bridge claim.
use std::{collections::BTreeMap, fs, path::PathBuf};
use threedp_rs::{
    deposition as d, evidence, fill, lowering as l, manufacturing as m, native_foundation as f,
    native_schedule as n, planar as p,
};
#[path = "fixtures/fslicer_bridge.rs"]
mod fixture;
use fixture::*;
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
        source: "Controlled software envelope, not measured Q2 geometry".into(),
    }
}
fn profile(machine_hash: &str) -> n::ScheduleProfile {
    n::ScheduleProfile {
        operating_policy: None,
        bridge_process: None,
        startup_occupancy: None,
        designed_tip_contact_max_z_mm: 0.,
        nozzle_tip_contact_component: Some("nozzle".into()),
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
        initial_position: d::PointMm([158., 2.5, 1.]),
        cooling_park: d::PointMm([150., 90., 15.]),
        lift_heights_mm: vec![1., 5., 12.],
        avoidance_xy_mm: vec![[90., 90.]],
        protected_surfaces: vec![],
        travel_crossing_cost_s: 0.01,
        max_attempts: 1,
    }
}

fn whole(
    retained: bool,
) -> (
    Case,
    d::DepositionPlan,
    f::FoundationReport,
    fill::BridgeResult,
) {
    let c = fixture(if retained { 12. } else { 8. }, retained);
    let (before, proof, sections) = previous(&c, false, false);
    let generated = generate(&c, &before, &proof);
    assert!(!generated.paths.is_empty());
    assert!(generated.attempts[0].unsupported.is_empty());
    let intent = whole_intent(&c, &before, &sections, &generated);
    assert_eq!(sections.slabs.len(), if retained { 50 } else { 4 });
    let q = p::Quantizer::new(&policy().accuracy).unwrap();
    for slab in &sections.slabs {
        assert!(
            intent
                .paths
                .values()
                .any(|p| p.stratum.top_z_mm == q.mm(slab.top)),
            "missing slab {}",
            slab.index
        );
    }
    let recipe = fill::BridgeFoundation::new(
        &before,
        &proof,
        &generated,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    let ids = intent.paths.keys().cloned().collect::<Vec<_>>();
    let report = f::classify_with_bridges(
        &intent,
        &ids,
        &policy().accuracy,
        &[recipe],
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(
        report
            .model_roots
            .iter()
            .all(|r| !matches!(r.root, f::ModelRoot::Unsupported { .. }))
    );
    (c, intent, report, generated)
}

fn two_disjoint_corridors() -> (
    Case,
    d::DepositionPlan,
    f::FoundationReport,
    [fill::BridgeResult; 2],
) {
    let result = two_corridors(103.15);
    assert!(
        result.3[0]
            .coverage
            .boolean(
                &result.3[1].coverage,
                p::BooleanOp::Intersection,
                &policy().accuracy,
                &mut budget(),
            )
            .unwrap()
            .polygons
            .regions
            .is_empty()
    );
    result
}
fn two_corridors(
    second_start_y_mm: f64,
) -> (
    Case,
    d::DepositionPlan,
    f::FoundationReport,
    [fill::BridgeResult; 2],
) {
    let c = fixture(8., false);
    let (before, proof, sections) = previous(&c, false, false);
    let limits = d::Limits::default();
    let targets = [
        polygon([103., 100.], [113., 102.85]),
        polygon([103., second_start_y_mm], [113., 106.]),
    ];
    let generated = targets.map(|target| {
        let result = fill::generate_bridges(
            &before,
            &proof,
            "model",
            c.bridge_layer,
            &target,
            &policy(),
            &limits,
            &mut budget(),
        )
        .unwrap();
        assert!(!result.paths.is_empty());
        assert!(result.excess.regions.is_empty());
        result
    });
    let base = whole_intent(&c, &before, &sections, &generated[0]);
    let mut paths = base.paths.clone();
    for path in generated[1]
        .paths
        .iter()
        .chain(&generated[1].junction_paths)
    {
        assert!(paths.insert(path.id.clone(), path.clone()).is_none());
    }
    let mut dependencies = base.dependencies.clone();
    for edge in &generated[1].dependencies {
        if !dependencies.contains(edge) {
            dependencies.push(edge.clone());
        }
    }
    let intent = d::DepositionPlan::new(&c.frozen, paths, dependencies, &limits).unwrap();
    let recipes = generated
        .iter()
        .map(|bridge| {
            fill::BridgeFoundation::new(&before, &proof, bridge, &limits, &mut budget()).unwrap()
        })
        .collect::<Vec<_>>();
    let ids = intent.paths.keys().cloned().collect::<Vec<_>>();
    let report = f::classify_with_bridges(
        &intent,
        &ids,
        &policy().accuracy,
        &recipes,
        &limits,
        &mut budget(),
    )
    .unwrap();
    (c, intent, report, generated)
}
fn execute(
    intent: &d::DepositionPlan,
    foundation: &f::FoundationReport,
) -> (l::ExecutionPlan, l::LoweredOutput) {
    let limits = d::Limits::default();
    let machine = machine();
    let bridge =
        l::resolve_bridge_process(intent, foundation, &machine, &limits, &mut budget()).unwrap();
    let options = l::ProcessOptions {
        bridge_process: Some(bridge),
        ..Default::default()
    };
    let (mut options, profile) = l::resolve_schedule_process(
        intent,
        foundation,
        &[],
        &[],
        &machine,
        &options,
        &profile(
            &intent
                .manufacturing
                .single()
                .unwrap()
                .request()
                .declaration()
                .machine
                .profile
                .sha256,
        ),
        &limits,
    )
    .unwrap();
    for (id, path) in &intent.paths {
        assert_eq!(
            profile.motion.path_feed_overrides_mm_s[id],
            if path.role == d::ExtrusionRole::Bridge {
                50.
            } else {
                30.
            }
        );
    }
    let outcome = n::schedule(intent, foundation, &profile, &limits, &mut budget()).unwrap();
    let schedule = outcome
        .best
        .unwrap_or_else(|| panic!("Whole bridge scheduling failed: {:?}", outcome.diagnostics));
    assert_eq!(schedule.schedule.events.len(), intent.paths.len());
    for edge in &foundation.dependencies {
        let a = schedule
            .schedule
            .events
            .iter()
            .position(|e| e.id == edge.before)
            .unwrap();
        let z = schedule
            .schedule
            .events
            .iter()
            .position(|e| e.id == edge.after)
            .unwrap();
        assert!(a < z);
    }
    options.native_schedule = Some(Box::new(schedule.clone()));
    let execution = l::prepare(&schedule.schedule, &machine, &options, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    (execution, output)
}
fn positive(retained: bool) {
    let (c, intent, foundation, generated) = whole(retained);
    let frozen = serde_json::to_vec(&intent).unwrap();
    // These exact original fixture rows actually exhibit the reviewed one-ULP
    // issue; don't erase that input by pre-quantizing or changing a fixture.
    let q = p::Quantizer::new(&policy().accuracy).unwrap();
    let mut differences = 0;
    for p in intent.paths.values() {
        for point in &p.points {
            for v in point.0 {
                let canonical = q.mm(q.tick(v).unwrap());
                let parsed = format!("{v:.6}").parse::<f64>().unwrap();
                assert_eq!(parsed, canonical);
                assert!(
                    (v - canonical).abs()
                        <= 4. * f64::EPSILON * v.abs().max(canonical.abs()).max(1.)
                );
                differences += usize::from(v != parsed);
            }
        }
    }
    assert!(
        differences > 0,
        "original whole-intent arithmetic must exercise representation identity"
    );
    assert_eq!(
        intent.manufacturing.resources().memory_bytes,
        512 * 1024 * 1024,
        "the original bridge fixture allowance must remain unchanged"
    );
    assert_eq!(
        intent.manufacturing.resources(),
        &resources(),
        "all original bridge fixture limits must remain unchanged"
    );
    assert_eq!(
        intent.manufacturing.resources(),
        &c.frozen.request().declaration().resources,
        "native generation must preserve the exact frozen source limits"
    );
    // Preserve the actual complete inputs if scheduling/prepare fails. Case's
    // existing panic retention keeps these alongside the unchanged source files.
    fs::write(c.dir.join("bridge-intent.json"), &frozen).unwrap();
    fs::write(
        c.dir.join("bridge-foundation.json"),
        serde_json::to_vec(&foundation).unwrap(),
    )
    .unwrap();
    let (execution, output) = execute(&intent, &foundation);
    fs::write(
        c.dir.join("bridge-execution.json"),
        serde_json::to_vec_pretty(&execution).unwrap(),
    )
    .unwrap();
    fs::write(c.dir.join("bridge.gcode"), &output.gcode).unwrap();
    fs::write(
        c.dir.join("bridge-sidecar.json"),
        serde_json::to_vec_pretty(&output.sidecar).unwrap(),
    )
    .unwrap();
    let bytes = fs::read(c.dir.join("bridge.gcode")).unwrap();
    let sidecar: l::Sidecar =
        serde_json::from_slice(&fs::read(c.dir.join("bridge-sidecar.json")).unwrap()).unwrap();
    let audit = l::audit(&execution, &bytes, &sidecar, &d::Limits::default()).unwrap();
    fs::write(
        c.dir.join("bridge-audit.json"),
        serde_json::to_vec_pretty(&audit).unwrap(),
    )
    .unwrap();
    assert!(audit.nominal_geometry_verified);
    assert!(!audit.complete); // machine/physical unknowns remain
    let proof = &audit.native_process["emitted_bridge_foundation"];
    assert_eq!(proof["state"], "explicit_circular_candidate_reproved");
    assert!(
        proof["maximum_formatter_representation_displacement_mm"]
            .as_f64()
            .unwrap()
            > 0.
    );
    assert_eq!(
        proof["foundation"]["models"].as_array().unwrap().len(),
        intent.paths.len()
    );
    let binding = execution.options.bridge_process.as_ref().unwrap();
    assert!(!binding.seeds.is_empty());
    if retained {
        assert!(!binding.dependents.is_empty());
        assert_eq!(foundation.bridge_foundations[0].layer_index, 37);
    }
    // The constructor's distinct path collections are the expected kinds;
    // neither the process binding nor its emitted metadata defines the oracle.
    assert!(!generated.paths.is_empty());
    assert!(!generated.junction_paths.is_empty());
    let expected_seeds = generated
        .paths
        .iter()
        .map(|path| {
            (
                path.id.as_str(),
                (path, l::NativeProcessKind::AnchoredBridge),
            )
        })
        .chain(generated.junction_paths.iter().map(|path| {
            (
                path.id.as_str(),
                (path, l::NativeProcessKind::SupportedJunction),
            )
        }))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        expected_seeds.len(),
        generated.paths.len() + generated.junction_paths.len()
    );
    assert_eq!(binding.seeds.len(), expected_seeds.len());
    let mut seen_seeds = BTreeMap::<&str, usize>::new();
    let mut seen_seed_spans = std::collections::BTreeSet::new();
    let mut sum = 0.;
    let mut seed_count = 0;
    let mut dependent_count = 0;
    let lines = String::from_utf8(bytes).unwrap();
    let lines = lines.lines().collect::<Vec<_>>();
    for span in &sidecar.commands {
        if span.origin.phase != l::Phase::Deposition {
            continue;
        }
        let id = span.origin.native_path.as_ref().unwrap();
        let path = &intent.paths[id];
        let index = span.origin.native_span.unwrap();
        let args: BTreeMap<char, f64> = lines[span.line - 1]
            .split_whitespace()
            .skip(1)
            .map(|w| (w.chars().next().unwrap(), w[1..].parse().unwrap()))
            .collect();
        let a = path.points[index].0;
        let z = path.points[index + 1].0;
        let length = (z[0] - a[0]).hypot(z[1] - a[1]);
        let h = path.bead.height_mm;
        let area = if path.role == d::ExtrusionRole::Bridge {
            seed_count += 1;
            let (original, expected_kind) = expected_seeds.get(id.as_str()).unwrap();
            assert_eq!(path, *original);
            assert_eq!(&binding.seeds[id].kind, expected_kind);
            assert_eq!(&span.process.as_ref().unwrap().kind, expected_kind);
            assert!(seen_seed_spans.insert((id.as_str(), index)));
            *seen_seeds.entry(id.as_str()).or_default() += 1;
            assert_eq!(args[&'F'], 3000.);
            std::f64::consts::PI * path.bead.width_mm.powi(2) / 4.
        } else {
            assert_eq!(args[&'F'], 1800.);
            if binding.dependents.contains_key(id) {
                dependent_count += 1;
                assert_eq!(
                    span.process.as_ref().unwrap().kind,
                    l::NativeProcessKind::BridgeDependent
                );
            }
            h * (path.bead.width_mm - h) + std::f64::consts::PI * h * h / 4.
        };
        let commanded = args[&'E'] * std::f64::consts::PI * 1.75_f64.powi(2) / 4.;
        assert!((commanded - length * area * 0.98).abs() < 3e-9);
        sum += commanded;
    }
    assert!(seed_count > 0);
    assert_eq!(seen_seeds.len(), expected_seeds.len());
    for (id, (path, _)) in &expected_seeds {
        assert_eq!(seen_seeds[id], path.points.len() - 1);
    }
    if retained {
        assert!(dependent_count > 0);
    }
    let desired = intent
        .paths
        .values()
        .map(|p| p.desired_volume_mm3)
        .sum::<f64>();
    assert!((audit.desired_mm3 - desired).abs() < 1e-8);
    assert!((sum - desired * 0.98).abs() < 3e-9);
    assert_eq!(serde_json::to_vec(&intent).unwrap(), frozen);
    assert!(audit.simulated_delivered_mm3.is_none());
}
#[test]
fn whole_analytic_bridge_intent_is_scheduled_emitted_and_independently_reproved() {
    positive(false)
}
#[test]
fn whole_retained_fifty_layer_bridge_keeps_descendants_volume_and_actual_bytes() {
    positive(true)
}

#[test]
fn two_disjoint_same_slab_bridge_recipes_bind_each_actual_seed_once() {
    let (_c, intent, report, generated) = two_disjoint_corridors();
    let limits = d::Limits::default();
    let machine = machine();
    let binding =
        l::resolve_bridge_process(&intent, &report, &machine, &limits, &mut budget()).unwrap();
    assert_eq!(report.bridge_foundations.len(), 2);
    assert_eq!(
        report.bridge_foundations[0].layer_index,
        report.bridge_foundations[1].layer_index
    );
    for (index, bridge) in generated.iter().enumerate() {
        for path in bridge.paths.iter().chain(&bridge.junction_paths) {
            let seed = &binding.seeds[&path.id];
            assert_eq!(seed.recipe_index, index);
            assert_eq!(seed.generation_sha256, bridge.sha256);
            assert_eq!(seed.path_sha256, m::canonical_hash(path).unwrap());
        }
    }
    binding
        .verify(&intent, &report, &machine, &limits, &mut budget())
        .unwrap();

    let ids = intent.paths.keys().cloned().collect::<Vec<_>>();
    let reversed = f::classify_with_bridges(
        &intent,
        &ids,
        &policy().accuracy,
        &[
            report.bridge_foundations[1].clone(),
            report.bridge_foundations[0].clone(),
        ],
        &limits,
        &mut budget(),
    )
    .unwrap();
    let reordered =
        l::resolve_bridge_process(&intent, &reversed, &machine, &limits, &mut budget()).unwrap();
    for (index, bridge) in generated.iter().enumerate() {
        for path in bridge.paths.iter().chain(&bridge.junction_paths) {
            assert_eq!(reordered.seeds[&path.id].recipe_index, 1 - index);
            assert_eq!(reordered.seeds[&path.id].generation_sha256, bridge.sha256);
        }
    }

    let duplicate = [
        report.bridge_foundations[0].clone(),
        report.bridge_foundations[1].clone(),
        report.bridge_foundations[0].clone(),
    ];
    assert_eq!(
        f::classify_with_bridges(
            &intent,
            &ids,
            &policy().accuracy,
            &duplicate,
            &limits,
            &mut budget(),
        )
        .unwrap_err()
        .code,
        "bridge_provenance"
    );
    let mut forged = report.bridge_foundations.clone();
    forged[1].generation_sha256 = "a".repeat(64);
    assert_eq!(
        f::classify_with_bridges(
            &intent,
            &ids,
            &policy().accuracy,
            &forged,
            &limits,
            &mut budget(),
        )
        .unwrap_err()
        .code,
        "bridge_provenance"
    );
    let missing = f::classify_with_bridges(
        &intent,
        &ids,
        &policy().accuracy,
        &report.bridge_foundations[..1],
        &limits,
        &mut budget(),
    )
    .unwrap();
    assert!(missing.model_roots.iter().any(|root| {
        root.path_id == generated[1].paths[0].id
            && matches!(&root.root, f::ModelRoot::Unsupported { .. })
    }));
    assert_eq!(
        l::resolve_bridge_process(&intent, &missing, &machine, &limits, &mut budget())
            .unwrap_err()
            .code,
        "bridge_process_scope"
    );
    let mut wrong_index = binding.clone();
    wrong_index
        .seeds
        .get_mut(&generated[1].paths[0].id)
        .unwrap()
        .recipe_index = 0;
    wrong_index.sha256 = wrong_index.content_hash().unwrap();
    assert_eq!(
        wrong_index
            .verify(&intent, &report, &machine, &limits, &mut budget())
            .unwrap_err()
            .code,
        "bridge_process_mismatch"
    );
}

#[test]
fn bridge_process_resolution_verifies_the_foundation_without_source_reads() {
    // I4a: f::verify checks the report's recorded hash and plan binding; it no
    // longer re-runs classification, so neither it nor the bridge process
    // resolution that calls it opens a source document again.
    let (_c, intent, report, _generated) = whole(false);
    let limits = d::Limits::default();
    let mut foundation_budget = budget();
    f::verify(&report, &intent, &limits, &mut foundation_budget).unwrap();
    assert_eq!(foundation_budget.completed_source_document_bytes(), 0);
    let mut process_budget = budget();
    l::resolve_bridge_process(&intent, &report, &machine(), &limits, &mut process_budget).unwrap();
    assert_eq!(process_budget.completed_source_document_bytes(), 0);
}

#[test]
fn two_disjoint_recipes_schedule_emit_and_reopen_both_actual_seed_sets() {
    let (_c, intent, report, generated) = two_disjoint_corridors();
    let (execution, output) = execute(&intent, &report);
    let audit = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &d::Limits::default(),
    )
    .unwrap();
    assert!(audit.nominal_geometry_verified);
    assert!(!audit.complete);
    let proof = &audit.native_process["emitted_bridge_foundation"];
    assert_eq!(proof["state"], "explicit_circular_candidate_reproved");
    let emitted = proof["foundation"]["bridge_recipe_origins"]
        .as_object()
        .unwrap();
    let renamed = proof["seed_id_bijection"].as_object().unwrap();
    let binding = execution.options.bridge_process.as_ref().unwrap();
    let lines = output.gcode.lines().collect::<Vec<_>>();
    for (index, bridge) in generated.iter().enumerate() {
        let actual_generation =
            proof["foundation"]["bridge_foundations"][index]["generation_sha256"]
                .as_str()
                .unwrap();
        assert_eq!(actual_generation.len(), 64);
        for path in bridge.paths.iter().chain(&bridge.junction_paths) {
            let junction = bridge.junction_paths.iter().any(|p| p.id == path.id);
            let (kind, wire_kind) = if junction {
                (
                    l::NativeProcessKind::SupportedJunction,
                    "supported_junction",
                )
            } else {
                (l::NativeProcessKind::AnchoredBridge, "anchored_row")
            };
            let seed = &binding.seeds[&path.id];
            assert_eq!(seed.recipe_index, index);
            assert_eq!(seed.generation_sha256, bridge.sha256);
            assert_eq!(seed.desired_volume_mm3, path.desired_volume_mm3);
            assert_eq!(seed.kind, kind);
            let emitted_id = renamed
                .get(&path.id)
                .and_then(|v| v.as_str())
                .unwrap_or(&path.id);
            assert_eq!(
                emitted[emitted_id]["recipe_index"].as_u64(),
                Some(index as u64)
            );
            assert_eq!(emitted[emitted_id]["seed_kind"], wire_kind);
            let commands = output
                .sidecar
                .commands
                .iter()
                .filter(|span| {
                    span.origin.phase == l::Phase::Deposition
                        && span.origin.native_path.as_deref() == Some(path.id.as_str())
                })
                .collect::<Vec<_>>();
            assert_eq!(commands.len(), path.points.len() - 1);
            let mut commanded_mm3 = 0.;
            for span in commands {
                assert_eq!(span.process.as_ref().unwrap().kind, kind);
                let e_mm = lines[span.line - 1]
                    .split_whitespace()
                    .find_map(|word| word.strip_prefix('E'))
                    .unwrap()
                    .parse::<f64>()
                    .unwrap();
                commanded_mm3 += e_mm * std::f64::consts::PI * 1.75_f64.powi(2) / 4.;
            }
            assert!((commanded_mm3 - path.desired_volume_mm3 * 0.98).abs() < 3e-9);
        }
    }
}

#[test]
fn distinct_replayed_same_slab_recipes_with_overlapping_targets_refuse_process() {
    let (_c, intent, report, generated) = two_corridors(102.2);
    let limits = d::Limits::default();
    assert_eq!(report.bridge_foundations.len(), 2);
    assert_eq!(
        report.bridge_foundations[0].layer_index,
        report.bridge_foundations[1].layer_index
    );
    assert_eq!(
        report.bridge_foundations[0].object_id,
        report.bridge_foundations[1].object_id
    );
    assert_ne!(generated[0].sha256, generated[1].sha256);
    for left in generated[0]
        .paths
        .iter()
        .chain(&generated[0].junction_paths)
    {
        assert!(
            generated[1]
                .paths
                .iter()
                .chain(&generated[1].junction_paths)
                .all(|right| left.id != right.id)
        );
    }
    for pair in [
        [&generated[0].target, &generated[1].target],
        [&generated[0].coverage, &generated[1].coverage],
    ] {
        assert!(
            !pair[0]
                .boolean(
                    pair[1],
                    p::BooleanOp::Intersection,
                    &policy().accuracy,
                    &mut budget(),
                )
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
    }
    f::verify(&report, &intent, &limits, &mut budget()).unwrap();
    assert_eq!(
        l::resolve_bridge_process(&intent, &report, &machine(), &limits, &mut budget())
            .unwrap_err()
            .code,
        "bridge_recipe_overlap"
    );
}

#[test]
fn absent_stale_and_consistently_rehashed_process_never_resolve_pending_geometry() {
    let (_c, intent, foundation, generated) = whole(false);
    let limits = d::Limits::default();
    let machine = machine();
    let base =
        l::resolve_bridge_process(&intent, &foundation, &machine, &limits, &mut budget()).unwrap();
    let p = profile(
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
    assert_eq!(
        n::schedule(&intent, &foundation, &p, &limits, &mut budget())
            .unwrap_err()
            .code,
        "bridge_process_pending"
    );
    assert!(!generated.junction_paths.is_empty());
    for mutation in 0..6 {
        let mut bad = base.clone();
        match mutation {
            0 => bad.seeds.values_mut().next().unwrap().fixed_feed_mm_s = 25.,
            1 => bad.seeds.values_mut().next().unwrap().nominal_area_mm2 *= 0.98,
            2 => {
                bad.seeds.pop_first();
            }
            3 => bad.material.filament_flow_ratio = 1.,
            4 => bad.seeds.values_mut().next().unwrap().generation_sha256 = "a".repeat(64),
            _ => {
                let id = &generated.junction_paths[0].id;
                assert_eq!(bad.seeds[id].kind, l::NativeProcessKind::SupportedJunction);
                bad.seeds.get_mut(id).unwrap().kind = l::NativeProcessKind::AnchoredBridge;
            }
        }
        bad.sha256 = bad.content_hash().unwrap();
        assert_eq!(
            bad.verify(&intent, &foundation, &machine, &limits, &mut budget())
                .unwrap_err()
                .code,
            "bridge_process_mismatch"
        );
    }
    let mut changed = foundation.clone();
    changed.bridge_foundations[0].policy.diameter_mm = 0.2;
    assert!(
        l::resolve_bridge_process(&intent, &changed, &machine, &limits, &mut budget()).is_err()
    );
    let mut no_recipe = foundation.clone();
    no_recipe.bridge_foundations.clear();
    assert!(
        l::resolve_bridge_process(&intent, &no_recipe, &machine, &limits, &mut budget()).is_err()
    );
    let mut cancelled = budget();
    cancelled.cancel();
    let stopped =
        l::resolve_bridge_process(&intent, &foundation, &machine, &limits, &mut cancelled)
            .unwrap_err();
    assert_eq!(stopped.code, "cancelled");
    assert_eq!(stopped.exit_code, 130);
    let mut changed_machine = machine.clone();
    changed_machine.reference_profile_sha256 = "a".repeat(64);
    assert!(
        l::resolve_bridge_process(
            &intent,
            &foundation,
            &changed_machine,
            &limits,
            &mut budget()
        )
        .is_err()
    );
}

#[test]
fn actual_bytes_cannot_change_bridge_e_feed_fan_or_attribution_under_rehashed_sidecar() {
    let (_c, intent, foundation, _generated) = whole(false);
    let (execution, output) = execute(&intent, &foundation);
    let limits = d::Limits::default();
    let bridge = output
        .sidecar
        .commands
        .iter()
        .find(|s| {
            s.process
                .as_ref()
                .is_some_and(|p| p.kind == l::NativeProcessKind::AnchoredBridge)
        })
        .unwrap();
    for mutation in 0..4 {
        let mut bad = output.clone();
        let mut lines = bad.gcode.lines().map(str::to_owned).collect::<Vec<_>>();
        if mutation == 0 {
            lines[bridge.line - 1] = lines[bridge.line - 1]
                .split_whitespace()
                .map(|w| {
                    if w.starts_with('E') {
                        "E0.123456789"
                    } else {
                        w
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
        } else if mutation == 1 {
            lines[bridge.line - 1] = lines[bridge.line - 1].replace("F3000.000000", "F1500.000000");
        } else if mutation == 2 {
            let i = lines[..bridge.line - 1]
                .iter()
                .rposition(|s| s.starts_with("M106 "))
                .unwrap();
            lines[i] = lines[i].replace("S255", "S0");
        } else {
            let i = lines[..bridge.line - 1]
                .iter()
                .rposition(|s| s.starts_with("; FSLICER_META "))
                .unwrap();
            lines[i] = lines[i].replace("anchored_bridge", "ordinary");
        }
        bad.gcode = lines.join("\n") + "\n";
        assert_ne!(bad.gcode, output.gcode);
        bad.sidecar.gcode_sha256 = evidence::digest_bytes(bad.gcode.as_bytes());
        bad.sidecar.sha256 = bad.sidecar.content_hash().unwrap();
        let error = l::audit(&execution, bad.gcode.as_bytes(), &bad.sidecar, &limits).unwrap_err();
        assert_ne!(
            error.code, "stale_hash",
            "mutation must reach independent byte checks"
        );
    }
}

#[test]
fn process_resolution_refuses_conflicting_machine_feed_and_rehashed_missing_anchor_order() {
    let (_c, intent, foundation, _generated) = whole(false);
    let limits = d::Limits::default();
    let machine = machine();
    let binding =
        l::resolve_bridge_process(&intent, &foundation, &machine, &limits, &mut budget()).unwrap();
    let options = l::ProcessOptions {
        bridge_process: Some(binding.clone()),
        ..Default::default()
    };
    let mut profile = profile(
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
    profile.motion.max_axis_feed_mm_s[0] = 40.;
    assert!(
        l::resolve_schedule_process(
            &intent,
            &foundation,
            &[],
            &[],
            &machine,
            &options,
            &profile,
            &limits
        )
        .is_err()
    );
    profile.motion.max_axis_feed_mm_s[0] = 100.;
    profile
        .motion
        .path_feed_overrides_mm_s
        .insert(binding.seeds.keys().next().unwrap().clone(), 25.);
    assert!(
        l::resolve_schedule_process(
            &intent,
            &foundation,
            &[],
            &[],
            &machine,
            &options,
            &profile,
            &limits
        )
        .is_err()
    );
    // A foundation report edited after classification (an anchor-order edge
    // dropped) no longer reproduces its recorded hash and is refused. I4a:
    // a consistently re-hashed edit is not re-derived here any more, because
    // f::verify no longer re-runs classification.
    let mut forged = foundation.clone();
    let seed = binding.seeds.keys().next().unwrap();
    forged.dependencies.retain(|edge| &edge.after != seed);
    assert_ne!(forged.dependencies, foundation.dependencies);
    assert_eq!(
        l::resolve_bridge_process(&intent, &forged, &machine, &limits, &mut budget())
            .unwrap_err()
            .code,
        "foundation_mismatch"
    );
}
