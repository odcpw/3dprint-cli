//! Whole original sources through the agent-facing alias file boundary.
//! Offline binding and gated whole-plate package evidence; no physical acceptance.
use plate::io::{PlanOptions, run};
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, manufacturing as m, native_plate as plate, native_slice as n,
    planar as p,
};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs13-plate-io-{}", uuid::Uuid::new_v4()));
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
fn box_stl(dimensions: [f64; 3]) -> String {
    let [x, y, height] = dimensions;
    let vertices = [
        [0., 0., 0.],
        [x, 0., 0.],
        [x, y, 0.],
        [0., y, 0.],
        [0., 0., height],
        [x, 0., height],
        [x, y, height],
        [0., y, height],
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
fn source(dimensions: [f64; 3]) -> (Temp, m::FrozenPlan) {
    let [x, y, height] = dimensions;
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
        "A complete {x} by {y} by {height} mm solid spacer; software evidence only."
    ));
    brief["requirements"] = json!([{"id":"solid-spacer","text":"Keep the complete rectangular spacer","kind":"functional","verify":"exact nominal native geometry; physical fit unmeasured"}]);
    brief["interfaces"] = json!([]);
    brief["acceptance"] = json!([]);
    brief["tolerances"]["per_interface"] = json!({});
    for (name, value) in [("x_mm", x), ("y_mm", y), ("z_mm", height)] {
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
    fs::write(temp.0.join("cad/spacer.stl"), box_stl(dimensions)).unwrap();
    let mesh = evidence::artifact(&temp.0.join("cad/spacer.stl")).unwrap();
    let mut cad: Value =
        serde_json::from_slice(&fs::read(temp.0.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    write(
        &temp.0.join("cad/spacer-source.json"),
        &json!({"kind":"analytical-fixture","dimensions_mm":dimensions,"physical_evidence":false}),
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
        id: "3:abc/x".into(),
        object_id: "model".into(),
        description: "Complete analytical spacer volume".into(),
        lineage: vec!["analytic-spacer".into()],
        mapping: m::FeatureMapping::Direct {
            geometry: request.objects[0].geometry.clone(),
            selector: m::Selector::Bounds {
                min_mm: [0., 0., 0.],
                max_mm: [x, y, height],
            },
        },
    }];
    request.design_freedom.clear();
    request.requirements = vec![m::Requirement {
        id: "solid-spacer".into(),
        purpose: "Keep the complete rectangular spacer".into(),
        class: m::RequirementClass::HardGeometry,
        feature_ids: vec!["3:abc/x".into()],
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

    // Both independently frozen sources bind the SAME exact captured files.
    request.machine.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/machine-q2-0.4.json")).unwrap();
    request.process.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/process-0.16-optimal.json")).unwrap();
    request.material.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/filament-generic-pla.json")).unwrap();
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
    request.slabs.count = ((height - 0.20) / 0.16).round() as u32 + 1;
    request.resources = m::ResourceBudget {
        memory_bytes: 2 * 1024 * 1024 * 1024,
        wall_time_seconds: 120,
        max_candidates: 3,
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
    // Encoded-looking valid local identities are ordinary source data.
    request.objects[0].instance_id = "3:abc/x".into();
    // Distinct target/model PART frames but identical original plate geometry.
    request.finished_target.geometry.source_to_part[0][3] = 2.;
    request.finished_target.geometry.part_to_plate[0][3] = 98.;
    let frozen = m::freeze(&temp.0, request).unwrap();
    (temp, frozen)
}

struct Case {
    dir: Temp,
    small_dir: Temp,
    _large_dir: Temp,
    small: m::FrozenPlan,
    large: m::FrozenPlan,
    request: Value,
    options: PlanOptions,
}
impl Case {
    fn new() -> Self {
        let (small_dir, small) = source([8., 4., 0.36]);
        let (large_dir, large) = source([12., 8., 0.68]);
        let dir = Temp::new();
        // Exact original files, with different JSON formatting. Catalog keys
        // must be computed from typed FrozenPlans, never Artifact byte hashes.
        write(&dir.0.join("small.json"), &small);
        fs::write(
            dir.0.join("large.json"),
            serde_json::to_vec(&large).unwrap(),
        )
        .unwrap();
        let relative = |name: &str| {
            let mut artifact = evidence::artifact(&dir.0.join(name)).unwrap();
            artifact.path = name.into();
            artifact
        };
        let instance = |id: &str, alias: &str, turns, translation, origin| {
            json!({
                "id":id,"source":alias,"allowed":[{"quarter_turns_z":turns,"translation_xy_mm":translation}],"choice_index":0,
                "assembly":{"kind":"declared","assembly_id":"spacer-assembly","source_plate_to_assembly":{"axes":[[1,0,0],[0,1,0],[0,0,1]],"origin_mm":origin}}
            })
        };
        let request = json!({
            "schema":"3dp/native-plate-request/1",
            "sources":{"short_part":relative("small.json"),"tall_part":relative("large.json")},
            "instances":[instance("small","short_part",0,[-20.,0.],[-100.,-100.,0.]),instance("large","tall_part",1,[224.,0.],[-90.,-100.,0.])],
            "accuracy":p::AccuracyPolicy::default(),"resources":small.request().declaration().resources,
            "machine_fixed_protected_surface_ids":[]
        });
        let options = PlanOptions {
            request: dir.0.join("request.json"),
            output: dir.0.join("plate.json"),
            limits: d::Limits::default(),
            resources: n::ReaderResources::default(),
        };
        write(&options.request, &request);
        Self {
            dir,
            small_dir,
            _large_dir: large_dir,
            small,
            large,
            request,
            options,
        }
    }
    fn save(&self) {
        write(&self.options.request, &self.request);
    }
    fn reject(&self, code: &str, exit: i32) -> n::NativeFailure {
        self.save();
        let error = run(&self.options).unwrap_err();
        assert_eq!(error.code, code, "{error:?}");
        assert_eq!(error.exit_code, exit, "{error:?}");
        assert!(!error.hint.is_empty());
        assert!(error.attempt.is_none(), "No output published on refusal");
        assert!(!self.options.output.exists());
        assert!(!fs::read_dir(&self.dir.0).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".pending")
        }));
        error
    }
}
fn reopen(path: &Path, resource: &m::ResourceBudget) -> plate::FrozenPlate {
    let frozen: plate::FrozenPlate = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    plate::verify_plate(&frozen, &mut p::WorkBudget::new(resource).unwrap()).unwrap();
    frozen
}
fn assert_payload(payload: &serde_json::Map<String, Value>) {
    for key in [
        "schema",
        "contract_version",
        "command",
        "ok",
        "error",
        "warnings",
        "recovery",
        "meta",
    ] {
        assert!(!payload.contains_key(key), "Reserved envelope key {key}");
    }
    assert_eq!(payload["selection_eligible"], false);
    assert!(
        payload["scope"]
            .as_str()
            .unwrap()
            .contains("no complete slice")
    );
}

#[test]
fn two_complete_originals_freeze_by_alias_reopen_and_preserve_every_target_and_pose() {
    let case = Case::new();
    let before_small = serde_json::to_vec(&case.small).unwrap();
    let before_large = serde_json::to_vec(&case.large).unwrap();
    let request_bytes = fs::read(&case.options.request).unwrap();
    let payload = run(&case.options).unwrap();
    assert_payload(&payload);
    let artifact: evidence::Artifact = serde_json::from_value(payload["plan"].clone()).unwrap();
    assert_eq!(artifact, evidence::artifact(&case.options.output).unwrap());
    assert_eq!(
        payload["request"]["sha256"],
        evidence::digest_bytes(&request_bytes)
    );
    let frozen = reopen(
        &artifact.path,
        &case.small.request().declaration().resources,
    );
    assert_eq!(payload["request_sha256"], frozen.request_sha256());
    assert_eq!(payload["candidate_sha256"], frozen.candidate_sha256());
    assert_eq!(
        frozen.request().resources,
        case.small.request().declaration().resources
    );
    assert_eq!(frozen.request().sources.len(), 2);
    assert_eq!(frozen.request().instances.len(), 2);
    assert_ne!(payload["targets"]["small"], payload["targets"]["large"]);
    for (id, alias, original) in [
        ("small", "short_part", &case.small),
        ("large", "tall_part", &case.large),
    ] {
        let source_key = m::canonical_hash(original).unwrap();
        let actual = &frozen.request().sources[&source_key].frozen;
        assert_eq!(actual, original, "Complete original plan stays unchanged");
        assert_eq!(actual.request().declaration().objects.len(), 1);
        assert_eq!(
            actual.request().declaration().objects[0].instance_id,
            "3:abc/x"
        );
        assert_eq!(
            frozen.finished_target(id).unwrap(),
            &original.request().declaration().finished_target
        );
        assert_eq!(payload["targets"][id], original.plan().target_sha256());
        assert_eq!(payload["sources"][id]["alias"], alias);
        assert_eq!(payload["sources"][id]["catalog_sha256"], source_key);
        assert_ne!(
            payload["sources"][id]["catalog_sha256"],
            case.request["sources"][alias]["sha256"]
        );
        assert_eq!(
            payload["sources"][id]["request_sha256"],
            original.request_sha256()
        );
        assert_eq!(
            payload["sources"][id]["plan_sha256"],
            original.plan_sha256()
        );
        assert_eq!(
            payload["sources"][id]["candidate_sha256"],
            original.candidate_sha256()
        );
        let original_instance = case.request["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .unwrap();
        let instance = frozen
            .request()
            .instances
            .iter()
            .find(|i| i.id == id)
            .unwrap();
        assert_eq!(instance.source_sha256, source_key);
        assert_eq!(
            serde_json::to_value(&instance.placement.allowed).unwrap(),
            original_instance["allowed"]
        );
        assert_eq!(
            serde_json::to_value(&instance.assembly).unwrap(),
            original_instance["assembly"]
        );
        assert_eq!(instance.choice_index, 0);
        assert_eq!(
            instance.placement.source_request_sha256,
            original.request_sha256()
        );
        assert_eq!(
            instance.placement.source_plan_sha256,
            original.plan_sha256()
        );
        assert_eq!(
            instance.placement.source_candidate_sha256,
            original.candidate_sha256()
        );
        // Retained placed plan is private: inspect its exact published wire data,
        // then independent verify_plate above re-derives it from real geometry.
        let wire: Value = serde_json::to_value(&frozen).unwrap();
        let binding = wire["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .unwrap();
        assert_eq!(
            binding["placed_candidate_sha256"],
            payload["sources"][id]["placed_candidate_sha256"]
        );
        assert_eq!(
            binding["placed"]["request"]["declaration"]["finished_target"],
            serde_json::to_value(&original.request().declaration().finished_target).unwrap()
        );
        let placed: m::FrozenPlan = serde_json::from_value(binding["placed"].clone()).unwrap();
        let sections = p::section_plan(
            &placed,
            &p::AccuracyPolicy::default(),
            &mut p::WorkBudget::new(&placed.request().declaration().resources).unwrap(),
        )
        .unwrap();
        assert_eq!(sections.objects.len(), 1);
        assert_eq!(sections.objects[0].len(), if id == "small" { 2 } else { 4 });
        assert!(
            sections.objects[0]
                .iter()
                .all(|s| !s.polygons.regions.is_empty())
        );
    }
    assert_eq!(serde_json::to_vec(&case.small).unwrap(), before_small);
    assert_eq!(serde_json::to_vec(&case.large).unwrap(), before_large);
    assert_eq!(fs::read(&case.options.request).unwrap(), request_bytes);
    let published = fs::read(&artifact.path).unwrap();
    let error = run(&case.options).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("publication_conflict", 5)
    );
    assert_eq!(fs::read(&artifact.path).unwrap(), published);
}

#[test]
fn source_hash_and_real_stale_geometry_refuse_without_publishing() {
    let mut case = Case::new();
    let original = case.request.clone();
    case.request["sources"]["short_part"]["sha256"] = json!("0".repeat(64));
    case.reject("stale_hash", 5);
    case.request = original;
    // Correct reference to original frozen bytes, but actual bound geometry has
    // changed. This must reach ordinary source validation, not alias admission.
    let path = &case.small.request().declaration().objects[0]
        .geometry
        .artifact
        .path;
    let preserved = fs::read(path).unwrap();
    let mut changed = preserved.clone();
    changed.push(b' ');
    fs::write(path, changed).unwrap();
    let error = case.reject("stale_source", 5);
    fs::write(path, preserved).unwrap();
    assert!(!error.message.contains("Selected native document"));
}

#[test]
fn fresh_complete_child_changes_only_its_original_and_placed_identity() {
    let mut case = Case::new();
    let baseline = run(&case.options).unwrap();
    let original_bytes = fs::read(&case.options.output).unwrap();
    let (_changed_dir, changed) = source([12., 8., 0.84]);
    let changed_path = case.dir.0.join("large-edited.json");
    write(&changed_path, &changed);
    case.request["sources"]["tall_part"] = json!(evidence::artifact(&changed_path).unwrap());
    case.options.output = case.dir.0.join("edited-plate.json");
    case.save();
    let edited = run(&case.options).unwrap();
    assert_payload(&edited);
    let frozen = reopen(
        &case.options.output,
        &changed.request().declaration().resources,
    );
    assert_ne!(baseline["request_sha256"], edited["request_sha256"]);
    assert_ne!(baseline["candidate_sha256"], edited["candidate_sha256"]);
    assert_eq!(baseline["sources"]["small"], edited["sources"]["small"]);
    assert_eq!(baseline["targets"]["small"], edited["targets"]["small"]);
    for key in [
        "catalog_sha256",
        "request_sha256",
        "plan_sha256",
        "candidate_sha256",
        "placed_candidate_sha256",
    ] {
        assert_ne!(
            baseline["sources"]["large"][key], edited["sources"]["large"][key],
            "{key}"
        );
    }
    assert_ne!(baseline["targets"]["large"], edited["targets"]["large"]);
    assert_eq!(edited["targets"]["large"], changed.plan().target_sha256());
    assert_eq!(
        frozen.request().sources[&m::canonical_hash(&changed).unwrap()].frozen,
        changed
    );
    assert_eq!(
        frozen.request().sources[&m::canonical_hash(&case.small).unwrap()].frozen,
        case.small
    );
    assert_eq!(
        fs::read(case.dir.0.join("plate.json")).unwrap(),
        original_bytes
    );
}

#[test]
fn invalid_explicit_pose_and_actual_complete_source_overlap_remain_distinct() {
    let mut case = Case::new();
    let original = case.request.clone();
    case.request["instances"][0]["allowed"][0]["quarter_turns_z"] = json!(4);
    case.reject("placement_domain", 2);
    case.request = original.clone();
    case.request["instances"][0]["choice_index"] = json!(1);
    case.reject("placement_domain", 2);
    case.request = original;
    // Whole small X80..88; whole large now X87..99. Valid allowed pose, actual
    // positive-volume collision; this is independent of schema/choice refusal.
    case.request["instances"][1]["allowed"][0] =
        json!({"quarter_turns_z":0,"translation_xy_mm":[-13.,0.]});
    let error = case.reject("plate_intersection", 1);
    assert!(error.message.contains("touch or overlap"));
}

#[test]
fn original_and_independent_caller_caps_never_expand_or_refresh_per_alias() {
    let mut case = Case::new();
    let original = case.request.clone();
    case.options.resources.memory_bytes -= 1;
    case.reject("resource_budget", 1);
    case.options.resources = n::ReaderResources::default();
    case.options.resources.wall_time_seconds = 119;
    case.reject("resource_budget", 1);
    case.options.resources = n::ReaderResources::default();
    case.options.limits.max_document_bytes = 1;
    case.reject("resource_budget", 1);
    case.options.limits = d::Limits::default();
    case.request["resources"]["max_input_bytes"] = json!(1);
    case.reject("resource_budget", 1);
    case.request = original.clone();
    case.save();
    let file_bytes = fs::metadata(&case.options.request).unwrap().len()
        + fs::metadata(case.dir.0.join("small.json")).unwrap().len()
        + fs::metadata(case.dir.0.join("large.json")).unwrap().len();
    case.options.limits.max_input_bytes = file_bytes - 1;
    let error = case.reject("resource_budget", 1);
    assert!(
        error.message.contains("aggregate input allowance"),
        "{error:?}"
    );
    case.options.limits = d::Limits::default();
    // Leave exactly one byte after all typed reads: the original plate ceiling
    // cannot be refreshed when entering FS01 validation. Request byte length
    // itself includes the spelling of the new cap, so solve that tiny fixed point.
    let children = file_bytes - fs::metadata(&case.options.request).unwrap().len();
    for _ in 0..4 {
        case.request["resources"]["max_input_bytes"] =
            json!(fs::metadata(&case.options.request).unwrap().len() + children + 1);
        case.save();
    }
    assert_eq!(
        case.request["resources"]["max_input_bytes"]
            .as_u64()
            .unwrap(),
        fs::metadata(&case.options.request).unwrap().len() + children + 1
    );
    let error = case.reject("resource_budget", 1);
    assert!(
        error.message.contains("reserved document bytes"),
        "{error:?}"
    );
    case.request = original.clone();
    // A genuinely freshly frozen complete child can fit FS01's small documents
    // while its full frozen JSON + typed parser cannot fit this original cap.
    let mut declaration = case.small.request().declaration().clone();
    declaration.resources.memory_bytes = 256 * 1024;
    let child = m::freeze(&case.small_dir.0, declaration).unwrap();
    child.verify().unwrap();
    let path = case.dir.0.join("small-parser-cap.json");
    write(&path, &child);
    assert!(
        fs::metadata(&path).unwrap().len() < child.request().declaration().resources.memory_bytes
    );
    case.request["sources"]["short_part"] = json!(evidence::artifact(&path).unwrap());
    let error = case.reject("resource_budget", 1);
    assert!(
        error
            .message
            .contains("Original child cannot admit parser reservation"),
        "{error:?}"
    );
    case.request = original;
    let mut declaration = case.small.request().declaration().clone();
    declaration.resources.max_input_bytes = 1024 * 1024;
    let child = m::freeze(&case.small_dir.0, declaration).unwrap();
    child.verify().unwrap();
    let mut bytes = serde_json::to_vec(&child).unwrap();
    bytes.resize(1024 * 1024 + 1, b' ');
    let path = case.dir.0.join("complete-padded-child.json");
    fs::write(&path, bytes).unwrap();
    case.request["sources"]["short_part"] = json!(evidence::artifact(&path).unwrap());
    let error = case.reject("resource_budget", 1);
    assert!(
        error.message.contains("original input/memory allowance"),
        "{error:?}"
    );
}

#[test]
fn aliases_are_explicit_and_request_cannot_supply_internal_identity_or_target() {
    let mut case = Case::new();
    let original = case.request.clone();
    for (field, value, code) in [
        ("source", json!("missing"), "plate_source_alias"),
        (
            "target_sha256",
            json!("0".repeat(64)),
            "invalid_plate_request",
        ),
        (
            "source_sha256",
            json!("0".repeat(64)),
            "invalid_plate_request",
        ),
    ] {
        case.request = original.clone();
        case.request["instances"][0][field] = value;
        case.reject(code, 2);
    }
    case.request = original.clone();
    case.request["sources"]["unused"] = case.request["sources"]["short_part"].clone();
    case.reject("plate_source_alias", 2);
    case.request = original.clone();
    case.request["instances"][1]["id"] = json!("small");
    case.reject("plate_source_alias", 2);
    case.request = original;
    let text = serde_json::to_string(&case.request).unwrap();
    let alias = serde_json::to_string(&case.request["sources"]["short_part"]).unwrap();
    let duplicate = text.replacen(
        "\"sources\":{",
        &format!("\"sources\":{{\"short_part\":{alias},"),
        1,
    );
    assert_ne!(duplicate, text);
    fs::write(&case.options.request, duplicate).unwrap();
    let error = run(&case.options).unwrap_err();
    assert_eq!(error.code, "invalid_plate_request");
    assert!(error.message.contains("Duplicate source alias"));
    assert!(!case.options.output.exists());
}

fn cli(args: &[String]) -> (i32, Value) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "0")
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let code = output.status.code().unwrap();
    assert_eq!(value["schema"], "3dp/1");
    assert_eq!(value["contract_version"], "1.1");
    assert_eq!(value["ok"], code == 0);
    assert!(value["meta"].is_object());
    assert!(value["warnings"].is_array());
    assert!(value.get("errors").is_none());
    if code != 0 {
        assert!(value["error"].is_object());
        assert!(value["recovery"].is_array());
        assert!(!value["recovery"].as_array().unwrap().is_empty());
    }
    (code, value)
}
#[test]
fn exact_cli_draft_freezes_complete_alias_request_and_exposes_actionable_contract() {
    let case = Case::new();
    let args = vec![
        "plate-plan".into(),
        "--request".into(),
        case.options.request.display().to_string(),
        "--output".into(),
        case.options.output.display().to_string(),
    ];
    let (code, value) = cli(&args);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["command"], "plate-plan");
    assert_eq!(value["selection_eligible"], false);
    let actual = reopen(
        &case.options.output,
        &case.small.request().declaration().resources,
    );
    assert_eq!(value["candidate_sha256"], actual.candidate_sha256());
    assert_eq!(value["targets"]["small"], case.small.plan().target_sha256());
    let frozen_bytes = fs::read(&case.options.output).unwrap();
    let (code, error) = cli(&args);
    assert_eq!(code, 5);
    assert_eq!(error["error"]["code"], "publication_conflict");
    assert!(error.get("output").is_none());
    assert!(
        error["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("Inspect the existing output")
    );
    assert!(
        error["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("new output path")
    );
    assert_eq!(fs::read(&case.options.output).unwrap(), frozen_bytes);
    let (code, help) = cli(&["help".into(), "plate-plan".into()]);
    assert_eq!(code, 0);
    assert_eq!(help["plate_contract"], plate::io::contract());
    let (code, caps) = cli(&["capabilities".into()]);
    assert_eq!(code, 0);
    assert_eq!(caps["native_plate"], plate::io::contract());
    assert_eq!(caps["native_slice"]["plate"]["planner"], "plate-plan");
    assert!(
        caps["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "plate-plan")
    );
    let resources = case.dir.0.join("caller-resources.json");
    write(
        &resources,
        &n::ReaderResources {
            memory_bytes: 1024,
            wall_time_seconds: 120,
        },
    );
    let limits = case.dir.0.join("caller-limits.json");
    write(&limits, &d::Limits::default());
    let mut capped = args.clone();
    *capped.last_mut().unwrap() = case.dir.0.join("refused.json").display().to_string();
    capped.extend([
        "--resources".into(),
        resources.display().to_string(),
        "--limits".into(),
        limits.display().to_string(),
    ]);
    let (code, error) = cli(&capped);
    assert_eq!(code, 1);
    assert_eq!(error["error"]["code"], "resource_budget");
    assert!(error.get("output").is_none());
    assert!(!case.dir.0.join("refused.json").exists());
}

// Separate accepted-review followup; all preceding tests remain unchanged.
mod workflow_followup {
    use super::*;
    use threedp_rs::{lowering as l, native_schedule as ns};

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

    fn load_value(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }
    fn assert_package_plate(binding: &Value, frozen: &plate::FrozenPlate, planned: &Value) {
        assert_eq!(binding["owner_instance"], "small");
        assert_eq!(binding["targets"], planned["targets"]);
        assert_eq!(binding["targets"].as_object().unwrap().len(), 2);
        assert_eq!(binding["assemblies"].as_object().unwrap().len(), 2);
        assert_eq!(binding["source_caps"].as_object().unwrap().len(), 2);
        for instance in &frozen.request().instances {
            let key = &instance.source_sha256;
            let original = &frozen.request().sources[key].frozen;
            assert_eq!(planned["sources"][&instance.id]["catalog_sha256"], *key);
            assert_eq!(
                planned["sources"][&instance.id]["request_sha256"],
                original.request_sha256()
            );
            assert_eq!(
                planned["sources"][&instance.id]["plan_sha256"],
                original.plan_sha256()
            );
            assert_eq!(
                planned["sources"][&instance.id]["candidate_sha256"],
                original.candidate_sha256()
            );
            assert_eq!(
                binding["targets"][&instance.id],
                original.plan().target_sha256()
            );
            assert_eq!(
                binding["assemblies"][&instance.id],
                json!(instance.assembly)
            );
            assert_eq!(
                binding["source_caps"][key],
                json!(original.request().declaration().resources)
            );
        }
    }

    #[test]
    fn actual_plate_plan_output_reaches_complete_unqualified_native_package_and_replay() {
        let case = Case::new();
        let (code, planned) = cli(&[
            "plate-plan".into(),
            "--request".into(),
            case.options.request.display().to_string(),
            "--output".into(),
            case.options.output.display().to_string(),
        ]);
        assert_eq!(code, 0, "{planned}");
        assert_eq!(planned["selection_eligible"], false);
        let artifact: evidence::Artifact = serde_json::from_value(planned["plan"].clone()).unwrap();
        assert_eq!(artifact, evidence::artifact(&case.options.output).unwrap());
        let plan_bytes = fs::read(&artifact.path).unwrap();
        let frozen: plate::FrozenPlate = serde_json::from_slice(&plan_bytes).unwrap();
        assert_eq!(frozen.request().sources.len(), 2);
        assert_eq!(frozen.request().instances.len(), 2);
        assert_eq!(
            frozen.request().resources,
            case.small.request().declaration().resources
        );
        assert_eq!(
            frozen.request().resources.memory_bytes,
            2 * 1024 * 1024 * 1024
        );
        assert_eq!(frozen.request().resources.wall_time_seconds, 120);
        assert_eq!(frozen.request().resources.max_input_bytes, 16 * 1024 * 1024);
        assert_eq!(frozen.request().resources.max_candidates, 3);
        for (id, original) in [("small", &case.small), ("large", &case.large)] {
            let key = planned["sources"][id]["catalog_sha256"].as_str().unwrap();
            assert_eq!(&frozen.request().sources[key].frozen, original);
            assert_eq!(
                frozen.finished_target(id).unwrap(),
                &original.request().declaration().finished_target
            );
        }
        let policy_path = case.dir.0.join("native-policy.json");
        write(&policy_path, &policy());
        // Pass the ACTUAL returned Artifact path unchanged. No hand-built plate,
        // reserialization, cached trusted object, or direct compose shortcut.
        let (code, published) = cli(&[
            "slice-native".into(),
            case.small_dir.0.display().to_string(),
            "--plan".into(),
            artifact.path.display().to_string(),
            "--policy".into(),
            policy_path.display().to_string(),
            "--reference-gcode".into(),
            root()
                .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode")
                .display()
                .to_string(),
            "--plate-owner".into(),
            "small".into(),
        ]);
        assert_eq!(code, 1, "{published}");
        assert_eq!(published["command"], "slice-native");
        assert_eq!(published["error"]["code"], "native_gates_pending");
        assert_eq!(published["pipeline_completed"], true);
        assert_eq!(published["selection_eligible"], false);
        assert!(!published["gates"].as_array().unwrap().is_empty());
        assert_eq!(published["request_sha256"], planned["request_sha256"]);
        assert_eq!(published["candidate_sha256"], planned["candidate_sha256"]);
        assert_package_plate(&published["plate"], &frozen, &planned);
        let directory = PathBuf::from(published["attempt"].as_str().unwrap());
        assert_eq!(directory.parent().unwrap(), case.small_dir.0.join("print"));
        assert_eq!(
            load_value(&directory.join("result.json"))["state"],
            "needs_attention"
        );
        assert_eq!(
            fs::read(directory.join("frozen-plan.json")).unwrap(),
            plan_bytes
        );
        let package: evidence::Artifact =
            serde_json::from_value(published["native_package"].clone()).unwrap();
        assert_eq!(
            package,
            evidence::artifact(&directory.join("native-package.json")).unwrap()
        );
        let manifest = load_value(&package.path);
        assert_eq!(manifest["schema"], "3dp/native-route-package/2");
        assert_eq!(manifest["frozen_plan_sha256"], artifact.sha256);
        assert_eq!(manifest["gates"], published["gates"]);
        assert_package_plate(&manifest["plate"], &frozen, &planned);
        let execution: l::ExecutionPlan =
            serde_json::from_slice(&fs::read(directory.join("execution.json")).unwrap()).unwrap();
        let d::ScheduleSource::Native { intent } = &execution.schedule.source else {
            panic!("Actual CLI package lost its native source");
        };
        assert_eq!(
            intent.manufacturing,
            d::NativeManufacturingSource::Plate(frozen.clone())
        );
        assert_eq!(intent.objects.len(), 2);
        for (id, layers, original) in [("small", 2, &case.small), ("large", 4, &case.large)] {
            let prefix = format!("instance-{}", evidence::digest_bytes(id.as_bytes()));
            let sections = load_value(&directory.join(prefix).join("sections.json"));
            assert_eq!(sections["slabs"].as_array().unwrap().len(), layers);
            let object_layers = sections["objects"][0].as_array().unwrap();
            assert_eq!(object_layers.len(), layers);
            assert!(
                object_layers
                    .iter()
                    .all(|s| !s["polygons"]["regions"].as_array().unwrap().is_empty())
            );
            let mesh = &original.request().declaration().objects[0]
                .geometry
                .artifact;
            let archived = &manifest["sources"][mesh.path.to_str().unwrap()];
            assert_eq!(archived["sha256"], mesh.sha256);
            assert_eq!(
                fs::read(directory.join(archived["path"].as_str().unwrap())).unwrap(),
                fs::read(&mesh.path).unwrap()
            );
        }
        let gcode: evidence::Artifact = serde_json::from_value(published["gcode"].clone()).unwrap();
        assert_eq!(
            gcode,
            evidence::artifact(&directory.join("native.gcode")).unwrap()
        );
        assert!(fs::metadata(&gcode.path).unwrap().len() > 0);
        let relocated = Temp::new();
        copy(&directory, &relocated.0);
        let small_hidden = case.small_dir.0.with_extension("hidden");
        let large_hidden = case._large_dir.0.with_extension("hidden");
        fs::rename(&case.small_dir.0, &small_hidden).unwrap();
        fs::rename(&case._large_dir.0, &large_hidden).unwrap();
        let replayed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert!(!case.small_dir.0.exists() && !case._large_dir.0.exists());
            cli(&[
                "native-package".into(),
                relocated.0.display().to_string(),
                "--sha256".into(),
                package.sha256.clone(),
            ])
        }));
        fs::rename(&small_hidden, &case.small_dir.0).unwrap();
        fs::rename(&large_hidden, &case._large_dir.0).unwrap();
        let (code, replayed) = match replayed {
            Ok(value) => value,
            Err(error) => std::panic::resume_unwind(error),
        };
        assert_eq!(code, 0, "{replayed}");
        assert_eq!(replayed["command"], "native-package");
        let inspected = &replayed["native_package"];
        assert_eq!(inspected["byte_integrity_verified"], true);
        assert_eq!(inspected["semantic_replay_verified"], true);
        assert_eq!(inspected["pipeline_completed"], true);
        assert_eq!(inspected["selection_eligible"], false);
        assert!(inspected.get("target_sha256").is_none());
        assert_eq!(inspected["package_sha256"], package.sha256);
        assert_eq!(inspected["request_sha256"], planned["request_sha256"]);
        assert_eq!(inspected["candidate_sha256"], planned["candidate_sha256"]);
        assert_eq!(inspected["gates"], published["gates"]);
        assert_package_plate(&inspected["plate"], &frozen, &planned);
        assert_eq!(fs::read(&artifact.path).unwrap(), plan_bytes);
        assert_eq!(package, evidence::artifact(&package.path).unwrap());
    }

    #[test]
    fn same_source_aliases_share_catalogue_preserve_instances_and_charge_each_read() {
        let mut case = Case::new();
        case.request["sources"]["tall_part"] = case.request["sources"]["short_part"].clone();
        case.save();
        let payload = run(&case.options).unwrap();
        assert_payload(&payload);
        let frozen = reopen(
            &case.options.output,
            &case.small.request().declaration().resources,
        );
        assert_eq!(frozen.request().sources.len(), 1);
        assert_eq!(frozen.request().instances.len(), 2);
        let key = m::canonical_hash(&case.small).unwrap();
        assert_eq!(frozen.request().sources[&key].frozen, case.small);
        assert_eq!(payload["sources"].as_object().unwrap().len(), 2);
        let actual = evidence::artifact(&case.dir.0.join("small.json")).unwrap();
        for (id, alias) in [("small", "short_part"), ("large", "tall_part")] {
            let row = &payload["sources"][id];
            assert_eq!(row["alias"], alias);
            assert_eq!(row["artifact"], json!(actual));
            assert_eq!(row["catalog_sha256"], key);
            assert_eq!(row["request_sha256"], case.small.request_sha256());
            assert_eq!(row["plan_sha256"], case.small.plan_sha256());
            assert_eq!(row["candidate_sha256"], case.small.candidate_sha256());
            assert_eq!(payload["targets"][id], case.small.plan().target_sha256());
            let instance = frozen
                .request()
                .instances
                .iter()
                .find(|i| i.id == id)
                .unwrap();
            let supplied = case.request["instances"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == id)
                .unwrap();
            assert_eq!(instance.source_sha256, key);
            assert_eq!(json!(instance.placement.allowed), supplied["allowed"]);
            assert_eq!(json!(instance.assembly), supplied["assembly"]);
            assert_eq!(instance.choice_index, 0);
            assert_eq!(
                frozen.finished_target(id).unwrap(),
                &case.small.request().declaration().finished_target
            );
        }
        assert_ne!(
            payload["sources"]["small"]["placed_candidate_sha256"],
            payload["sources"]["large"]["placed_candidate_sha256"]
        );
        let accepted_bytes = fs::read(&case.options.output).unwrap();
        let request_bytes = fs::metadata(&case.options.request).unwrap().len();
        let source_bytes = fs::metadata(&actual.path).unwrap().len();
        // Same file is really read twice; catalog coalescing supplies no input credit.
        case.options.limits.max_input_bytes = request_bytes + 2 * source_bytes - 1;
        assert!(case.options.limits.max_input_bytes > request_bytes + source_bytes);
        case.options.output = case.dir.0.join("same-source-capped.json");
        let error = case.reject("resource_budget", 1);
        assert!(
            error.message.contains("aggregate input allowance"),
            "{error:?}"
        );
        assert_eq!(
            fs::read(case.dir.0.join("plate.json")).unwrap(),
            accepted_bytes
        );
    }

    #[test]
    fn output_document_cap_admits_each_complete_input_but_refuses_larger_serialized_plate() {
        let mut case = Case::new();
        let positive = run(&case.options).unwrap();
        assert_payload(&positive);
        let accepted_bytes = fs::read(&case.options.output).unwrap();
        let frozen = reopen(
            &case.options.output,
            &case.small.request().declaration().resources,
        );
        assert_eq!(frozen.request().sources.len(), 2);
        let inputs = [
            fs::metadata(&case.options.request).unwrap().len(),
            fs::metadata(case.dir.0.join("small.json")).unwrap().len(),
            fs::metadata(case.dir.0.join("large.json")).unwrap().len(),
        ];
        let cap = inputs.into_iter().max().unwrap() + 1;
        assert!(inputs.into_iter().all(|n| n < cap));
        assert!(cap < accepted_bytes.len() as u64);
        let original_request = fs::read(&case.options.request).unwrap();
        case.options.limits.max_document_bytes = cap;
        case.options.output = case.dir.0.join("output-doc-capped.json");
        let error = case.reject("resource_budget", 1);
        assert_eq!(
            error.message,
            "Frozen plate exceeds output document allowance"
        );
        assert!(error.attempt.is_none());
        assert_eq!(fs::read(&case.options.request).unwrap(), original_request);
        assert_eq!(
            fs::read(case.dir.0.join("plate.json")).unwrap(),
            accepted_bytes
        );
    }
}
