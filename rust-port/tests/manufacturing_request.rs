//! Software contract tests: real filesystem artifacts and existing document/job
//! loaders. These tests make no CAD-validation, slicing, or physical-print claim.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use threedp_rs::{brief, docs_brief, docs_cad, evidence, jobs, manufacturing::*, recipe};

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs01-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn put(root: &Path, path: &str, value: &Value) -> evidence::Artifact {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    evidence::artifact(&path).unwrap()
}
fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}
fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example")
}
fn declaration(root: &Path) -> PlanRequest {
    serde_json::from_slice(&fs::read(root.join("request.json")).unwrap()).unwrap()
}
fn engineered() -> (Workspace, PathBuf, PlanRequest) {
    let temp = Workspace::new();
    // Exercise the actual project initializer rather than inventing a layout.
    let initialized = brief::init(&brief::InitOptions {
        name: "opening-fit".into(),
        intent: "Preserve the sliding-fit opening.".into(),
        refs: vec![],
        route: "parametric".into(),
        base: temp.0.clone(),
    })
    .unwrap();
    let project = PathBuf::from(initialized["project"].as_str().unwrap());
    copy_tree(&example(), &project);
    // Existing validators accept these documents. Unqualified geometry remains
    // unqualified: no mocked engine or fabricated passing check is introduced.
    docs_brief::validate(&project.join("brief/brief.md"), true).unwrap();
    let cad = docs_cad::validate(&project.join("cad/opening.cad-part.json"), true).unwrap();
    assert!(
        cad.gates
            .iter()
            .any(|g| g["id"] == "validity_gate_passed" && g["ok"] == false)
    );
    let request = declaration(&project);
    (temp, project, request)
}
fn artwork() -> (Workspace, PlanRequest) {
    let temp = Workspace::new();
    copy_tree(&example(), &temp.0);
    let root = &temp.0;
    fs::create_dir(root.join("inputs")).unwrap();
    fs::copy(root.join("cad/opening.stl"), root.join("inputs/source.stl")).unwrap();
    let source = evidence::artifact(&root.join("inputs/source.stl")).unwrap();
    let profile = evidence::artifact(&root.join("profile.json")).unwrap();
    image::RgbImage::from_pixel(1, 1, image::Rgb([255, 255, 255]))
        .save(root.join("reference.png"))
        .unwrap();
    let reference = evidence::artifact(&root.join("reference.png")).unwrap();
    let recipe_doc = json!({"schema":"3dp/recipe/1","name":"protected-opening",
        "references":[{"name":"nominal","direction":"-Y","image":reference}],
        "size":{"height_mm":2.0,"tolerance_mm":0.2},
        "construction":{"kind":"solid","components":"preserve","cavities":"preserve","openings":"preserve"},
        "materials":[{"name":"example-polymer","display_rgb":"#ffffff"}],"regions":[],
        "protected_features":[{"name":"opening","kind":"opening","intent":"Preserve the four millimetre centre opening."}],
        "bed":{"floor_cut_mm":0},"repair":{"dilation_mm":0,"smooth_mm":0,"pitch_mm":0.1,"closing_steps":0,"remesh_mm":null,"rescale_input":false},
        "text":[],"process":{"nozzle_mm":0.4,"printer_profile":profile,"process_profile":profile},
        "filaments":{"example":profile},"output":{"mode":"mapped","material_to_filament":{"example-polymer":"example"}},
        "budgets":{"max_iterations":1,"max_generations":0,"timeout_s":60,"memory_gib":1,"disk_gib":1}});
    let recipe_artifact = put(root, "recipe.json", &recipe_doc);
    recipe::load(&recipe_artifact.path).unwrap();
    let job = put(
        root,
        "job.json",
        &json!({"schema":"3dp/job/1","units":"mm","up":"Z","height_mm":2.0,
        "palette":"example-polymer:#ffffff","source":source,"colour_source":source,"references":{},"recipe":recipe_artifact}),
    );
    let lock = evidence::JobLock::acquire(root).unwrap();
    let attempt = evidence::Attempt::begin(root, "import", json!({"source":source})).unwrap();
    let result = attempt.path.join("result.json");
    let mesh_path = attempt.path.join("normalized.stl");
    fs::copy(&source.path, &mesh_path).unwrap();
    let mesh = evidence::artifact(&mesh_path).unwrap();
    attempt.run(|_, record| {
        record["candidate"] = json!({"id":record["attempt"],"mesh":mesh,"source_matrix":IDENTITY,"checks_passed":false});
        record["ok"] = json!(false); // topology/intersection qualification was not run
        Ok(())
    }).unwrap();
    drop(lock);
    jobs::load(root).unwrap();
    let mut request = declaration(root);
    request.source = WorkspaceSource::Artwork {
        job,
        candidate_record: evidence::artifact(&result).unwrap(),
        source_to_nominal: IDENTITY,
    };
    request.objects[0].geometry.artifact = mesh.clone();
    if let FeatureMapping::Direct { geometry, .. } = &mut request.features[0].mapping {
        geometry.artifact = mesh;
    }
    request.requirements = vec![request.requirements[2].clone()];
    request.requirements[0].origin.document = recipe_artifact;
    request.requirements[0].origin.pointer = "/protected_features/0/intent".into();
    (temp, request)
}

fn add_pin(root: &Path, request: &mut PlanRequest) {
    // A separate actual tetrahedron mesh; never unioned into the ring.
    fs::write(root.join("pin.stl"), "solid pin\nfacet normal 0 0 -1\nouter loop\nvertex 0 0 0\nvertex 0 1 0\nvertex 1 0 0\nendloop\nendfacet\nfacet normal 0 -1 0\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 0 1\nendloop\nendfacet\nfacet normal -1 0 0\nouter loop\nvertex 0 0 0\nvertex 0 0 1\nvertex 0 1 0\nendloop\nendfacet\nfacet normal 1 1 1\nouter loop\nvertex 1 0 0\nvertex 0 1 0\nvertex 0 0 1\nendloop\nendfacet\nendsolid pin\n").unwrap();
    let mut geometry = request.objects[0].geometry.clone();
    geometry.artifact = evidence::artifact(&root.join("pin.stl")).unwrap();
    request.objects.push(ManufacturingObject {
        id: "pin".into(),
        instance_id: "pin-1".into(),
        role: ObjectRole::SacrificialPin,
        geometry: geometry.clone(),
        material_id: request.material.id.clone(),
        pin_contacts: vec![PinContact {
            model_feature: "opening".into(),
            pin_feature: "pin-tip".into(),
            gap_mm: 0.2,
            removal_stage: AcceptanceStage::AfterRemoval,
        }],
    });
    request.features.push(Feature {
        id: "pin-tip".into(),
        object_id: "pin".into(),
        description: "Sacrificial contact tip".into(),
        lineage: vec!["designed-pin".into()],
        mapping: FeatureMapping::Direct {
            geometry,
            selector: Selector::Bounds {
                min_mm: [0.0, 0.0, 0.5],
                max_mm: [0.5, 0.5, 1.0],
            },
        },
    });
}

#[test]
fn real_layout_adapters_preserve_equivalent_fit_and_protected_opening_intent() {
    let (_keep, project, engineered_request) = engineered();
    let (artwork, artwork_request) = artwork();
    let fit = freeze(&project, engineered_request).unwrap();
    let art = freeze(&artwork.0, artwork_request).unwrap();
    assert_eq!(
        fit.request().source_binding().layout,
        WorkspaceKind::Engineered
    );
    assert_eq!(
        art.request().source_binding().layout,
        WorkspaceKind::Artwork
    );
    let a = &fit.request().declaration().requirements[2];
    assert_eq!(
        fit.request().declaration().requirements[0].criterion,
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 4.2
        }
    );
    let b = &art.request().declaration().requirements[0];
    assert_eq!(
        (&a.class, &a.criterion, &a.stage, &a.feature_ids),
        (&b.class, &b.criterion, &b.stage, &b.feature_ids)
    );
    assert_ne!(a.origin.document, b.origin.document);
    assert!(fit.request().unresolved().is_empty());
    assert!(art.request().unresolved().is_empty());
    for plan in [fit, art] {
        assert_eq!(
            plan.request()
                .source_binding()
                .declared_geometry_checks_passed,
            Some(false)
        );
        assert_eq!(
            plan.request().declaration().objects[0].geometry.artifact,
            plan.request().source_binding().accepted_nominal
        );
    }
}

#[test]
fn compact_example_is_consumed_by_run_and_reopens_with_no_envelope_key_collision() {
    let (_keep, project, _) = engineered();
    let before = fs::read(project.join("cad/opening.stl")).unwrap();
    let payload = run(&PlanOptions {
        workspace: project.clone(),
        request: project.join("request.json"),
    })
    .unwrap();
    for reserved in [
        "schema",
        "contract_version",
        "command",
        "ok",
        "meta",
        "warnings",
        "error",
        "recovery",
    ] {
        assert!(!payload.contains_key(reserved));
    }
    assert_eq!(payload["state"], "frozen");
    let path = Path::new(payload["plan_file"]["path"].as_str().unwrap());
    assert!(path.starts_with(project.join("print/plans/0001-slice-plan")));
    let roundtrip = FrozenPlan::read(path).unwrap();
    assert_eq!(roundtrip.plan_sha256(), payload["plan_sha256"]);
    assert_eq!(fs::read(project.join("cad/opening.stl")).unwrap(), before);
}

#[test]
fn roundtrip_preserves_roles_contacts_stages_requirements_and_target_independence() {
    let (_keep, project, mut request) = engineered();
    add_pin(&project, &mut request);
    request.finished_target.geometry.source_to_part[0][3] = 0.1;
    let plan = freeze(&project, request.clone()).unwrap();
    let output = project.join("frozen.json");
    plan.publish(&output).unwrap();
    let loaded = FrozenPlan::read(&output).unwrap();
    assert_eq!(loaded, plan);
    assert_eq!(
        loaded.request().declaration().requirements,
        plan.request().declaration().requirements
    );
    assert_eq!(
        loaded.candidate().objects()[1].role,
        ObjectRole::SacrificialPin
    );
    assert_eq!(loaded.candidate().objects()[1].pin_contacts[0].gap_mm, 0.2);
    assert_eq!(
        loaded
            .request()
            .declaration()
            .finished_target
            .acceptance_stage,
        AcceptanceStage::AfterRemoval
    );
    let target_identity = plan.plan().target_sha256().to_owned();
    request.objects[0].geometry.part_to_plate[0][3] = 10.0;
    if let FeatureMapping::Direct { geometry, .. } = &mut request.features[0].mapping {
        geometry.part_to_plate[0][3] = 10.0;
    }
    let oriented = freeze(&project, request).unwrap();
    assert_eq!(oriented.plan().target_sha256(), target_identity);
    assert_ne!(oriented.candidate_sha256(), plan.candidate_sha256());
    assert_eq!(
        oriented.request().mapped_bounds()[0].plate_corners_mm[0],
        [8.0, -2.0, 0.0]
    );
}

#[test]
fn unit_transform_stale_hash_and_lost_mapping_have_actionable_failures() {
    let (_keep, project, request) = engineered();
    let mut wrong = request.clone();
    wrong.objects[0].geometry.units = "inch".into();
    assert_eq!(freeze(&project, wrong).unwrap_err().code, "unit_mismatch");
    let mut wrong = request.clone();
    wrong.objects[0].geometry.part_to_plate[0][3] = 5.0;
    assert_eq!(
        freeze(&project, wrong).unwrap_err().code,
        "transform_mismatch"
    );
    let mut wrong = request.clone();
    wrong.features.clear();
    let failure = freeze(&project, wrong).unwrap_err();
    assert_eq!(
        (failure.code.as_str(), failure.exit_code),
        ("lost_mapping", 1)
    );
    assert!(!failure.hint.is_empty());
    let mut wrong = request.clone();
    wrong.objects[0].geometry.artifact.sha256 = "0".repeat(64);
    assert_eq!(freeze(&project, wrong).unwrap_err().code, "stale_source");
    let mut wrong = request.clone();
    wrong.objects[0].geometry.source_to_part[1] = [0.0; 4];
    assert_eq!(
        freeze(&project, wrong).unwrap_err().code,
        "transform_mismatch"
    );
    let (artwork, mut wrong) = artwork();
    if let WorkspaceSource::Artwork {
        source_to_nominal, ..
    } = &mut wrong.source
    {
        source_to_nominal[0][3] = 1.0;
    }
    assert_eq!(
        freeze(&artwork.0, wrong).unwrap_err().code,
        "transform_mismatch"
    );
}

#[test]
fn explicit_remesh_remains_unresolved_without_losing_semantics() {
    let (_keep, project, mut request) = engineered();
    let prior = evidence::artifact(&project.join("cad/opening.stl")).unwrap();
    request.features[0].mapping = FeatureMapping::UnresolvedRemesh {
        previous_geometry: prior,
        reason: "Topology changed; prior face indices do not transfer.".into(),
    };
    let plan = freeze(&project, request).unwrap();
    assert_eq!(plan.request().unresolved()[0].code, "unresolved_remesh");
    assert_eq!(
        plan.request().declaration().requirements[0].feature_ids,
        ["opening"]
    );
    let path = project.join("remesh.json");
    plan.publish(&path).unwrap();
    assert_eq!(
        FrozenPlan::read(&path).unwrap().request().unresolved(),
        plan.request().unresolved()
    );
}

#[test]
fn profile_layer_choices_change_identity_and_cannot_be_rehashed_only_in_candidate() {
    let (_keep, project, mut request) = engineered();
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    request.machine.profile =
        evidence::artifact(&repository.join("profiles/qidi-q2/machine-q2-0.4.json")).unwrap();
    request.process.profile =
        evidence::artifact(&repository.join("profiles/qidi-q2/process-0.16-optimal.json")).unwrap();
    let reference = |profile, pointer: &str| LayerValueRef {
        profile,
        pointer: pointer.into(),
    };
    request.layer_policy = Some(ProfileLayerPolicy {
        first_height: reference(LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: reference(LayerProfile::Process, "/layer_height"),
        minimum_height: reference(LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: reference(LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: true,
        thin_final_layer: ThinFinalLayer::Refuse,
    });
    let first = freeze(&project, request.clone()).unwrap();
    let saved = project.join("profile-layers.json");
    first.publish(&saved).unwrap();
    assert_eq!(FrozenPlan::read(&saved).unwrap(), first);
    request.layer_policy.as_mut().unwrap().thin_final_layer = ThinFinalLayer::MergePrevious;
    let merged = freeze(&project, request).unwrap();
    assert_ne!(first.request_sha256(), merged.request_sha256());
    assert_ne!(first.candidate_sha256(), merged.candidate_sha256());

    let mut forged = serde_json::to_value(&first).unwrap();
    forged["candidate"]["layer_policy"]["thin_final_layer"] = json!("merge_previous");
    forged["candidate_sha256"] = json!(canonical_hash(&forged["candidate"]).unwrap());
    let artifact = put(&project, "forged-layer-choice.json", &forged);
    assert_eq!(
        FrozenPlan::read(&artifact.path).unwrap_err().code,
        "spec_changed"
    );
}

#[test]
fn immutable_publication_locking_and_artwork_history_are_compatible() {
    let (workspace, request) = artwork();
    let input = put(
        &workspace.0,
        "plan-request.json",
        &serde_json::to_value(&request).unwrap(),
    );
    let options = PlanOptions {
        workspace: workspace.0.clone(),
        request: input.path,
    };
    let lock = evidence::JobLock::acquire(&workspace.0).unwrap();
    assert_eq!(run(&options).unwrap_err().code, "lock_held");
    drop(lock);
    let first = run(&options).unwrap();
    let second = run(&options).unwrap();
    assert_eq!(first["plan_sha256"], second["plan_sha256"]);
    assert_ne!(first["plan_file"]["path"], second["plan_file"]["path"]);
    let history = jobs::records(&workspace.0).unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[1]["command"], "slice-plan");
    assert_eq!(history[1]["state"], "completed");
    assert!(history[1].get("candidate").is_none());
    let path = Path::new(first["plan_file"]["path"].as_str().unwrap());
    let plan = FrozenPlan::read(path).unwrap();
    let original = fs::read(path).unwrap();
    assert_eq!(plan.publish(path).unwrap_err().code, "output_exists");
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn canonical_identity_ignores_object_key_order_and_numeric_spelling_but_not_intent() {
    let a: Value = serde_json::from_str(r#"{"z":-0.0,"nested":{"b":2,"a":1.0}}"#).unwrap();
    let b: Value = serde_json::from_str(r#"{"nested":{"a":1,"b":2.0},"z":0}"#).unwrap();
    assert_eq!(canonical_hash(&a).unwrap(), canonical_hash(&b).unwrap());
    let (_keep, project, request) = engineered();
    let first = freeze(&project, request.clone()).unwrap();
    let mut changed = request;
    changed.requirements[0].purpose =
        "Preserve this opening for a revised explicitly stated use".into();
    assert_ne!(
        freeze(&project, changed).unwrap().request_sha256(),
        first.request_sha256()
    );
    let before = serde_json::to_value(&first).unwrap();
    let output = put(
        &project,
        "generated-output.json",
        &json!({"real_bytes":"output identity test"}),
    );
    let result = CandidateResult::new(
        &first,
        vec![output],
        vec!["One trial was rejected; retained for search diagnostics.".into()],
    )
    .unwrap();
    let result = serde_json::to_value(result).unwrap();
    assert_eq!(result["plan_sha256"], first.plan_sha256());
    assert_eq!(result["candidate_sha256"], first.candidate_sha256());
    assert_eq!(serde_json::to_value(&first).unwrap(), before);
    let mut with_cycle = before;
    with_cycle["plan"]["result_sha256"] = json!(canonical_hash(&result).unwrap());
    assert!(serde_json::from_value::<FrozenPlan>(with_cycle).is_err());
}

fn rehash(plan: &mut Value) {
    plan["request_sha256"] = json!(canonical_hash(&plan["request"]).unwrap());
    plan["plan"]["request_sha256"] = plan["request_sha256"].clone();
    plan["plan"]["target_sha256"] =
        json!(canonical_hash(&plan["request"]["declaration"]["finished_target"]).unwrap());
    plan["plan_sha256"] = json!(canonical_hash(&plan["plan"]).unwrap());
    plan["candidate"]["plan_sha256"] = plan["plan_sha256"].clone();
    plan["candidate"]["target_sha256"] = plan["plan"]["target_sha256"].clone();
    plan["candidate_sha256"] = json!(canonical_hash(&plan["candidate"]).unwrap());
}

#[test]
fn reopening_rejects_semantically_invalid_even_consistently_rehashed_plans() {
    let (_keep, project, request) = engineered();
    let plan = freeze(&project, request).unwrap();
    let mut changed = serde_json::to_value(&plan).unwrap();
    changed["request"]["declaration"]["requirements"][0]["feature_ids"] = json!(["lost"]);
    rehash(&mut changed);
    let input = put(&project, "invalid-rehashed.json", &changed);
    assert_eq!(
        FrozenPlan::read(&input.path).unwrap_err().code,
        "lost_mapping"
    );
    let mut changed = serde_json::to_value(&plan).unwrap();
    changed["request"]["source_binding"]["declared_geometry_checks_passed"] = json!(true);
    rehash(&mut changed);
    let input = put(&project, "false-gate-rehashed.json", &changed);
    assert_eq!(
        FrozenPlan::read(&input.path).unwrap_err().code,
        "binding_changed"
    );
}

#[test]
fn budgets_reject_request_and_source_document_before_json_allocation() {
    let (_keep, project, mut request) = engineered();
    request.resources.max_input_bytes = 32;
    let input = put(
        &project,
        "small-budget.json",
        &serde_json::to_value(&request).unwrap(),
    );
    assert_eq!(
        run(&PlanOptions {
            workspace: project.clone(),
            request: input.path
        })
        .unwrap_err()
        .code,
        "resource_budget"
    );
    // The referenced oversized CAD record is invalid JSON. Budget rejection must
    // occur before parsing, not after materializing a Value or full document.
    let (_keep2, project2, mut request2) = engineered();
    let path = project2.join("cad/too-large.json");
    fs::write(&path, vec![b'x'; 2 * 1024 * 1024]).unwrap();
    if let WorkspaceSource::Engineered { cad, .. } = &mut request2.source {
        *cad = evidence::artifact(&path).unwrap();
    }
    let input = put(
        &project2,
        "oversized-reference.json",
        &serde_json::to_value(&request2).unwrap(),
    );
    assert_eq!(
        run(&PlanOptions {
            workspace: project2,
            request: input.path
        })
        .unwrap_err()
        .code,
        "resource_budget"
    );
}

#[test]
fn changed_brief_cad_and_mesh_invalidate_frozen_inputs() {
    for name in [
        "brief/brief.md",
        "cad/opening.cad-part.json",
        "cad/opening.stl",
    ] {
        let (_keep, project, request) = engineered();
        let plan = freeze(&project, request).unwrap();
        fs::write(project.join(name), b"changed bytes").unwrap();
        let failure = plan.verify().unwrap_err();
        assert_eq!(
            (failure.code.as_str(), failure.exit_code),
            ("stale_source", 5)
        );
    }
}

#[test]
fn unknown_dimension_does_not_become_numeric_and_pin_role_cannot_impersonate_model() {
    let (_keep, project, mut request) = engineered();
    let (_, mut brief) = threedp_rs::docs_input::read_one(&project.join("brief/brief.md")).unwrap();
    brief["interfaces"][0]["dims"]["clearance"]["value"] = Value::Null;
    brief["interfaces"][0]["dims"]["clearance"]["confidence"] = json!("unknown");
    let new_brief = put(&project, "brief/brief.json", &brief);
    let mut cad: Value =
        serde_json::from_slice(&fs::read(project.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    cad["brief"] = json!(new_brief);
    let new_cad = put(&project, "cad/revised.cad-part.json", &cad);
    request.source = WorkspaceSource::Engineered {
        brief: new_brief.clone(),
        cad: new_cad,
        export_index: 0,
    };
    request.requirements[0].origin.document = new_brief;
    assert_eq!(
        freeze(&project, request).unwrap_err().code,
        "unknown_dimension"
    );
    let (_keep2, project2, mut request2) = engineered();
    add_pin(&project2, &mut request2);
    request2.objects[1].pin_contacts[0].model_feature = "pin-tip".into();
    assert_eq!(
        freeze(&project2, request2).unwrap_err().code,
        "role_mismatch"
    );
}

#[test]
fn nonidentity_normalization_is_history_not_a_second_transform_on_current_mesh() {
    let (workspace, mut request) = artwork();
    let record = match &request.source {
        WorkspaceSource::Artwork {
            candidate_record, ..
        } => candidate_record.path.clone(),
        _ => unreachable!(),
    };
    // A real normalization: source is twice the current mesh's dimensions.
    let original = workspace.0.join("inputs/source.stl");
    let raw = fs::read_to_string(&original).unwrap();
    let expanded = raw
        .lines()
        .map(|line| {
            if let Some(vertices) = line.strip_prefix("vertex ") {
                let coordinates: Vec<_> = vertices
                    .split_whitespace()
                    .map(|n| n.parse::<f64>().unwrap() * 2.0)
                    .collect();
                format!(
                    "vertex {} {} {}",
                    coordinates[0], coordinates[1], coordinates[2]
                )
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&original, expanded).unwrap();
    let source = evidence::artifact(&original).unwrap();
    let mut job: Value =
        serde_json::from_slice(&fs::read(workspace.0.join("job.json")).unwrap()).unwrap();
    job["source"] = json!(source);
    job["colour_source"] = json!(source);
    let job = put(&workspace.0, "job.json", &job);
    let mut normalized: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    let mut matrix = IDENTITY;
    for axis in 0..3 {
        matrix[axis][axis] = 0.5;
    }
    normalized["candidate"]["source_matrix"] = json!(matrix);
    normalized["job_spec"] = json!(job);
    fs::write(&record, serde_json::to_vec(&normalized).unwrap()).unwrap();
    request.source = WorkspaceSource::Artwork {
        job,
        candidate_record: evidence::artifact(&record).unwrap(),
        source_to_nominal: matrix,
    };
    let plan = freeze(&workspace.0, request).unwrap();
    assert_eq!(plan.request().source_binding().source_to_nominal, matrix);
    assert_eq!(
        plan.candidate().objects()[0].geometry.source_to_part,
        IDENTITY
    );
    assert_eq!(
        plan.request().mapped_bounds()[0].plate_corners_mm[0],
        [-2.0, -2.0, 0.0]
    );
}

#[test]
fn impossible_face_indices_fail_for_ascii_and_binary_stl() {
    let (_keep, project, mut request) = engineered();
    if let FeatureMapping::Direct { selector, .. } = &mut request.features[0].mapping {
        *selector = Selector::Faces { indices: vec![31] };
    }
    assert!(freeze(&project, request.clone()).is_ok()); // the actual ring has 32 facets
    if let FeatureMapping::Direct { selector, .. } = &mut request.features[0].mapping {
        *selector = Selector::Faces { indices: vec![32] };
    }
    assert_eq!(
        freeze(&project, request.clone()).unwrap_err().code,
        "lost_mapping"
    );
    let mut binary = vec![0_u8; 84 + 50];
    binary[80..84].copy_from_slice(&1_u32.to_le_bytes());
    fs::write(project.join("cad/opening.stl"), binary).unwrap();
    let mesh = evidence::artifact(&project.join("cad/opening.stl")).unwrap();
    let mut cad: Value =
        serde_json::from_slice(&fs::read(project.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    cad["exports"][0]["file"] = json!(mesh);
    let cad = put(&project, "cad/opening.cad-part.json", &cad);
    if let WorkspaceSource::Engineered { cad: record, .. } = &mut request.source {
        *record = cad;
    }
    request.finished_target.geometry.artifact = mesh.clone();
    request.objects[0].geometry.artifact = mesh.clone();
    if let FeatureMapping::Direct { geometry, selector } = &mut request.features[0].mapping {
        geometry.artifact = mesh;
        *selector = Selector::Faces { indices: vec![1] };
    }
    assert_eq!(freeze(&project, request).unwrap_err().code, "lost_mapping");
}

#[test]
fn cad_report_for_different_export_is_rejected_before_claiming_geometry_checks() {
    let (_keep, project, mut request) = engineered();
    let report = put(
        &project,
        "cad/export-check.json",
        &json!({"ok":true,"source_sha256":"0".repeat(64),
        "intersections":{"status":"clear","complete":true},"gates":{"watertight":true,"outward_winding":true,
        "finite":true,"nondegenerate":true,"duplicate_faces":true,"self_intersections":true}}),
    );
    let mut cad: Value =
        serde_json::from_slice(&fs::read(project.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    cad["checks"]["export_check"] = json!(report);
    cad["checks"]["validate_passed"] = json!(true);
    let record = put(&project, "cad/opening.cad-part.json", &cad);
    if let WorkspaceSource::Engineered { cad, .. } = &mut request.source {
        *cad = record;
    }
    assert_eq!(
        freeze(&project, request).unwrap_err().code,
        "export_unclean"
    );
}

#[test]
fn every_source_citing_requirement_is_checked_even_after_a_valid_carrier() {
    let (_keep, project, request) = engineered();
    for wrong_feature in [false, true] {
        let mut changed = request.clone();
        let mut appended = changed.requirements[0].clone();
        appended.id = "appended-source-dimension".into();
        if wrong_feature {
            let mut feature = changed.features[0].clone();
            feature.id = "unrelated-feature".into();
            changed.features.push(feature);
            appended.feature_ids = vec!["unrelated-feature".into()];
        } else {
            appended.criterion = Criterion::Dimension {
                nominal_mm: 7.0,
                minimum_mm: 6.0,
                maximum_mm: 8.0,
            };
        }
        changed.requirements.push(appended);
        assert_eq!(
            freeze(&project, changed).unwrap_err().code,
            "requirement_mismatch"
        );
    }
    let (workspace, mut request) = artwork();
    let mut appended = request.requirements[0].clone();
    appended.id = "weakened-opening".into();
    appended.class = RequirementClass::AdvisoryPrediction;
    appended.criterion = Criterion::Qualitative {
        criterion: "Closing this opening is fine".into(),
    };
    request.requirements.push(appended);
    assert_eq!(
        freeze(&workspace.0, request).unwrap_err().code,
        "requirement_mismatch"
    );
}

#[test]
fn complete_fit_bounds_and_exact_brief_requirement_carrier_are_mandatory() {
    let (_keep, project, request) = engineered();
    let plan = freeze(&project, request.clone()).unwrap();
    assert_eq!(
        plan.request().declaration().requirements[0].criterion,
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 4.2
        }
    );
    let mut changed = request.clone();
    changed.requirements[0].criterion = Criterion::PreserveOpening {
        minimum_clearance_mm: 3.8,
    };
    assert_eq!(
        freeze(&project, changed).unwrap_err().code,
        "requirement_mismatch"
    );
    let mut changed = request.clone();
    changed.requirements.remove(1); // an equal ID on a numeric requirement is not its source text/kind
    changed.requirements[0].id = "clear-opening".into();
    assert_eq!(
        freeze(&project, changed).unwrap_err().code,
        "requirement_mismatch"
    );
    let mut changed = request;
    changed.requirements[1].criterion = Criterion::Qualitative {
        criterion: "The opening may close".into(),
    };
    assert_eq!(
        freeze(&project, changed).unwrap_err().code,
        "requirement_mismatch"
    );
}

#[test]
fn unstated_tolerance_roundtrips_as_nominal_only_and_needs_attention() {
    let (_keep, project, mut request) = engineered();
    let (_, mut brief) = threedp_rs::docs_input::read_one(&project.join("brief/brief.md")).unwrap();
    brief["interfaces"][0]["dims"]["clearance"]
        .as_object_mut()
        .unwrap()
        .remove("tolerance_mm");
    let old_brief = request.requirements[0].origin.document.clone();
    let new_brief = put(&project, "brief/nominal-only.json", &brief);
    let mut cad: Value =
        serde_json::from_slice(&fs::read(project.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    cad["brief"] = json!(new_brief);
    let new_cad = put(&project, "cad/nominal-only.cad-part.json", &cad);
    request.source = WorkspaceSource::Engineered {
        brief: new_brief.clone(),
        cad: new_cad,
        export_index: 0,
    };
    for requirement in &mut request.requirements {
        if requirement.origin.document == old_brief {
            requirement.origin.document = new_brief.clone();
        }
    }
    request.requirements.pop(); // no derived opening threshold without a declared tolerance
    request.requirements[0].criterion = Criterion::NominalDimension { nominal_mm: 4.0 };
    let input = put(
        &project,
        "nominal-only-request.json",
        &serde_json::to_value(&request).unwrap(),
    );
    let payload = run(&PlanOptions {
        workspace: project.clone(),
        request: input.path,
    })
    .unwrap();
    assert_eq!(payload["state"], "needs_attention");
    let plan = FrozenPlan::read(Path::new(payload["plan_file"]["path"].as_str().unwrap())).unwrap();
    assert_eq!(
        plan.request().declaration().requirements[0].criterion,
        Criterion::NominalDimension { nominal_mm: 4.0 }
    );
    assert!(
        plan.request()
            .unresolved()
            .iter()
            .any(|d| d.feature_id == "opening" && d.code == "tolerance_unspecified")
    );
    for criterion in [
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 4.0,
            maximum_mm: 4.0,
        },
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 4.2,
        },
    ] {
        let mut changed = request.clone();
        changed.requirements[0].criterion = criterion;
        assert_eq!(
            freeze(&project, changed).unwrap_err().code,
            "requirement_mismatch"
        );
    }
}

#[test]
fn supplemental_opening_uses_its_exact_dimension_not_another_interface_bound() {
    let (_keep, project, mut request) = engineered();
    let (_, mut brief) = threedp_rs::docs_input::read_one(&project.join("brief/brief.md")).unwrap();
    let mut height = brief["interfaces"][0]["dims"]["clearance"].clone();
    height["value"] = json!(8.0);
    height["tolerance_mm"] = json!(0.5);
    brief["interfaces"][0]["dims"]["height"] = height;
    let new_brief = put(&project, "brief/two-dimensions.json", &brief);
    let mut cad: Value =
        serde_json::from_slice(&fs::read(project.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    cad["brief"] = json!(new_brief);
    let new_cad = put(&project, "cad/two-dimensions.cad-part.json", &cad);
    request.source = WorkspaceSource::Engineered {
        brief: new_brief.clone(),
        cad: new_cad,
        export_index: 0,
    };
    for requirement in &mut request.requirements {
        requirement.origin.document = new_brief.clone();
    }
    let mut dimension = request.requirements[0].clone();
    dimension.id = "opening-height".into();
    dimension.origin.pointer = "/interfaces/0/dims/height".into();
    dimension.criterion = Criterion::Dimension {
        nominal_mm: 8.0,
        minimum_mm: 7.5,
        maximum_mm: 8.5,
    };
    request.requirements.push(dimension);
    let plan = freeze(&project, request.clone()).unwrap();
    let path = project.join("exact-opening-origin.json");
    plan.publish(&path).unwrap();
    assert_eq!(FrozenPlan::read(&path).unwrap(), plan);
    assert_eq!(
        plan.request().declaration().requirements[2].origin.pointer,
        "/interfaces/0/dims/clearance"
    );
    assert_eq!(
        plan.request().declaration().requirements[0].criterion,
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 4.2
        }
    );

    let mut wrong = request.clone();
    // 7.5 is an actual source lower bound, but for height, not clearance.
    wrong.requirements[2].criterion = Criterion::PreserveOpening {
        minimum_clearance_mm: 7.5,
    };
    assert_eq!(
        freeze(&project, wrong.clone()).unwrap_err().code,
        "requirement_mismatch"
    );
    wrong.requirements[2].origin.pointer = "/interfaces/0/dims/height".into();
    assert!(freeze(&project, wrong).is_ok());

    let mut ambiguous = request.clone();
    ambiguous.requirements[2].origin.pointer = "/interfaces/0".into();
    assert_eq!(
        freeze(&project, ambiguous).unwrap_err().code,
        "requirement_mismatch"
    );
    request.requirements.remove(0); // opening semantics cannot erase the full clearance interval
    assert_eq!(
        freeze(&project, request).unwrap_err().code,
        "requirement_mismatch"
    );
}
