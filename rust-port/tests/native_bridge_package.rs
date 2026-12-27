//! Actual one-wall bridge through publication, relocation and cold source replay.
//! Nominal software evidence only; physical and comparative gates remain open.
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, fill, lowering as l, manufacturing as m, native_foundation as f,
    native_schedule as ns, native_slice as n, planar as p, walls,
};

#[path = "fixtures/fslicer_bridge.rs"]
mod bridge_fixture;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn copy(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &dst.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
        }
    }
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
        source: "Explicit controlled software envelope; no Q2 qualification".into(),
    };
    ns::ScheduleProfile {
        operating_policy: None,
        bridge_process: None,
        startup_occupancy: None,
        designed_tip_contact_max_z_mm: 0.,
        nozzle_tip_contact_component: Some("nozzle".into()),
        envelope: ns::Envelope {
            qualification: ns::Qualification::Controlled {
                description:
                    "Analytical bridge software envelope; physical Q2 clearance unmeasured".into(),
            },
            machine_profile_sha256: evidence::artifact(
                &root().join("../profiles/qidi-q2/machine-q2-0.4.json"),
            )
            .unwrap()
            .sha256,
            components: vec![
                component(
                    "nozzle",
                    ns::ComponentKind::Nozzle,
                    [-0.1, -0.1, 0.],
                    [0.1, 0.1, 0.8],
                ),
                component(
                    "heater",
                    ns::ComponentKind::Heater,
                    [-0.4, -0.4, 1.],
                    [0.4, 0.4, 2.],
                ),
                component(
                    "shroud",
                    ns::ComponentKind::Shroud,
                    [-0.6, -0.6, 2.],
                    [0.6, 0.6, 3.],
                ),
                component(
                    "gantry",
                    ns::ComponentKind::Gantry,
                    [-1., -1., 10.],
                    [1., 1., 11.],
                ),
            ],
            static_obstacles: vec![],
            initial_occupied: vec![],
            nozzle_reach: ns::BoxMm {
                min: [0., 0., 0.],
                max: [270., 270., 270.],
            },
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
            retraction: ns::Retraction {
                minimum_xy_travel_mm: 1.,
                on_layer_change: true,
                length_mm: 0.8,
                retract_feed_mm_s: 30.,
                recover_feed_mm_s: 30.,
            },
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
fn bridge_request(case: &bridge_fixture::Case, policy: &n::NativePolicy) -> n::NativeBridgeRequest {
    let mut budget = bridge_fixture::budget();
    let sections = p::section_plan(&case.frozen, &policy.accuracy, &mut budget).unwrap();
    let walls = walls::generate_walls(
        &case.frozen,
        &sections,
        &policy.walls(),
        &policy.limits,
        &mut budget,
    )
    .unwrap();
    let birth = walls
        .layers
        .iter()
        .find(|layer| layer.slab.index == case.bridge_layer)
        .unwrap();
    assert!(
        !birth.paths.is_empty(),
        "complete source retains its one-wall birth perimeter"
    );
    let source = sections
        .objects
        .iter()
        .flatten()
        .find(|section| section.slab == birth.slab && section.object.id == birth.object_id)
        .unwrap();
    let target = bridge_fixture::polygon([103., 100.], [113., 106.])
        .boolean(
            &source.polygons,
            p::BooleanOp::Intersection,
            &policy.accuracy,
            &mut budget,
        )
        .unwrap()
        .polygons;
    assert!(!target.regions.is_empty());
    n::NativeBridgeRequest {
        object_id: "model".into(),
        layer_index: case.bridge_layer,
        target,
        policy: bridge_fixture::policy(),
    }
}

#[test]
fn complete_one_wall_bridge_survives_publication_relocation_and_cold_replay() {
    let case = bridge_fixture::fixture(8., false);
    let policy = policy();
    let request = bridge_request(&case, &policy);
    assert_eq!(
        case.frozen.request().declaration().resources,
        bridge_fixture::resources()
    );
    assert_eq!(policy.wall_count, 1);
    let plan_path = case.dir.join("bridge-frozen-plan.json");
    let policy_path = case.dir.join("bridge-policy.json");
    let request_path = case.dir.join("bridge-request-input.json");
    case.frozen.publish(&plan_path).unwrap();
    fs::write(&policy_path, serde_json::to_vec(&policy).unwrap()).unwrap();
    fs::write(&request_path, serde_json::to_vec(&request).unwrap()).unwrap();
    let options = n::RunOptions {
        workspace: case.dir.clone(),
        plan: plan_path,
        policy: policy_path,
        reference_gcode: root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
    };
    let oversized = case.dir.join("over-cap-bridge-request.json");
    fs::write(
        &oversized,
        vec![b' '; bridge_fixture::resources().max_input_bytes as usize + 1],
    )
    .unwrap();
    let refusal = n::run_with_bridge(&options, &oversized).err().unwrap();
    assert_eq!(refusal.code, "resource_budget");
    assert!(
        refusal.attempt.is_none(),
        "input cap refuses before publication"
    );
    let outcome = n::run_with_bridge(&options, &request_path).unwrap();
    assert_eq!(outcome.payload["pipeline_completed"], true);
    assert_eq!(outcome.payload["selection_eligible"], false);
    assert_eq!(outcome.exit_code, 1);
    let selected_sha = outcome.payload["native_package"]["sha256"]
        .as_str()
        .unwrap();
    let bridge_sha = evidence::digest_bytes(&fs::read(&request_path).unwrap());
    assert_eq!(outcome.payload["bridge_request_sha256"], bridge_sha);
    let attempt = PathBuf::from(outcome.payload["attempt"].as_str().unwrap());
    let relocated = case.dir.join("relocated-bridge-package");
    copy(&attempt, &relocated);
    // Cold replay must use the complete archived closure, never this original.
    fs::remove_file(case.dir.join("cad/bridge.stl")).unwrap();
    let reader = n::ReaderResources {
        memory_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 60,
    };
    let reopened =
        n::read_package_with_resources(&relocated, selected_sha, &policy.limits, &reader).unwrap();
    assert!(reopened.inspection.byte_integrity_verified);
    assert!(reopened.inspection.semantic_replay_verified);
    assert_eq!(
        reopened.inspection.bridge_request_sha256.as_deref(),
        Some(bridge_sha.as_str())
    );
    assert_eq!(
        serde_json::to_value(reopened.bridge_request.as_ref().unwrap()).unwrap(),
        serde_json::to_value(&request).unwrap()
    );
    assert_eq!(
        reopened.inspection.request_sha256,
        case.frozen.request_sha256()
    );
    assert_eq!(
        reopened.inspection.candidate_sha256,
        case.frozen.candidate_sha256()
    );
    assert_eq!(
        reopened.audit.native_process["emitted_bridge_foundation"]["state"],
        "explicit_circular_candidate_reproved"
    );
    assert!(
        reopened
            .execution
            .options
            .bridge_process
            .as_ref()
            .is_some_and(|p| !p.seeds.is_empty())
    );
    let bridge: Value =
        serde_json::from_slice(&fs::read(relocated.join("bridge.json")).unwrap()).unwrap();
    assert!(
        bridge["paths"]
            .as_array()
            .is_some_and(|paths| !paths.is_empty())
    );
    assert_eq!(bridge["paths"].as_array().unwrap().len(), 37);
    assert_eq!(bridge["witnesses"].as_array().unwrap().len(), 37);
    let junction_paths = bridge["junction_paths"].as_array().unwrap();
    let junction_certificates = bridge["junction_certificates"].as_array().unwrap();
    assert_eq!(junction_paths.len(), 2);
    assert_eq!(junction_certificates.len(), junction_paths.len());
    assert!(bridge["junction_overlap_area_mm2"].as_f64().unwrap() > 0.);
    let d::ScheduleSource::Native { intent } = &reopened.execution.schedule.source else {
        panic!("bridge package must retain its native source intent");
    };
    let process = reopened.execution.options.bridge_process.as_ref().unwrap();
    for (path, certificate) in junction_paths.iter().zip(junction_certificates) {
        let id = path["id"].as_str().unwrap();
        assert_eq!(certificate["path_id"], id);
        assert!(intent.paths.contains_key(id));
        assert_eq!(
            process.seeds[id].kind,
            l::NativeProcessKind::SupportedJunction
        );
        assert!(
            intent
                .purposes
                .as_ref()
                .unwrap()
                .paths
                .get(id)
                .is_some_and(|a| matches!(a.purpose, d::NativePathPurpose::SupportedJunction))
        );
    }
    assert_eq!(
        process
            .seeds
            .values()
            .filter(|s| s.kind == l::NativeProcessKind::AnchoredBridge)
            .count(),
        37
    );
    let quality: Value =
        serde_json::from_slice(&fs::read(relocated.join("quality.json")).unwrap()).unwrap();
    assert!(
        quality
            .as_array()
            .is_some_and(|rows| !rows.is_empty() && rows.iter().all(|row| row["accepted"] == true))
    );
    let mut backed_members = Vec::new();
    for index in 0..9 {
        let name = format!("fill-{index:06}.json");
        let fill: Value =
            serde_json::from_slice(&fs::read(relocated.join(&name)).unwrap()).unwrap();
        if !fill["junction_backing"].is_null() {
            assert_eq!(
                fill["junction_backing"]["generation_sha256"],
                bridge["sha256"]
            );
            assert_eq!(
                fill["junction_backing"]["junction_path_ids"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
            let j0_area = fill["junction_backing"]["overlap_nominal_area_mm2"]
                .as_f64()
                .unwrap();
            let full_area = fill["junction_backing"]["bridge_overlap_nominal_area_mm2"]
                .as_f64()
                .unwrap();
            assert!(j0_area > 0.);
            assert!(full_area > 0.);
            let fill_coverage: p::PolygonSet =
                serde_json::from_value(fill["coverage"].clone()).unwrap();
            let bridge_coverage: p::PolygonSet =
                serde_json::from_value(bridge["coverage"].clone()).unwrap();
            let reported_overlap: p::PolygonSet =
                serde_json::from_value(fill["junction_backing"]["bridge_overlap"].clone()).unwrap();
            let recomputed_overlap = fill_coverage
                .boolean(
                    &bridge_coverage,
                    p::BooleanOp::Intersection,
                    &policy.accuracy,
                    &mut bridge_fixture::budget(),
                )
                .unwrap()
                .polygons;
            assert_eq!(reported_overlap, recomputed_overlap);
            assert_eq!(
                m::canonical_hash(&reported_overlap).unwrap(),
                m::canonical_hash(&recomputed_overlap).unwrap()
            );
            assert_eq!(
                full_area,
                recomputed_overlap.area_mm2(&policy.accuracy).unwrap()
            );
            backed_members.push(name);
        }
    }
    assert_eq!(
        backed_members.len(),
        2,
        "relocated archive retains both J0-backed pillar fills"
    );
    assert!(
        intent.purposes.is_some(),
        "cold replay retains actual bridge purpose"
    );
    assert!(!reopened.inspection.selection_eligible);
    assert!(
        reopened
            .inspection
            .gates
            .iter()
            .any(|g| g.code == "comparative_bounds_unverified")
    );
    assert!(
        reopened
            .audit
            .unresolved
            .iter()
            .any(|issue| issue.starts_with("bridge_process/scope:"))
    );
    assert!(
        reopened.inspection.gates.iter().any(|gate| {
            gate.code == "unresolved_execution" && gate.message.contains("bridge_process/scope:")
        }),
        "the unresolved physical process scope remains a visible gate"
    );

    // Rebinding a backed fill member's byte hash is not a source replay proof.
    // Both an altered J0 identity and an omitted one must fail cold comparison.
    for (label, alteration) in [
        ("forged-backing", "generation"),
        ("missing-backing", "missing"),
        ("forged-full-overlap", "full_overlap"),
    ] {
        let modified = case.dir.join(format!("{label}-package"));
        copy(&relocated, &modified);
        let name = &backed_members[0];
        let member_path = modified.join(name);
        let mut fill: Value = serde_json::from_slice(&fs::read(&member_path).unwrap()).unwrap();
        match alteration {
            "missing" => fill["junction_backing"] = Value::Null,
            "generation" => {
                fill["junction_backing"]["generation_sha256"] = json!("forged-junction-generation")
            }
            "full_overlap" => {
                fill["junction_backing"]["bridge_overlap_nominal_area_mm2"] = json!(0.0)
            }
            _ => unreachable!(),
        }
        let changed_bytes = serde_json::to_vec(&fill).unwrap();
        fs::write(&member_path, &changed_bytes).unwrap();
        let manifest_path = modified.join("native-package.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["members"][name]["bytes"] = json!(changed_bytes.len() as u64);
        manifest["members"][name]["sha256"] = json!(evidence::digest_bytes(&changed_bytes));
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let digest = evidence::artifact(&manifest_path).unwrap().sha256;
        assert_eq!(
            n::read_package_with_resources(&modified, &digest, &policy.limits, &reader)
                .err()
                .unwrap()
                .code,
            "native_replay_mismatch"
        );
    }

    // Rebinding an edited member's byte hash is not a semantic bridge proof.
    // Cold replay must regenerate the original prior-supported certificate.
    let forged_junction = case.dir.join("forged-junction-package");
    copy(&relocated, &forged_junction);
    let member_path = forged_junction.join("bridge.json");
    let mut changed: Value = serde_json::from_slice(&fs::read(&member_path).unwrap()).unwrap();
    changed["junction_certificates"][0]["supporting_paths"] = json!([]);
    let changed_bytes = serde_json::to_vec(&changed).unwrap();
    fs::write(&member_path, &changed_bytes).unwrap();
    let manifest_path = forged_junction.join("native-package.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["members"]["bridge.json"]["bytes"] = json!(changed_bytes.len() as u64);
    manifest["members"]["bridge.json"]["sha256"] = json!(evidence::digest_bytes(&changed_bytes));
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let forged_sha = evidence::artifact(&manifest_path).unwrap().sha256;
    assert_eq!(
        n::read_package_with_resources(&forged_junction, &forged_sha, &policy.limits, &reader)
            .err()
            .unwrap()
            .code,
        "native_replay_mismatch"
    );

    let changed = case.dir.join("changed-bridge-package");
    copy(&relocated, &changed);
    let request_member = changed.join("bridge-request.json");
    let mut changed_request: Value =
        serde_json::from_slice(&fs::read(&request_member).unwrap()).unwrap();
    changed_request["layer_index"] = json!(case.bridge_layer - 1);
    fs::write(
        &request_member,
        serde_json::to_vec(&changed_request).unwrap(),
    )
    .unwrap();
    assert_eq!(
        n::read_package_with_resources(&changed, selected_sha, &policy.limits, &reader)
            .err()
            .unwrap()
            .code,
        "stale_hash"
    );

    // Even a caller that selects a newly rebound manifest cannot inflate the
    // original document allowance during cold replay.
    let rebound = case.dir.join("rebound-over-cap-bridge-package");
    copy(&relocated, &rebound);
    let member_path = rebound.join("bridge-request.json");
    let mut request_bytes = fs::read(&member_path).unwrap();
    request_bytes.extend(vec![
        b' ';
        bridge_fixture::resources().max_input_bytes as usize + 1
    ]);
    fs::write(&member_path, &request_bytes).unwrap();
    let mut manifest: Value =
        serde_json::from_slice(&fs::read(rebound.join("native-package.json")).unwrap()).unwrap();
    let member_sha = evidence::digest_bytes(&request_bytes);
    manifest["members"]["bridge-request.json"]["bytes"] = json!(request_bytes.len() as u64);
    manifest["members"]["bridge-request.json"]["sha256"] = json!(member_sha.clone());
    manifest["bridge_request_sha256"] = json!(member_sha);
    let manifest_path = rebound.join("native-package.json");
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let rebound_sha = evidence::artifact(&manifest_path).unwrap().sha256;
    assert_eq!(
        n::read_package_with_resources(&rebound, &rebound_sha, &policy.limits, &reader)
            .err()
            .unwrap()
            .code,
        "resource_budget"
    );

    let missing = case.dir.join("missing-bridge-source-package");
    copy(&relocated, &missing);
    let manifest: Value =
        serde_json::from_slice(&fs::read(missing.join("native-package.json")).unwrap()).unwrap();
    let member = manifest["sources"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    let source_path = missing.join(member["path"].as_str().unwrap());
    fs::remove_file(&source_path).unwrap();
    let missing_error =
        n::read_package_with_resources(&missing, selected_sha, &policy.limits, &reader)
            .err()
            .unwrap();
    assert_eq!(
        (missing_error.code.as_str(), missing_error.exit_code),
        ("io_error", 3)
    );
}
