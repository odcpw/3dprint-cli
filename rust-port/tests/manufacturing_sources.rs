//! Independent FS01 source-adapter regressions. Generated assets below are
//! explicitly constructed software meshes, not evidence of diffusion, faithful
//! source geometry, or physical qualification. The scene test uses real Blender
//! and the production scene lifecycle; it must fail if that engine is unavailable.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use threedp_rs::manufacturing::*;
use threedp_rs::{docs_brief, docs_cad, docs_input, evidence, jobs, recipe, scene};

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs01-sources-{}", uuid::Uuid::new_v4()));
        copy_tree(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example"),
            &path,
        );
        Self(path)
    }
    fn request(&self) -> PlanRequest {
        let mut request: PlanRequest =
            serde_json::from_slice(&fs::read(self.0.join("request.json")).unwrap()).unwrap();
        // R1 binds supplemental opening intent to the particular dimension,
        // alongside its mandatory full Dimension carrier. Artwork and scene
        // fixtures replace this origin with their own authoritative records.
        for requirement in &mut request.requirements {
            if requirement.feature_ids.iter().any(|id| id == "opening")
                && matches!(requirement.criterion, Criterion::PreserveOpening { .. })
            {
                requirement.origin.pointer = CLEARANCE_POINTER.into();
            }
        }
        request
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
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
fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn put(path: &Path, value: &Value) -> evidence::Artifact {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    evidence::write_json(path, value).unwrap();
    evidence::artifact(path).unwrap()
}
fn artifact(value: &Value) -> evidence::Artifact {
    serde_json::from_value(value.clone()).unwrap()
}
fn roundtrip(root: &Path, request: PlanRequest, name: &str) -> FrozenPlan {
    let plan = freeze(root, request).unwrap();
    let path = root.join(format!("{name}.json"));
    plan.publish(&path).unwrap();
    let reopened = FrozenPlan::read(&path).unwrap();
    assert_eq!(reopened, plan);
    reopened
}
fn assert_semantic_refusal(result: Result<FrozenPlan, ManufacturingFailure>) {
    let error = result.expect_err("changed source semantics must not freeze as accepted intent");
    assert!(matches!(error.exit_code, 1 | 2 | 5), "{error:?}");
    assert!(
        !error.code.is_empty() && !error.message.is_empty() && !error.hint.is_empty(),
        "{error:?}"
    );
    // All artifact identities remain valid in these cases. An I/O or stale-file
    // refusal would not exercise the planted semantic discrepancy.
    assert!(
        !matches!(
            error.code.as_str(),
            "os_error" | "missing_input" | "stale_source"
        ),
        "{error:?}"
    );
}
fn assert_missing_feature(result: Result<FrozenPlan, ManufacturingFailure>, missing: &str) {
    match result {
        Err(error) => {
            assert!(matches!(error.exit_code, 1 | 2 | 5), "{error:?}");
            assert!(
                !error.code.is_empty() && !error.message.is_empty() && !error.hint.is_empty(),
                "{error:?}"
            );
            assert!(
                !matches!(
                    error.code.as_str(),
                    "os_error" | "missing_input" | "stale_source"
                ),
                "{error:?}"
            );
        }
        Ok(plan) => {
            // FS01 permits an explicit unresolved mapping; silently omitting the
            // source-declared feature is the defect, regardless of error wording.
            let diagnostic = plan
                .request()
                .unresolved()
                .iter()
                .find(|d| d.feature_id == missing)
                .expect(
                    "a source feature omitted from the request must remain explicitly unresolved",
                );
            assert!(
                !diagnostic.code.is_empty()
                    && !diagnostic.message.is_empty()
                    && !diagnostic.hint.is_empty()
            );
        }
    }
}
fn replace_geometry(request: &mut PlanRequest, mesh: &evidence::Artifact) {
    request.finished_target.geometry.artifact = mesh.clone();
    request.objects[0].geometry.artifact = mesh.clone();
    for feature in &mut request.features {
        if let FeatureMapping::Direct { geometry, .. } = &mut feature.mapping {
            geometry.artifact = mesh.clone();
        }
    }
}
const CLEARANCE_POINTER: &str = "/interfaces/0/dims/clearance";

fn opening_requirement(request: &PlanRequest) -> &Requirement {
    request.requirements.iter().find(|requirement| {
        requirement.feature_ids.iter().any(|id| id == "opening")
            && matches!(requirement.criterion, Criterion::PreserveOpening { .. })
    }).expect("the example must carry the protected-opening requirement separately from its dimension")
}
fn dimension_requirement(request: &PlanRequest) -> &Requirement {
    request
        .requirements
        .iter()
        .find(|requirement| {
            requirement.origin.pointer == CLEARANCE_POINTER
                && requirement.feature_ids.iter().any(|id| id == "opening")
                && matches!(requirement.criterion, Criterion::Dimension { .. })
        })
        .expect("the example must retain both bounds of its declared source dimension")
}
fn requirement_mut<'a>(request: &'a mut PlanRequest, id: &str) -> &'a mut Requirement {
    request
        .requirements
        .iter_mut()
        .find(|requirement| requirement.id == id)
        .expect("the named requirement must remain in the request")
}
fn add_feature(request: &mut PlanRequest, id: &str, pointer: &str, criterion: Criterion) {
    let mut feature = request
        .features
        .iter()
        .find(|feature| feature.id == "opening")
        .unwrap()
        .clone();
    feature.id = id.into();
    feature.description = format!("Source-declared {id}");
    feature.lineage = vec![format!("source-{id}")];
    request.features.push(feature);
    let mut requirement = request
        .requirements
        .iter()
        .find(|requirement| requirement.feature_ids.iter().any(|id| id == "opening"))
        .unwrap()
        .clone();
    requirement.id = format!("preserve-{id}");
    requirement.feature_ids = vec![id.into()];
    requirement.origin.pointer = pointer.into();
    requirement.criterion = criterion;
    request.requirements.push(requirement);
}
fn omit_feature(request: &mut PlanRequest, id: &str) {
    request.features.retain(|feature| feature.id != id);
    request
        .requirements
        .retain(|r| !r.feature_ids.iter().any(|f| f == id));
    request
        .design_freedom
        .retain(|f| !f.feature_ids.iter().any(|name| name == id));
}

// A valid, unindexed GLB containing exactly the copied software ring's triangles.
// This avoids masquerading arbitrary bytes as an engine-produced mesh.
fn software_glb(stl: &Path, output: &Path) {
    let positions: Vec<[f32; 3]> = fs::read_to_string(stl)
        .unwrap()
        .lines()
        .filter_map(|line| line.trim().strip_prefix("vertex "))
        .map(|line| {
            let p: Vec<f32> = line
                .split_whitespace()
                .map(|v| v.parse().unwrap())
                .collect();
            [p[0], p[1], p[2]]
        })
        .collect();
    assert!(!positions.is_empty() && positions.len().is_multiple_of(3));
    let minimum: [f32; 3] =
        std::array::from_fn(|i| positions.iter().map(|p| p[i]).fold(f32::INFINITY, f32::min));
    let maximum: [f32; 3] = std::array::from_fn(|i| {
        positions
            .iter()
            .map(|p| p[i])
            .fold(f32::NEG_INFINITY, f32::max)
    });
    let data: Vec<u8> = positions
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let mut metadata = serde_json::to_vec(&json!({"asset":{"version":"2.0","generator":"FS01 explicitly constructed software fixture"},
        "scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0},"mode":4}]}],
        "buffers":[{"byteLength":data.len()}],
        "bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":data.len(),"target":34962}],
        "accessors":[{"bufferView":0,"componentType":5126,"count":positions.len(),"type":"VEC3","min":minimum,"max":maximum}]})).unwrap();
    while !metadata.len().is_multiple_of(4) {
        metadata.push(b' ');
    }
    let total = 12 + 8 + metadata.len() + 8 + data.len();
    let mut bytes = Vec::with_capacity(total);
    bytes.extend_from_slice(b"glTF");
    bytes.extend_from_slice(&2_u32.to_le_bytes());
    bytes.extend_from_slice(&(total as u32).to_le_bytes());
    bytes.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"JSON");
    bytes.extend(metadata);
    bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"BIN\0");
    bytes.extend(data);
    fs::write(output, bytes).unwrap();
}

struct Generated {
    workspace: Workspace,
    request: PlanRequest,
    source: evidence::Artifact,
    generation: evidence::Artifact,
    candidate_record: evidence::Artifact,
}
fn generated() -> Generated {
    let workspace = Workspace::new();
    let root = &workspace.0;
    fs::create_dir(root.join("inputs")).unwrap();
    let front = root.join("inputs/front.png");
    image::RgbImage::from_pixel(1, 1, image::Rgb([255, 255, 255]))
        .save(&front)
        .unwrap();
    let reference = evidence::artifact(&front).unwrap();
    let profile = evidence::artifact(&root.join("profile.json")).unwrap();
    let intent = json!({"schema":"3dp/recipe/1","name":"software-opening",
        "references":[{"name":"front","direction":"-Y","image":reference}],
        "size":{"height_mm":2.0,"tolerance_mm":0.2},
        "construction":{"kind":"solid","components":"preserve","cavities":"preserve","openings":"preserve"},
        "materials":[{"name":"example-polymer","display_rgb":"#FFFFFF"}],"regions":[],
        "protected_features":[{"name":"opening","kind":"opening","intent":"Preserve the centre opening."},
            {"name":"outline","kind":"geometry","intent":"Preserve the square outline."}],
        "bed":{"floor_cut_mm":0},"repair":{"dilation_mm":0,"smooth_mm":0,"pitch_mm":0.1,"closing_steps":0,"remesh_mm":null,"rescale_input":false},
        "text":[],"process":{"nozzle_mm":0.4,"printer_profile":profile,"process_profile":profile},
        "filaments":{"example":profile},"output":{"mode":"mapped","material_to_filament":{"example-polymer":"example"}},
        "budgets":{"max_iterations":2,"max_generations":2,"timeout_s":60,"memory_gib":1,"disk_gib":1}});
    let recipe_artifact = put(&root.join("recipe.json"), &intent);
    let (loaded, binding) = recipe::load(&recipe_artifact.path).unwrap();
    assert_eq!(binding, recipe_artifact);
    let references = recipe::reference_images(&loaded).unwrap();
    // Legacy generated-job format, intentionally no source or
    // colour_source here. Those only become available through an attempt.
    let job = put(
        &root.join("job.json"),
        &json!({"schema":"3dp/job/1","origin":"generation",
        "height_mm":loaded["size"]["height_mm"],"palette":"example-polymer:#FFFFFF",
        "references":references,"recipe":binding,"reference_sides":"anatomical","units":"mm","up":"Z"}),
    );
    let (candidate_record, source, generation, mesh) = generation_attempt(root);
    let (_, spec) = jobs::load(root).unwrap();
    assert!(spec.get("source").is_none());
    let history = jobs::records(root).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["state"], "completed");
    let effective = jobs::effective_spec(&spec, &history).unwrap();
    assert_eq!(artifact(&effective["source"]), source);
    assert_eq!(artifact(&effective["generation"]), generation);
    let mut request = workspace.request();
    replace_geometry(&mut request, &mesh);
    request.source = WorkspaceSource::Artwork {
        job,
        candidate_record: candidate_record.clone(),
        source_to_nominal: IDENTITY,
    };
    let mut opening = opening_requirement(&request).clone();
    opening.origin.document = recipe_artifact;
    opening.origin.pointer = "/protected_features/0/intent".into();
    // This fixture is an artwork job; engineered brief/dimension carriers in
    // the shared example do not apply to its different authoritative recipe.
    request.requirements = vec![opening];
    add_feature(
        &mut request,
        "outline",
        "/protected_features/1/intent",
        Criterion::Qualitative {
            criterion: "Preserve the square outline.".into(),
        },
    );
    Generated {
        workspace,
        request,
        source,
        generation,
        candidate_record,
    }
}
fn generation_attempt(
    root: &Path,
) -> (
    evidence::Artifact,
    evidence::Artifact,
    evidence::Artifact,
    evidence::Artifact,
) {
    let _lock = evidence::JobLock::acquire(root).unwrap();
    let attempt = evidence::Attempt::begin(root, "generate", json!({"recipe":evidence::artifact(&root.join("recipe.json")).unwrap(),"quality":"preview","seed":0})).unwrap();
    let directory = attempt.path.clone();
    let outputs = directory.join("outputs");
    fs::create_dir(&outputs).unwrap();
    for role in ["geometry", "vertexcolour", "textured"] {
        software_glb(
            &root.join("cad/opening.stl"),
            &outputs.join(format!("{role}_00001_.glb")),
        );
    }
    // Construct a legacy manifest from real, content-addressed fixture files.
    // This exercises source binding, not a live generation service.
    let source = evidence::artifact(&outputs.join("geometry_00001_.glb")).unwrap();
    let colour = evidence::artifact(&outputs.join("textured_00001_.glb")).unwrap();
    let output_artifacts: Vec<_> = ["geometry", "vertexcolour", "textured"].iter()
        .map(|role| evidence::artifact(&outputs.join(format!("{role}_00001_.glb"))).unwrap())
        .collect();
    let manifest = json!({"schema":"3dp/1","command":"generate","ok":true,
        "stage":"generated","reference_sides":"anatomical","outputs":output_artifacts});
    let provenance = put(&directory.join("generation.json"), &manifest);
    let geometry_output = json!(source);
    let generation_source = json!({"generation":provenance,"source":source,"source_provenance":geometry_output,"colour_source":colour});
    jobs::verify_dependencies(&generation_source).unwrap();
    fs::create_dir(directory.join("normalized")).unwrap();
    let normalized = directory.join("normalized/normalized.stl");
    fs::copy(root.join("cad/opening.stl"), &normalized).unwrap();
    let mesh = evidence::artifact(&normalized).unwrap();
    attempt.run(|_, record| {
        record["generation_source"] = generation_source;
        record["candidate"] = json!({"id":record["attempt"],"mesh":mesh,"source_matrix":IDENTITY,"checks_passed":false});
        record["ok"] = json!(true);
        Ok(())
    }).unwrap();
    (
        evidence::artifact(&directory.join("result.json")).unwrap(),
        source,
        provenance,
        mesh,
    )
}

#[test]
fn generated_job_without_direct_source_freezes_and_reopens_exact_attempt() {
    let generated = generated();
    let root = &generated.workspace.0;
    let job_before = fs::read(root.join("job.json")).unwrap();
    let candidate_before = fs::read(&generated.candidate_record.path).unwrap();
    let plan = roundtrip(root, generated.request.clone(), "generated-plan");
    let bound = plan.request().source_binding();
    assert_eq!(bound.layout, WorkspaceKind::Artwork);
    assert_eq!(bound.declared_geometry_checks_passed, Some(false));
    assert!(bound.records.contains(&generated.source));
    assert!(bound.records.contains(&generated.generation));
    assert!(bound.records.contains(&generated.candidate_record));
    assert_eq!(plan.request().declaration().requirements.len(), 2);
    assert!(plan.request().unresolved().is_empty());

    // A later generation must not make an explicitly selected earlier attempt
    // depend on the latest source returned for the job as a whole.
    let (_, later_source, _, _) = generation_attempt(root);
    let (_, spec) = jobs::load(root).unwrap();
    let effective = jobs::effective_spec(&spec, &jobs::records(root).unwrap()).unwrap();
    assert_eq!(artifact(&effective["source"]), later_source);
    assert_ne!(later_source.path, generated.source.path);
    assert_eq!(
        FrozenPlan::read(&root.join("generated-plan.json")).unwrap(),
        plan
    );
    assert_eq!(freeze(root, generated.request).unwrap(), plan);
    assert_eq!(fs::read(root.join("job.json")).unwrap(), job_before);
    assert_eq!(
        fs::read(&generated.candidate_record.path).unwrap(),
        candidate_before
    );
}

#[test]
fn changed_generation_owned_source_invalidates_previously_reopened_plan() {
    let generated = generated();
    let root = &generated.workspace.0;
    roundtrip(root, generated.request, "source-plan");
    let mut bytes = fs::read(&generated.source.path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&generated.source.path, bytes).unwrap();
    let error = FrozenPlan::read(&root.join("source-plan.json")).unwrap_err();
    assert_eq!(error.exit_code, 5, "{error:?}");
    assert!(!error.hint.is_empty(), "{error:?}");
}

#[test]
fn recipe_feature_omitted_with_all_request_references_is_not_silently_lost() {
    let generated = generated();
    let root = &generated.workspace.0;
    let positive = roundtrip(root, generated.request.clone(), "all-recipe-features");
    assert!(positive.request().unresolved().is_empty());
    let mut omitted = generated.request;
    omit_feature(&mut omitted, "outline");
    assert_eq!(omitted.requirements.len(), 1);
    assert_missing_feature(freeze(root, omitted), "outline");
}

#[test]
fn protected_recipe_opening_cannot_be_demoted_to_advisory_prose() {
    let generated = generated();
    let root = &generated.workspace.0;
    roundtrip(root, generated.request.clone(), "protected-opening");
    let mut demoted = generated.request;
    let opening_id = opening_requirement(&demoted).id.clone();
    let opening = requirement_mut(&mut demoted, &opening_id);
    opening.class = RequirementClass::AdvisoryPrediction;
    opening.criterion = Criterion::Qualitative {
        criterion: "An opening would be nice.".into(),
    };
    assert_semantic_refusal(freeze(root, demoted));
}

fn brief_document(root: &Path) -> Value {
    docs_input::read_one(&root.join("brief/brief.md"))
        .unwrap()
        .1
}
fn rebind_brief(root: &Path, request: &mut PlanRequest, brief: &Value) {
    let brief = put(&root.join("brief/source-intent.json"), brief);
    let mut cad = read(&root.join("cad/opening.cad-part.json"));
    cad["brief"] = json!(brief);
    let cad = put(&root.join("cad/source-intent.cad-part.json"), &cad);
    docs_brief::validate(&brief.path, true).unwrap();
    docs_cad::validate(&cad.path, true).unwrap();
    request.source = WorkspaceSource::Engineered {
        brief: brief.clone(),
        cad,
        export_index: 0,
    };
    for requirement in &mut request.requirements {
        requirement.origin.document = brief.clone();
    }
}

#[test]
fn brief_feature_omitted_with_all_request_references_is_not_silently_lost() {
    let workspace = Workspace::new();
    let root = &workspace.0;
    let mut request = workspace.request();
    let mut brief = brief_document(root);
    let mut second = brief["interfaces"][0].clone();
    second["id"] = json!("vent");
    brief["interfaces"].as_array_mut().unwrap().push(second);
    brief["tolerances"]["per_interface"]["vent"] = json!("sliding");
    let mut acceptance = brief["acceptance"][0].clone();
    acceptance["id"] = json!("vent_clear");
    acceptance["interface"] = json!("vent");
    brief["acceptance"].as_array_mut().unwrap().push(acceptance);
    add_feature(
        &mut request,
        "vent",
        "/interfaces/1/dims/clearance",
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 4.2,
        },
    );
    rebind_brief(root, &mut request, &brief);
    let positive = roundtrip(root, request.clone(), "all-brief-features");
    assert!(positive.request().unresolved().is_empty());
    omit_feature(&mut request, "vent");
    assert_missing_feature(freeze(root, request), "vent");
}

#[test]
fn declared_dimension_nominal_and_tolerances_must_retain_source_values() {
    let workspace = Workspace::new();
    let root = &workspace.0;
    let request = workspace.request();
    let dimension = &brief_document(root)["interfaces"][0]["dims"]["clearance"];
    assert_eq!(dimension["value"], 4.0);
    assert_eq!(dimension["tolerance_mm"], 0.2);
    let declared = dimension_requirement(&request).clone();
    assert_eq!(
        declared.criterion,
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 4.2,
        }
    );
    let positive = roundtrip(root, request.clone(), "source-dimension");
    assert_eq!(
        dimension_requirement(positive.request().declaration()).criterion,
        declared.criterion
    );
    for criterion in [
        Criterion::Dimension {
            nominal_mm: 7.0,
            minimum_mm: 6.0,
            maximum_mm: 8.0,
        },
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.0,
            maximum_mm: 4.2,
        },
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 5.0,
        },
        Criterion::PreserveOpening {
            minimum_clearance_mm: 2.0,
        },
    ] {
        let mut changed = request.clone();
        requirement_mut(&mut changed, &declared.id).criterion = criterion;
        assert_semantic_refusal(freeze(root, changed));
    }
    // Existing text is not a numeric source. Neither a broader interface nor a
    // child prose field may bypass the dimension-object semantics.
    for pointer in [
        "/interfaces/0",
        "/interfaces/0/dims/clearance/derivation",
        "/intent",
    ] {
        let mut changed = request.clone();
        requirement_mut(&mut changed, &declared.id).origin.pointer = pointer.into();
        assert_semantic_refusal(freeze(root, changed));
    }
}

#[test]
fn fractional_decimal_dimension_roundtrips_without_accepting_changed_bounds() {
    let workspace = Workspace::new();
    let root = &workspace.0;
    let mut request = workspace.request();
    let dimension_id = dimension_requirement(&request).id.clone();
    let opening_id = opening_requirement(&request).id.clone();
    let mut brief = brief_document(root);
    brief["interfaces"][0]["dims"]["clearance"]["value"] = json!(0.3);
    brief["interfaces"][0]["dims"]["clearance"]["tolerance_mm"] = json!(0.2);
    rebind_brief(root, &mut request, &brief);
    // Write the decimal intent directly: deriving this with 0.3 - 0.2 in the
    // fixture would reproduce the implementation's binary-rounding discrepancy.
    requirement_mut(&mut request, &dimension_id).criterion = Criterion::Dimension {
        nominal_mm: 0.3,
        minimum_mm: 0.1,
        maximum_mm: 0.5,
    };
    requirement_mut(&mut request, &opening_id).criterion = Criterion::PreserveOpening {
        minimum_clearance_mm: 0.1,
    };
    let positive = roundtrip(root, request.clone(), "fractional-dimension");
    assert_eq!(
        dimension_requirement(positive.request().declaration()).criterion,
        dimension_requirement(&request).criterion
    );
    for criterion in [
        Criterion::Dimension {
            nominal_mm: 0.3,
            minimum_mm: 0.100001,
            maximum_mm: 0.5,
        },
        Criterion::Dimension {
            nominal_mm: 0.3,
            minimum_mm: 0.1,
            maximum_mm: 0.500001,
        },
        Criterion::Dimension {
            nominal_mm: 0.300001,
            minimum_mm: 0.1,
            maximum_mm: 0.5,
        },
    ] {
        let mut changed = request.clone();
        requirement_mut(&mut changed, &dimension_id).criterion = criterion;
        assert_semantic_refusal(freeze(root, changed));
    }
}

#[test]
fn unknown_brief_dimension_cannot_gain_a_number_through_parent_or_prose_pointer() {
    let workspace = Workspace::new();
    let root = &workspace.0;
    let mut request = workspace.request();
    let dimension_id = dimension_requirement(&request).id.clone();
    roundtrip(root, request.clone(), "known-before-revision");
    let mut brief = brief_document(root);
    brief["interfaces"][0]["dims"]["clearance"]["value"] = Value::Null;
    brief["interfaces"][0]["dims"]["clearance"]["confidence"] = json!("unknown");
    rebind_brief(root, &mut request, &brief);
    for pointer in [
        "/interfaces/0/dims/clearance",
        "/interfaces/0/dims/clearance/derivation",
        "/interfaces/0",
    ] {
        let mut changed = request.clone();
        let dimension = requirement_mut(&mut changed, &dimension_id);
        dimension.origin.pointer = pointer.into();
        dimension.criterion = Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 4.2,
        };
        assert_semantic_refusal(freeze(root, changed));
    }
}

#[test]
fn appended_conflicting_dimension_cannot_hide_behind_a_valid_same_origin_carrier() {
    let workspace = Workspace::new();
    let root = &workspace.0;
    let request = workspace.request();
    let original = dimension_requirement(&request).clone();
    roundtrip(root, request.clone(), "valid-before-appended-conflict");
    let mut conflicting = original.clone();
    conflicting.id = "appended-conflicting-clearance".into();
    conflicting.criterion = Criterion::Dimension {
        nominal_mm: 7.0,
        minimum_mm: 6.0,
        maximum_mm: 8.0,
    };
    assert_eq!(conflicting.origin, original.origin);
    assert_eq!(conflicting.feature_ids, original.feature_ids);
    let mut changed = request;
    // Keep the legitimate carrier first: replacing it would miss the .find()
    // bug that ignores additional requirements citing the very same source.
    changed.requirements.push(conflicting);
    assert_eq!(dimension_requirement(&changed), &original);
    assert_semantic_refusal(freeze(root, changed));
}

#[test]
fn one_sided_opening_cannot_replace_the_source_fit_upper_bound() {
    let workspace = Workspace::new();
    let root = &workspace.0;
    let request = workspace.request();
    let original = dimension_requirement(&request).clone();
    assert_eq!(
        original.criterion,
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 4.2,
        }
    );
    roundtrip(root, request.clone(), "two-sided-fit");
    let mut changed = request;
    // Keep the legitimate lower bound exactly. A >= 3.8-only criterion would
    // admit a 6 mm opening that the source's <= 4.2 fit bound forbids.
    changed.requirements.retain(|requirement| {
        !(requirement.origin == original.origin
            && matches!(requirement.criterion, Criterion::Dimension { .. }))
    });
    let mut one_sided = original;
    one_sided.criterion = Criterion::PreserveOpening {
        minimum_clearance_mm: 3.8,
    };
    changed.requirements.push(one_sided);
    assert!(!changed.requirements.iter().any(|requirement| {
        requirement.origin.pointer == CLEARANCE_POINTER
            && matches!(requirement.criterion, Criterion::Dimension { .. })
    }));
    assert_semantic_refusal(freeze(root, changed));
}

#[test]
fn supplemental_opening_cannot_borrow_another_dimensions_lower_bound() {
    let workspace = Workspace::new();
    let root = &workspace.0;
    let mut request = workspace.request();
    let clearance = dimension_requirement(&request).clone();
    let opening_id = opening_requirement(&request).id.clone();
    assert_eq!(
        clearance.criterion,
        Criterion::Dimension {
            nominal_mm: 4.0,
            minimum_mm: 3.8,
            maximum_mm: 4.2,
        }
    );
    assert_eq!(
        opening_requirement(&request).origin.pointer,
        CLEARANCE_POINTER
    );
    assert_eq!(
        opening_requirement(&request).criterion,
        Criterion::PreserveOpening {
            minimum_clearance_mm: 3.8
        }
    );

    let mut brief = brief_document(root);
    let mut wall = brief["interfaces"][0]["dims"]["clearance"].clone();
    wall["value"] = json!(2.0);
    wall["tolerance_mm"] = json!(1.0);
    wall["derivation"] =
        json!("Separate wall dimension in the same interface; software intent fixture.");
    brief["interfaces"][0]["dims"]["wall"] = wall;
    let mut wall_requirement = clearance.clone();
    wall_requirement.id = "wall-dimension".into();
    wall_requirement.origin.pointer = "/interfaces/0/dims/wall".into();
    wall_requirement.criterion = Criterion::Dimension {
        nominal_mm: 2.0,
        minimum_mm: 1.0,
        maximum_mm: 3.0,
    };
    request.requirements.push(wall_requirement);
    rebind_brief(root, &mut request, &brief);
    let positive = roundtrip(root, request.clone(), "two-dimensions-exact-opening");
    assert!(positive.request().unresolved().is_empty());

    let dimension_carriers: Vec<_> = request
        .requirements
        .iter()
        .filter(|requirement| matches!(requirement.criterion, Criterion::Dimension { .. }))
        .cloned()
        .collect();
    assert_eq!(dimension_carriers.len(), 2);
    let mut changed = request;
    // Only the supplemental clearance minimum changes. Both legitimate bounded
    // dimensions remain present, so the wall's 2 - 1 cannot excuse this mismatch
    // against the clearance origin's 4 - 0.2.
    requirement_mut(&mut changed, &opening_id).criterion = Criterion::PreserveOpening {
        minimum_clearance_mm: 1.0,
    };
    assert_eq!(
        opening_requirement(&changed).origin.pointer,
        CLEARANCE_POINTER
    );
    assert_eq!(
        changed
            .requirements
            .iter()
            .filter(|requirement| matches!(requirement.criterion, Criterion::Dimension { .. }))
            .cloned()
            .collect::<Vec<_>>(),
        dimension_carriers
    );
    assert_semantic_refusal(freeze(root, changed));
}

#[test]
fn missing_tolerance_preserves_nominal_with_diagnostic_and_rejects_invented_exact_fit() {
    let workspace = Workspace::new();
    let root = &workspace.0;
    let mut request = workspace.request();
    let dimension_id = dimension_requirement(&request).id.clone();
    let opening_id = opening_requirement(&request).id.clone();
    let mut brief = brief_document(root);
    assert!(
        brief["interfaces"][0]["dims"]["clearance"]
            .as_object_mut()
            .unwrap()
            .remove("tolerance_mm")
            .is_some()
    );
    rebind_brief(root, &mut request, &brief);
    // The supplemental opening minimum used the now-removed tolerance. Retain
    // the mandatory brief-text carrier, but do not fabricate a replacement
    // numeric minimum for that optional supplement.
    request
        .requirements
        .retain(|requirement| requirement.id != opening_id);
    requirement_mut(&mut request, &dimension_id).criterion =
        Criterion::NominalDimension { nominal_mm: 4.0 };
    let plan = roundtrip(root, request.clone(), "unspecified-tolerance");
    let nominal = &plan
        .request()
        .declaration()
        .requirements
        .iter()
        .find(|requirement| requirement.id == dimension_id)
        .unwrap()
        .criterion;
    assert_eq!(
        serde_json::to_value(nominal).unwrap(),
        json!({"kind":"nominal_dimension","nominal_mm":4.0})
    );
    let diagnostic = plan
        .request()
        .unresolved()
        .iter()
        .find(|diagnostic| {
            diagnostic.feature_id == "opening" && diagnostic.code == "tolerance_unspecified"
        })
        .expect("an absent tolerance must survive as an explicit unresolved condition");
    assert!(!diagnostic.message.is_empty() && !diagnostic.hint.is_empty());

    let input = put(
        &root.join("nominal-only-request.json"),
        &serde_json::to_value(&request).unwrap(),
    );
    let payload = run(&PlanOptions {
        workspace: root.clone(),
        request: input.path,
    })
    .unwrap();
    assert_eq!(payload["state"], "needs_attention");
    let published = artifact(&payload["plan_file"]);
    let reopened = FrozenPlan::read(&published.path).unwrap();
    assert_eq!(reopened.request().unresolved(), plan.request().unresolved());

    let mut invented = request;
    requirement_mut(&mut invented, &dimension_id).criterion = Criterion::Dimension {
        nominal_mm: 4.0,
        minimum_mm: 4.0,
        maximum_mm: 4.0,
    };
    assert_semantic_refusal(freeze(root, invented));
}

#[test]
fn retained_scene_export_reopens_after_real_revision_and_preserves_feature_history() {
    let workspace = Workspace::new();
    let root = &workspace.0;
    let job = root.join("scene-job");
    // No environment-dependent skip: root must run this with the configured real
    // Blender. The conductor supplies resource limits for each engine process.
    scene::init(&root.join("cad/opening.stl"), &job, Some(2.0)).unwrap();
    let initial = read(&job.join("scene.json"));
    let inventory = read(&artifact(&initial["latest_inventory"]).path);
    let names: Vec<String> = inventory["objects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|object| object["type"] == "MESH")
        .map(|object| object["name"].as_str().unwrap().into())
        .collect();
    assert_eq!(
        names.len(),
        1,
        "the constructed ring must import as one mesh object: {inventory}"
    );
    let opening = scene::feature(&job, "opening", &names).unwrap();
    let outline = scene::feature(&job, "outline", &names).unwrap();
    let export = scene::export(&job, &names, None, "retained").unwrap();
    let export_record = artifact(&export["record"]);
    let export_before = fs::read(&export_record.path).unwrap();
    let mesh = artifact(&export["mesh"]);
    let mesh_before = fs::read(&mesh.path).unwrap();
    let opening_record = artifact(&opening["record"]);
    let outline_record = artifact(&outline["record"]);
    let mut request = workspace.request();
    replace_geometry(&mut request, &mesh);
    // Request profiles resolve relative to the actual scene workspace.
    // Retaining an actual .blend requires a larger input budget than the tiny
    // STL-only example; this remains a bounded 16 MiB scene-fixture allowance.
    request.resources.max_input_bytes = 16 * 1024 * 1024;
    for identity in [
        &mut request.machine,
        &mut request.material,
        &mut request.process,
    ] {
        identity.profile = evidence::artifact(&root.join("profile.json")).unwrap();
    }
    request.source = WorkspaceSource::Scene {
        export_record: export_record.clone(),
        feature_records: vec![opening_record.clone(), outline_record.clone()],
    };
    request.features[0].mapping = FeatureMapping::Direct {
        geometry: request.objects[0].geometry.clone(),
        selector: Selector::SceneObjects {
            names: names.clone(),
        },
    };
    let mut opening = opening_requirement(&request).clone();
    opening.origin.document = opening_record;
    opening.origin.pointer = "/objects".into();
    opening.criterion = Criterion::Qualitative {
        criterion: "Preserve the named opening objects.".into(),
    };
    request.requirements = vec![opening];
    add_feature(
        &mut request,
        "outline",
        "/objects",
        Criterion::Qualitative {
            criterion: "Preserve the named outline objects.".into(),
        },
    );
    requirement_mut(&mut request, "preserve-outline")
        .origin
        .document = outline_record.clone();
    let original = roundtrip(&job, request.clone(), "retained-plan");
    for id in ["opening", "outline"] {
        assert_eq!(
            original.request().source_binding().scene_features[id],
            names
        );
        assert!(
            original
                .request()
                .unresolved()
                .iter()
                .any(|d| d.feature_id == id && !d.hint.is_empty()),
            "object names alone must not become a resolved object-to-triangle mapping"
        );
    }
    let mut omitted = request.clone();
    omit_feature(&mut omitted, "outline");
    assert_missing_feature(freeze(&job, omitted), "outline");
    let mut hidden = request.clone();
    omit_feature(&mut hidden, "outline");
    if let WorkspaceSource::Scene {
        feature_records, ..
    } = &mut hidden.source
    {
        assert!(feature_records.contains(&outline_record));
        feature_records.retain(|record| record != &outline_record);
        assert_eq!(feature_records.len(), 1);
    } else {
        panic!("expected the production scene source adapter");
    }
    // Its immutable feature attempt remains on disk and applies to the retained
    // export. Omitting both declarations must not hide it from source inventory.
    assert_eq!(
        evidence::artifact(&outline_record.path).unwrap(),
        outline_record
    );
    assert_missing_feature(freeze(&job, hidden), "outline");
    let mut wrong_membership = request.clone();
    if let FeatureMapping::Direct { selector, .. } = &mut wrong_membership.features[0].mapping {
        *selector = Selector::SceneObjects {
            names: vec!["absent-from-retained-export".into()],
        };
    }
    assert_semantic_refusal(freeze(&job, wrong_membership));

    let edit = put(
        &root.join("move-scene.json"),
        &json!({"schema":"3dp/scene-edit/1","feature":"opening",
        "operations":[{"kind":"translate","mm":[7,0,0]}],"timeout_s":60}),
    );
    let revision = scene::apply(&job, &edit.path).unwrap();
    assert_eq!(revision["revision"], 1);
    let later_export = scene::export(&job, &names, None, "later").unwrap();
    assert_ne!(later_export["mesh"]["sha256"], export["mesh"]["sha256"]);
    assert_ne!(read(&job.join("scene.json"))["current"], initial["current"]);
    assert_eq!(
        FrozenPlan::read(&job.join("retained-plan.json")).unwrap(),
        original
    );
    assert_eq!(freeze(&job, request).unwrap(), original);
    assert_eq!(fs::read(&export_record.path).unwrap(), export_before);
    assert_eq!(fs::read(&mesh.path).unwrap(), mesh_before);
}
