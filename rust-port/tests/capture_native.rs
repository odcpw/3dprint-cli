//! Actual native composition/archive replay -> audited FS09 -> existing local
//! Store and numerical comparison. All generated geometry/observations are
//! explicit software fixtures; no physical run, transport or selection occurs.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use threedp_rs::{
    capture::{
        learning, native as c,
        store::{Store, read, resolve_ref, stamp, write as store_write},
    },
    deposition as d, evidence, lowering as l, manufacturing as m, native_schedule as ns,
    native_slice as n, planar as p,
    sim_engine::{direct as x, run::SimOptions},
};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs15-capture-{}", uuid::Uuid::new_v4()));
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

struct Package {
    _retained: Temp,
    directory: PathBuf,
    digest: String,
}
fn package() -> &'static Package {
    static PACKAGE: OnceLock<Package> = OnceLock::new();
    PACKAGE.get_or_init(|| {
        let (original, frozen) = source();
        write(&original.0.join("frozen.json"), &frozen);
        write(&original.0.join("policy.json"), &policy());
        let result = n::run(&n::RunOptions {
            workspace: original.0.clone(),
            plan: original.0.join("frozen.json"),
            policy: original.0.join("policy.json"),
            reference_gcode: root()
                .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        })
        .unwrap();
        assert_eq!(result.payload["pipeline_completed"], true);
        let retained = Temp::new();
        let directory = retained.0.join("relocated-native");
        copy(
            Path::new(result.payload["attempt"].as_str().unwrap()),
            &directory,
        );
        let digest = result.payload["native_package"]["sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        drop(original); // every FS01 source/profile original is actually gone
        let manifest = read(&directory.join("native-package.json")).unwrap();
        assert!(
            manifest["sources"]
                .as_object()
                .unwrap()
                .keys()
                .all(|p| !Path::new(p).exists())
        );
        Package {
            _retained: retained,
            directory,
            digest,
        }
    })
}
fn capture_options(t: &Temp, output: &str) -> c::NativePrepareOptions {
    let context = t.0.join("context-input.json");
    if !context.exists() {
        store_write(
            &context,
            &json!({"schema":"3dp/capture-context/1","project":"analytical-spacer-software",
            "conversation":"software-test-no-physical-run","specimens":[{"id":"spacer-01"}],
            "material":{"polymer":"PLA"},"nozzle_mm":0.4}),
        )
        .unwrap();
    }
    c::NativePrepareOptions {
        package_directory: package().directory.clone(),
        expected_package_sha256: package().digest.clone(),
        context,
        fresh_output_directory: t.0.join(output),
        reader: n::ReaderResources::default(),
        simulation: SimOptions {
            thermal: "lumped".into(),
            max_elements: 200_000,
            ..Default::default()
        },
        direct: x::DirectOptions::default(),
        features: vec![c::NativeFeatureObservation {
            feature_id: "spacer-volume".into(),
            specimen_id: "spacer-01".into(),
            kind: "volume".into(),
            axis: None,
        }],
    }
}
fn prediction(store: &Store, record: &Value) -> Value {
    read(&resolve_ref(&record["prediction_before_print"], &store.root).unwrap()).unwrap()
}
fn retained_asset(store: &Store, record: &Value, name: &str) -> PathBuf {
    let r = record["assets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["original_name"] == name)
        .unwrap_or_else(|| panic!("Missing {name}"));
    resolve_ref(r, &store.root).unwrap()
}
#[test]
fn complete_native_prediction_is_retained_reopened_and_compared_in_existing_local_store() {
    let t = Temp::new();
    let store = Store::new(t.0.join("archive")).unwrap();
    let options = capture_options(&t, "stage");
    let record = c::prepare(&store, &options).unwrap();
    assert_eq!(record["schema"], "3dp/capture-input/1");
    assert_eq!(record["local_preparation"]["archive_state"], "local_only");
    assert_eq!(record["local_preparation"]["remote_archived"], false);
    assert_eq!(record["local_preparation"]["selected"], false);
    assert_eq!(record["local_preparation"]["print_authorized"], false);
    let report = prediction(&store, &record);
    assert_eq!(report["gcode"]["sha256"], record["gcode"]["sha256"]);
    assert_eq!(
        report["deposition_input"]["identity"]["kind"],
        "audited_emitted_observation"
    );
    assert_eq!(report["prediction_kind"], "prospective_model");
    assert_eq!(report["slice_source"]["status"], "unavailable");
    assert!(
        !report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "slice_source_unverified")
    );
    assert_eq!(report["optimizer_eligibility"]["eligible"], false);
    assert_eq!(report["model"]["calibrated"], false);
    assert!(
        report["volume_accounting"]["desired_known_mm3"]
            .as_f64()
            .unwrap()
            > 0.
    );
    let feature = &report["features"]["features"][0];
    assert_eq!(feature["id"], "spacer-volume");
    assert_eq!(feature["specimen"], "spacer-01");
    assert_eq!(feature["selector"]["object"], "model");
    assert_eq!(
        feature["selector"]["box_mm"],
        json!([[100., 100., 0.], [108., 104., 0.36]])
    );
    assert!(feature["value"].as_f64().unwrap() > 0.);
    let binding = read(&retained_asset(&store, &record, "native-capture.json")).unwrap();
    assert_eq!(binding["package"]["sha256"], package().digest);
    assert_eq!(
        binding["verified_source_features"]["features"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(binding["inspection"]["semantic_replay_verified"], true);
    assert_eq!(binding["inspection"]["selection_eligible"], false);
    let model = read(&retained_asset(&store, &record, "effective-model.json")).unwrap();
    assert_eq!(model["calibrated"], false);
    let opts = read(&retained_asset(&store, &record, "simulation-options.json")).unwrap();
    assert_eq!(opts["model_value"], model);
    assert_eq!(opts["features"]["features"][0], feature["selector"]);

    // Reconstruct the EXISTING package layout from verified content blobs,
    // without a new archive reader/schema or access to its original source.
    let reopened = t.0.join("restored-native");
    fs::create_dir(&reopened).unwrap();
    let manifest_blob = retained_asset(&store, &record, "native-package.json");
    let manifest = read(&manifest_blob).unwrap();
    fs::copy(&manifest_blob, reopened.join("native-package.json")).unwrap();
    let mut refs = record["assets"].as_array().unwrap().clone();
    refs.push(record["gcode"].clone());
    for rows in ["members", "sources"] {
        for member in manifest[rows].as_object().unwrap().values() {
            let r = refs
                .iter()
                .find(|r| r["sha256"] == member["sha256"])
                .unwrap();
            let target = reopened.join(member["path"].as_str().unwrap());
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::copy(resolve_ref(r, &store.root).unwrap(), target).unwrap();
        }
    }
    let checked = n::read_package_with_resources(
        &reopened,
        &package().digest,
        &options.direct.limits,
        &options.reader,
    )
    .unwrap();
    assert_eq!(
        checked.inspection.gcode_sha256,
        record["gcode"]["sha256"].as_str().unwrap()
    );
    assert!(checked.inspection.semantic_replay_verified);

    // Synthetic run/measurement records exercise numerical lineage only.
    // They are labelled software, never archived as a real printer observation.
    let run = "software-run";
    store_write(&store.root.join("runs").join(run).join("run.json"),&json!({
        "schema":"3dp/capture-run/1","id":run,"state":"captured","outcome":"software_fixture",
        "gcode":record["gcode"],"input_matches":[record["record"]],"quality":{},"meta":{"first_seen":stamp()}})).unwrap();
    let measure = t.0.join("software-measurement.json");
    let v = feature["value"].as_f64().unwrap();
    store_write(
        &measure,
        &json!({"schema":"3dp/print-observation/1","observations":[{
        "feature":"software volume arithmetic","feature_id":"spacer-volume","kind":"volume",
        "method":"constructed numerical observation, no physical specimen","value":v+0.125,
        "unit":"mm3","uncertainty":0.01,"stage":"as_printed"}]}),
    )
    .unwrap();
    store.observe(run, "spacer-01", &measure).unwrap();
    let compared = learning::compare(&store, run, None).unwrap();
    assert_eq!(compared["rows"].as_array().unwrap().len(), 1);
    assert!((compared["rows"][0]["baseline_residual"].as_f64().unwrap() + 0.125).abs() < 1e-12);
    // Published snapshots are no longer needed to reopen prediction bytes.
    fs::remove_dir_all(&options.fresh_output_directory).unwrap();
    assert_eq!(prediction(&store, &record), report);
    assert!(learning::compare(&store, run, None).is_ok());
    let saved = read(&resolve_ref(&record["record"], &store.root).unwrap()).unwrap();
    assert!(saved.get("local_preparation").is_none()); // unchanged archive schema
    assert!(!package().directory.join("authorisation.json").exists());
    assert!(!package().directory.join("input-selection.json").exists());
    // Reopening must verify archived content, even after local staging is gone.
    // Mutate only this test's private Store, never the shared source package.
    let stored_prediction = resolve_ref(&record["prediction_before_print"], &store.root).unwrap();
    fs::write(stored_prediction, b"changed archived prediction").unwrap();
    assert_eq!(
        learning::compare(&store, run, None).unwrap_err().code,
        "capture_artifact_changed"
    );
}
#[test]
fn frozen_thresholds_and_printer_state_are_the_actual_report_inputs() {
    let t = Temp::new();
    let store = Store::new(t.0.join("archive")).unwrap();
    let mut o = capture_options(&t, "stage");
    let thresholds = t.0.join("custom.toml");
    let mut table: toml::Value = toml::from_str(
        &fs::read_to_string(root().join("../profiles/thresholds-default.toml")).unwrap(),
    )
    .unwrap();
    table["simulate"]["parse_coverage_min"] = toml::Value::Float(0.98765);
    fs::write(&thresholds, toml::to_string(&table).unwrap()).unwrap();
    let state = t.0.join("observed-state.json");
    write(
        &state,
        &json!({"status":{"heater_generic chamber":{"temperature":32.7}}}),
    );
    o.simulation.thresholds = Some(thresholds.clone());
    o.simulation.printer_state = Some(state.clone());
    let r = c::prepare(&store, &o).unwrap();
    let p = prediction(&store, &r);
    assert_eq!(p["analysis"]["thresholds"]["parse_coverage_min"], 0.98765);
    assert_eq!(p["conditions"]["ambient_c"], 32.7);
    assert_eq!(
        p["conditions"]["ambient_source"],
        "recorded printer state (heater_generic chamber)"
    );
    assert_eq!(
        fs::read(retained_asset(&store, &r, "thresholds.toml")).unwrap(),
        fs::read(&thresholds).unwrap()
    );
    assert_eq!(
        fs::read(retained_asset(&store, &r, "printer-state.json")).unwrap(),
        fs::read(&state).unwrap()
    );
    fs::write(thresholds, b"changed after preparation").unwrap();
    fs::write(state, b"changed after preparation").unwrap();
    assert_eq!(prediction(&store, &r), p);
    assert_eq!(c::prepare(&store, &o).unwrap_err().code, "output_exists");
}
#[test]
fn source_features_specimens_and_unknown_measurement_mappings_cannot_be_forged() {
    let t = Temp::new();
    let store = Store::new(t.0.join("archive")).unwrap();
    for (i, expected) in [
        "unknown_feature",
        "specimen_mismatch",
        "unsupported_selector",
        "invalid_features",
        "unsupported_selector",
        "prediction_context_mismatch",
    ]
    .into_iter()
    .enumerate()
    {
        let mut o = capture_options(&t, &format!("failure-{i}"));
        match i {
            0 => o.features[0].feature_id = "caller-made-feature".into(),
            1 => o.features[0].specimen_id = "other-part".into(),
            2 => o.features[0].kind = "opening".into(),
            3 => o.features.push(o.features[0].clone()),
            4 => {
                o.simulation.features =
                    Some(json!({"features":[{"id":"spacer-volume","box_mm":[[0,0,0],[1,1,1]]}]}))
            }
            5 => o.simulation.context = json!({"project":"wrong"}),
            _ => unreachable!(),
        }
        assert_eq!(c::prepare(&store, &o).unwrap_err().code, expected);
        assert!(o.fresh_output_directory.join("failure.json").is_file());
    }
    assert_eq!(fs::read_dir(store.root.join("inputs")).unwrap().count(), 0);
    assert!(serde_json::from_value::<c::NativeFeatureObservation>(json!({"feature_id":"spacer-volume","specimen_id":"spacer-01","kind":"volume","axis":null,"box_mm":[[0,0,0],[1,1,1]]})).is_err());
}
#[test]
fn changed_package_member_source_and_manifest_remain_failures() {
    let t = Temp::new();
    let store = Store::new(t.0.join("archive")).unwrap();
    for (i, name) in [
        "native.gcode",
        "subspans.json",
        "execution.json",
        "source",
        "native-package.json",
    ]
    .into_iter()
    .enumerate()
    {
        let local = t.0.join(format!("bad-{i}"));
        copy(&package().directory, &local);
        let target = if name == "source" {
            let m = read(&local.join("native-package.json")).unwrap();
            local.join(
                m["sources"].as_object().unwrap().values().next().unwrap()["path"]
                    .as_str()
                    .unwrap(),
            )
        } else {
            local.join(name)
        };
        fs::write(&target, b"corrupt bytes retained for negative").unwrap();
        let mut o = capture_options(&t, &format!("stage-{i}"));
        o.package_directory = local;
        let e = c::prepare(&store, &o).unwrap_err();
        assert_eq!(e.exit, 5, "{}: {}", name, e);
    }
    assert_eq!(fs::read_dir(store.root.join("inputs")).unwrap().count(), 0);
}
#[test]
fn capture_retains_duplicate_byte_inputs_as_distinct_unselected_records() {
    let t = Temp::new();
    let store = Store::new(t.0.join("archive")).unwrap();
    let a = c::prepare(&store, &capture_options(&t, "a")).unwrap();
    let b = c::prepare(&store, &capture_options(&t, "b")).unwrap();
    assert_eq!(a["gcode"]["sha256"], b["gcode"]["sha256"]);
    assert_ne!(a["id"], b["id"]);
    assert_eq!(
        store
            .match_gcode(a["gcode"]["sha256"].as_str().unwrap())
            .unwrap()
            .len(),
        2
    );
    assert_eq!(a["local_preparation"]["selected"], false);
    assert_eq!(b["local_preparation"]["selected"], false);
    assert_eq!(fs::read_dir(store.root.join("runs")).unwrap().count(), 0);
}
#[test]
fn native_reader_and_snapshot_limits_remain_effective() {
    let t = Temp::new();
    let store = Store::new(t.0.join("archive")).unwrap();
    for (i, expected) in ["resource_budget", "input_budget", "invalid_printer_state"]
        .into_iter()
        .enumerate()
    {
        let mut o = capture_options(&t, &format!("limited-{i}"));
        match i {
            0 => o.reader.memory_bytes = 1,
            1 => o.direct.limits.max_document_bytes = 1,
            2 => {
                let state = t.0.join("state-without-chamber.json");
                write(&state, &json!({"status":{"extruder":{"temperature":200.}}}));
                o.simulation.printer_state = Some(state);
            }
            _ => unreachable!(),
        }
        assert_eq!(c::prepare(&store, &o).unwrap_err().code, expected);
    }
    assert_eq!(fs::read_dir(store.root.join("inputs")).unwrap().count(), 0);
}
#[test]
fn audited_file_entry_binds_before_physics_and_keeps_full_numerical_outputs() {
    let (temp, frozen) = source();
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let machine = l::MachineProfile::captured_q2(
        &root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap();
    let native = n::compose(&frozen, &policy(), &machine, &mut budget, |_, _| Ok(())).unwrap();
    let path = temp.0.join("actual.gcode");
    fs::write(&path, &native.output.gcode).unwrap();
    // Adjacent legacy discovery is deliberately irrelevant to prepared input.
    fs::write(temp.0.join("summary.json"), b"not a legacy summary").unwrap();
    let opts = SimOptions {
        thermal: "lumped".into(),
        ambient_c: Some(35.),
        max_elements: 200_000,
        ..Default::default()
    };
    let direct = x::DirectOptions::default();
    let fresh = x::simulate_emitted(&native.execution, &native.output, &opts, &direct).unwrap();
    let bound =
        x::simulate_emitted_file(&native.execution, &native.output, &path, &opts, &direct).unwrap();
    assert!(!fresh.view.is_empty());
    assert_eq!(
        serde_json::to_value(&fresh.view).unwrap(),
        serde_json::to_value(&bound.view).unwrap()
    );
    assert_eq!(
        bound.report["gcode"]["sha256"],
        evidence::digest_bytes(native.output.gcode.as_bytes())
    );
    assert_ne!(
        bound.report["evaluation_input_sha256"],
        fresh.report["evaluation_input_sha256"]
    );
    for (key, value) in fresh.report.as_object().unwrap() {
        if !["gcode", "evaluation_input_sha256"].contains(&key.as_str()) {
            assert_eq!(value, &bound.report[key], "{key}");
        }
    }
    let expected=m::canonical_hash(&json!({"source":bound.report["deposition_input"]["sha256"],"gcode":bound.report["gcode"],"model":bound.report["model_input_sha256"],"implementation":bound.report["implementation"],"conditions":bound.report["conditions"],"numerical_mode":bound.report["numerical_mode"],"thresholds":bound.report["analysis"]["thresholds"],"region":opts.region,"max_elements":opts.max_elements,"max_lines":opts.max_lines,"execution_state":"fresh_whole_run_no_incremental_state_reuse"})).unwrap();
    assert_eq!(bound.report["evaluation_input_sha256"], expected);
    let other = temp.0.join("same-bytes.gcode");
    fs::copy(&path, &other).unwrap();
    let moved = x::simulate_emitted_file(&native.execution, &native.output, &other, &opts, &direct)
        .unwrap();
    assert_ne!(
        moved.report["evaluation_input_sha256"],
        bound.report["evaluation_input_sha256"]
    );
    fs::write(&path, b"G1 X99 E5\n").unwrap();
    assert_eq!(
        x::simulate_emitted_file(&native.execution, &native.output, &path, &opts, &direct)
            .err()
            .unwrap()
            .code,
        "changed_artifact"
    );
    fs::write(&path, &native.output.gcode).unwrap();
    let mut small = direct.clone();
    small.limits.max_input_bytes = native.output.gcode.len() as u64 - 1;
    assert!(
        x::simulate_emitted_file(&native.execution, &native.output, &path, &opts, &small).is_err()
    );
}

fn native_cli_run(args: &[String]) -> (i32, Value) {
    native_cli_run_with_root(args, None)
}
fn native_cli_run_with_root(args: &[String], profile_root: Option<&Path>) -> (i32, Value) {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"));
    command.args(args).env("SOURCE_DATE_EPOCH", "0");
    if let Some(root) = profile_root {
        command.env("THREEDP_ROOT", root);
    }
    let result = command.output().unwrap();
    assert!(
        result.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let value: Value = serde_json::from_slice(&result.stdout).unwrap_or_else(|e| {
        panic!(
            "Not one JSON envelope: {e}; {}",
            String::from_utf8_lossy(&result.stdout)
        )
    });
    let code = result.status.code().expect("CLI exited normally");
    assert!([0, 1, 2, 3, 4, 5, 130].contains(&code));
    assert_eq!(value["schema"], "3dp/1");
    assert_eq!(value["contract_version"], "1.1");
    assert_eq!(value["ok"], code == 0);
    assert!(value.get("errors").is_none());
    if code != 0 {
        assert!(value["error"].is_object());
        assert!(value["recovery"].as_array().is_some_and(|r| !r.is_empty()));
    }
    (code, value)
}
fn native_cli_files(t: &Temp) -> (PathBuf, PathBuf) {
    let config = t.0.join("config");
    fs::create_dir(&config).unwrap();
    fs::copy(
        root().join("../profiles/thresholds-default.toml"),
        config.join("thresholds.toml"),
    )
    .unwrap();
    let policy = config.join("policy.json");
    write(
        &policy,
        &threedp_rs::capture::native_cli::contract()["example"],
    );
    let features = t.0.join("feature-requests.json");
    write(
        &features,
        &json!([{"feature_id":"spacer-volume","specimen_id":"spacer-01","kind":"volume","axis":null}]),
    );
    write(
        &t.0.join("cli-context.json"),
        &json!({"schema":"3dp/capture-context/1",
        "project":"analytical-spacer-cli-software","conversation":"software-test-only",
        "specimens":[{"id":"spacer-01"}],"material":{"polymer":"PLA"},"nozzle_mm":0.4}),
    );
    (policy, features)
}
fn native_cli_args(
    t: &Temp,
    directory: &Path,
    hash: &str,
    policy: &Path,
    features: &Path,
    stage: &str,
) -> Vec<String> {
    vec![
        "capture".into(),
        "prepare-native".into(),
        directory.display().to_string(),
        "--sha256".into(),
        hash.into(),
        "--root".into(),
        t.0.join("cli-archive").display().to_string(),
        "--policy".into(),
        policy.display().to_string(),
        "--model".into(),
        "q2-pla-generic".into(),
        "--context".into(),
        t.0.join("cli-context.json").display().to_string(),
        "--features".into(),
        features.display().to_string(),
        "--output".into(),
        t.0.join(stage).display().to_string(),
    ]
}

#[test]
fn native_capture_cli_discovers_explicit_local_contract_and_standard_argument_failures() {
    let (code, caps) = native_cli_run(&["capabilities".into()]);
    assert_eq!(code, 0);
    let actions = caps["arguments"]["capture"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "ACTION")
        .unwrap();
    assert!(
        actions["choices"]
            .as_array()
            .unwrap()
            .contains(&json!("prepare-native"))
    );
    assert_eq!(caps["native_capture"]["local_only"], true);
    assert_eq!(caps["native_capture"]["remote_archived"], false);
    assert_eq!(caps["native_capture"]["selection"], false);
    assert_eq!(caps["native_capture"]["printer_dispatch"], false);
    let (code, help) = native_cli_run(&["help".into(), "capture".into()]);
    assert_eq!(code, 0);
    assert_eq!(help["native_prepare"]["action"], "prepare-native");
    assert_eq!(
        help["native_prepare"]["policy_schema"],
        threedp_rs::capture::native_cli::POLICY_SCHEMA
    );
    assert!(
        help["native_prepare"]["example"]["reader"]["memory_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(help["native_prepare"]["example"]["direct"]["limits"].is_object());
    let (code, usage) =
        native_cli_run(&["capture".into(), "prepare-native".into(), "--help".into()]);
    assert_eq!(code, 0);
    for flag in [
        "--sha256",
        "--root",
        "--policy",
        "--model",
        "--context",
        "--features",
        "--output",
        "--calibration",
    ] {
        assert!(usage["help"].as_str().unwrap().contains(flag), "{flag}");
    }
    assert_eq!(
        native_cli_run(&["capture".into(), "prepare-native".into()]).0,
        2
    );
    for forbidden in ["--host", "--printer", "--yes", "--force", "--prediction"] {
        let (code, _) =
            native_cli_run(&["capture".into(), "prepare-native".into(), forbidden.into()]);
        assert_eq!(code, 2, "{forbidden}");
    }
}

#[test]
fn native_capture_cli_runs_whole_relocated_package_and_keeps_exact_local_prediction() {
    let t = Temp::new();
    let (policy, features) = native_cli_files(&t);
    let package = package(); // actual full native generation; original sources removed
    let mut args = native_cli_args(
        &t,
        &package.directory,
        &package.digest,
        &policy,
        &features,
        "cli-stage",
    );
    args.push("--json".into());
    let (code, output) = native_cli_run(&args);
    assert_eq!(code, 0, "{output}");
    assert_eq!(output["command"], "capture prepare-native");
    let record = &output["capture"];
    assert_eq!(record["schema"], "3dp/capture-input/1");
    assert_eq!(record["local_preparation"]["archive_state"], "local_only");
    assert_eq!(record["local_preparation"]["remote_archived"], false);
    assert_eq!(record["local_preparation"]["selected"], false);
    assert_eq!(record["local_preparation"]["print_authorized"], false);
    let store = Store::new(t.0.join("cli-archive")).unwrap();
    let report = prediction(&store, record);
    assert_eq!(
        report["gcode"]["sha256"],
        evidence::digest(&package.directory.join("native.gcode")).unwrap()
    );
    assert_eq!(
        report["deposition_input"]["identity"]["kind"],
        "audited_emitted_observation"
    );
    assert_eq!(report["features"]["features"][0]["id"], "spacer-volume");
    assert_eq!(report["features"]["features"][0]["specimen"], "spacer-01");
    assert!(report["features"]["features"][0]["value"].as_f64().unwrap() > 0.);
    assert!(
        report["volume_accounting"]["desired_known_mm3"]
            .as_f64()
            .unwrap()
            > 0.
    );
    assert_eq!(report["optimizer_eligibility"]["eligible"], false);
    assert_eq!(report["model"]["calibrated"], false);
    let binding = read(&retained_asset(&store, record, "native-capture.json")).unwrap();
    assert_eq!(binding["package"]["sha256"], package.digest);
    assert!(
        binding["inspection"]["semantic_replay_verified"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(
        fs::read(retained_asset(&store, record, "thresholds.toml")).unwrap(),
        fs::read(policy.parent().unwrap().join("thresholds.toml")).unwrap()
    );
    let record_path = resolve_ref(&record["record"], &store.root).unwrap();
    let original_record = fs::read(&record_path).unwrap();
    let matches = store
        .match_gcode(record["gcode"]["sha256"].as_str().unwrap())
        .unwrap();
    let (code, refused) = native_cli_run(&args);
    assert_eq!(code, 5);
    assert_eq!(refused["error"]["code"], "output_exists");
    assert_eq!(fs::read(record_path).unwrap(), original_record);
    assert_eq!(
        store
            .match_gcode(record["gcode"]["sha256"].as_str().unwrap())
            .unwrap(),
        matches
    );
    assert_eq!(fs::read_dir(store.root.join("inputs")).unwrap().count(), 1);
    assert_eq!(fs::read_dir(store.root.join("runs")).unwrap().count(), 0);

    // A valid-shaped but stale selected hash cannot register another input.
    let stale = native_cli_args(
        &t,
        &package.directory,
        &"0".repeat(64),
        &policy,
        &features,
        "stale-stage",
    );
    let (code, refused) = native_cli_run(&stale);
    assert_eq!(code, 5);
    assert_eq!(refused["error"]["code"], "stale_hash");
    assert_eq!(fs::read_dir(store.root.join("inputs")).unwrap().count(), 1);
    assert!(t.0.join("stale-stage/failure.json").is_file());
}

#[test]
fn native_capture_cli_rejects_unbounded_or_forged_configuration_before_any_store_or_output() {
    let cases = [
        "missing_reader",
        "missing_direct_limits",
        "zero_reader",
        "zero_events",
        "missing_elements",
        "forged_geometry",
        "empty_features",
        "large_policy",
        "large_features",
        "malformed_policy",
        "invalid_hash",
    ];
    for case in cases {
        let t = Temp::new();
        let (policy, features) = native_cli_files(&t);
        let mut p = read(&policy).unwrap();
        let expected = match case {
            "missing_reader" => {
                p.as_object_mut().unwrap().remove("reader");
                "invalid_policy"
            }
            "missing_direct_limits" => {
                p["direct"].as_object_mut().unwrap().remove("limits");
                "invalid_policy"
            }
            "zero_reader" => {
                p["reader"]["memory_bytes"] = json!(0);
                "invalid_budget"
            }
            "zero_events" => {
                p["direct"]["limits"]["max_events"] = json!(0);
                "invalid_budget"
            }
            "missing_elements" => {
                p["simulation"]
                    .as_object_mut()
                    .unwrap()
                    .remove("max_elements");
                "invalid_policy"
            }
            "forged_geometry" | "empty_features" => "invalid_features",
            "large_policy" | "large_features" => "input_budget",
            "malformed_policy" => "invalid_policy",
            "invalid_hash" => "invalid_hash",
            _ => unreachable!(),
        };
        write(&policy, &p);
        match case {
            "forged_geometry" => write(
                &features,
                &json!([{"feature_id":"spacer-volume","specimen_id":"spacer-01","kind":"volume","axis":null,"box_mm":[[0,0,0],[999,999,999]]}]),
            ),
            "empty_features" => write(&features, &json!([])),
            "large_policy" => fs::write(
                &policy,
                vec![b' '; threedp_rs::capture::native_cli::CONFIG_MAX_BYTES as usize + 1],
            )
            .unwrap(),
            "large_features" => fs::write(
                &features,
                vec![b' '; threedp_rs::capture::native_cli::CONFIG_MAX_BYTES as usize + 1],
            )
            .unwrap(),
            "malformed_policy" => fs::write(&policy, b"{not JSON").unwrap(),
            _ => {}
        }
        let mut args = native_cli_args(
            &t,
            &t.0.join("must-not-open-package"),
            &"0".repeat(64),
            &policy,
            &features,
            "must-not-create-output",
        );
        if case == "invalid_hash" {
            args[4] = "not-a-digest".into();
        }
        let (code, output) = native_cli_run(&args);
        assert_eq!(code, 2, "{case}: {output}");
        assert_eq!(output["error"]["code"], expected, "{case}: {output}");
        assert!(!t.0.join("cli-archive").exists(), "{case}");
        assert!(!t.0.join("must-not-create-output").exists(), "{case}");
    }
}

#[test]
fn native_capture_cli_runtime_root_pins_named_model_and_separate_learning_policy() {
    let t = Temp::new();
    let (policy, features) = native_cli_files(&t);
    let runtime = t.0.join("relocated-profiles");
    fs::create_dir_all(runtime.join("profiles/sim")).unwrap();
    fs::create_dir_all(runtime.join("plugin/skills")).unwrap();
    // Exact shipped model/policy semantics; distinct comment bytes ensure the
    // asserted hashes cannot accidentally match the build checkout's files.
    let shipped_model = root().join("../profiles/sim/q2-pla-generic.toml");
    let shipped_policy = root().join("../profiles/thresholds-default.toml");
    let model_path = runtime.join("profiles/sim/q2-pla-generic.toml");
    let learning_path = runtime.join("profiles/thresholds-default.toml");
    let model_bytes = format!(
        "{}\n# Runtime profile-root software fixture.\n",
        fs::read_to_string(&shipped_model).unwrap()
    );
    let learning_bytes = format!(
        "{}\n# Separate runtime learning-policy software fixture.\n",
        fs::read_to_string(&shipped_policy).unwrap()
    );
    fs::write(&model_path, &model_bytes).unwrap();
    fs::write(&learning_path, &learning_bytes).unwrap();
    let model_sha = evidence::digest(&model_path).unwrap();
    let learning_sha = evidence::digest(&learning_path).unwrap();
    let explicit_thresholds = policy.parent().unwrap().join("thresholds.toml");
    let analysis_sha = evidence::digest(&explicit_thresholds).unwrap();
    assert_ne!(model_sha, evidence::digest(&shipped_model).unwrap());
    assert_ne!(learning_sha, analysis_sha);

    let package = package(); // complete actual generated package, source originals gone
    let args = native_cli_args(
        &t,
        &package.directory,
        &package.digest,
        &policy,
        &features,
        "runtime-stage",
    );
    let (code, output) = native_cli_run_with_root(&args, Some(&runtime));
    assert_eq!(code, 0, "{output}");
    let record = &output["capture"];
    let store = Store::new(t.0.join("cli-archive")).unwrap();
    let report = prediction(&store, record);
    assert_eq!(report["model"]["sources"]["model"]["sha256"], model_sha);
    assert_eq!(report["model"]["calibrated"], false);
    assert!(report["features"]["features"][0]["value"].as_f64().unwrap() > 0.);
    assert_eq!(
        evidence::digest(&retained_asset(&store, record, "model-source.toml")).unwrap(),
        model_sha
    );
    assert_eq!(
        evidence::digest(&retained_asset(&store, record, "calibration-policy.toml")).unwrap(),
        learning_sha
    );
    assert_eq!(
        evidence::digest(&retained_asset(&store, record, "thresholds.toml")).unwrap(),
        analysis_sha
    );
    let opts = read(&retained_asset(&store, record, "simulation-options.json")).unwrap();
    assert_eq!(opts["root"], json!(runtime.canonicalize().unwrap()));
    assert_ne!(opts["root"], json!(store.root));
    let binding = read(&retained_asset(&store, record, "native-capture.json")).unwrap();
    for (name, source, hash) in [
        ("model-source.toml", &model_path, &model_sha),
        ("calibration-policy.toml", &learning_path, &learning_sha),
        ("thresholds.toml", &explicit_thresholds, &analysis_sha),
    ] {
        let retained = binding["original_inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                Path::new(row["snapshot"]["path"].as_str().unwrap())
                    .file_name()
                    .unwrap()
                    == name
            })
            .unwrap();
        assert_eq!(
            retained["original"]["path"],
            json!(source.canonicalize().unwrap())
        );
        assert_eq!(retained["original"]["sha256"], hash.as_str());
        assert_eq!(retained["snapshot"]["sha256"], hash.as_str());
    }
    assert_eq!(record["local_preparation"]["remote_archived"], false);
    assert_eq!(record["local_preparation"]["selected"], false);
    assert_eq!(fs::read_dir(store.root.join("inputs")).unwrap().count(), 1);
    assert!(!runtime.join("inputs").exists()); // profile root is never the Store root
    let (code, help) = native_cli_run_with_root(&["help".into(), "capture".into()], Some(&runtime));
    assert_eq!(code, 0);
    assert!(
        help["native_prepare"]["paths"]
            .as_str()
            .unwrap()
            .contains("THREEDP_ROOT")
    );
    assert!(
        help["native_prepare"]["learning_policy_source"]
            .as_str()
            .unwrap()
            .contains("calibration-policy.toml")
    );
}

#[test]
fn native_capture_cli_invalid_runtime_root_is_environment_failure_before_publication() {
    let t = Temp::new();
    let (policy, features) = native_cli_files(&t);
    let args = native_cli_args(
        &t,
        &t.0.join("must-not-open-package"),
        &"0".repeat(64),
        &policy,
        &features,
        "must-not-create-stage",
    );
    let invalid = t.0.join("missing-profile-root");
    let (code, output) = native_cli_run_with_root(&args, Some(&invalid));
    assert_eq!(code, 3);
    assert_eq!(output["error"]["code"], "environment_unavailable");
    assert!(!t.0.join("cli-archive").exists());
    assert!(!t.0.join("must-not-create-stage").exists());
}
