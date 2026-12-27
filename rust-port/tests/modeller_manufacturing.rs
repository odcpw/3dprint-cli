//! Actual native document -> selection/feature -> checked export -> manufacturing freeze.
//! No fabricated export records or print/physical-acceptance claims.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use threedp_rs::{
    evidence::{self, Artifact},
    manufacturing::{self, *},
    modeller::{
        adapters::export,
        import,
        mesh::{ImportLimits, ImportOptions},
        observation::ModelBinding,
        selection_requests, store,
    },
};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-manufacturing-tests"));
        fs::create_dir_all(&base).unwrap();
        let path = base.join(format!("native-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }
    fn write_json(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        path
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        } else {
            eprintln!(
                "Retained failed native manufacturing fixture: {}",
                self.0.display()
            );
        }
    }
}

fn corner(index: usize) -> [u8; 3] {
    [0, 1, 2].map(|axis| ((index >> axis) & 1) as u8)
}
// Outward CCW order: -Z, +Z, -Y, +Y, -X, +X. The +Z face is exactly 2,3.
const BOX: [[usize; 3]; 12] = [
    [0, 2, 3],
    [0, 3, 1],
    [4, 5, 7],
    [4, 7, 6],
    [0, 1, 5],
    [0, 5, 4],
    [2, 6, 7],
    [2, 7, 3],
    [0, 4, 6],
    [0, 6, 2],
    [1, 3, 7],
    [1, 7, 5],
];
fn box_stl() -> Vec<u8> {
    let mut text = String::from("solid box\n");
    for face in BOX {
        text.push_str("facet normal 0 0 0\nouter loop\n");
        for index in face {
            let [x, y, z] = corner(index);
            text.push_str(&format!("vertex {x} {y} {z}\n"));
        }
        text.push_str("endloop\nendfacet\n");
    }
    text.push_str("endsolid box\n");
    text.into_bytes()
}

struct Fixture {
    scratch: Scratch,
    document: PathBuf,
    record: Artifact,
    request: PlanRequest,
}
fn export_fixture(format: &str, protected: bool) -> Fixture {
    export_fixture_at(format, protected, false)
}

fn export_fixture_at(format: &str, protected: bool, nested_document: bool) -> Fixture {
    let scratch = Scratch::new();
    let source = scratch.0.join("box.stl");
    fs::write(&source, box_stl()).unwrap();
    let options = ImportOptions {
        stl_unit_mm: Some(1.0),
        ..ImportOptions::default()
    };
    let (asset, original, source_format) = import::load_source(&source, &options).unwrap();
    assert_eq!(
        asset
            .meshes
            .iter()
            .map(|m| m.triangles.len())
            .sum::<usize>(),
        12
    );
    let document = if nested_document {
        scratch.0.join("nested/model-doc")
    } else {
        scratch.0.join("model-doc")
    };
    fs::create_dir_all(document.parent().unwrap()).unwrap();
    let imported =
        store::create_document(&document, &source, &original, &source_format, &asset).unwrap();
    let mut binding = ModelBinding::from_status(&imported).unwrap();
    let mut feature_id = None;
    if protected {
        let selection = scratch.write_json(
            "select.json",
            &json!({
                "schema":"3dp/model-selection-request/1", "model":binding,
                "query":{"kind":"bounds","frame":"world", "lo_mm":[-0.1,-0.1,0.99],
                    "hi_mm":[1.1,1.1,1.01],"rule":"all_corners"}
            }),
        );
        let selected = selection_requests::select_from_request(
            &document,
            None,
            &selection,
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(selected["report"]["faces"], 2, "{selected}");
        let handle = selected["selection"]["id"].as_str().unwrap();
        let feature = scratch.write_json("feature.json", &json!({
            "schema":"3dp/model-feature-request/1", "expected_parent":binding,
            "declaration":{
                "name":"top-shell", "selections":[handle], "protect":true,
                "description":"Exact top-face selection", "kind":"shell",
                "constraints":[{
                    "id":"top-shell-preservation", "purpose":"Keep the selected top surface",
                    "class":"hard_geometry", "stage":"design",
                    "criterion":{"kind":"qualitative","criterion":"The selected top shell remains present."},
                    "evidence_method":"Compare exact exported face membership to the declared selection",
                    "qualification":null,
                    "origin":{"kind":"declaration","conversation":"fm05:test:explicit-native-declaration"}
                }]
            }
        }));
        let declared = selection_requests::feature_from_request(&document, &feature).unwrap();
        feature_id = Some(declared["feature"]["id"].as_str().unwrap().to_owned());
        binding = serde_json::from_value(declared["model"].clone()).unwrap();
        assert_ne!(binding.revision, "r0001");
    }
    let tolerance = if format == "stl" {
        json!(0.0)
    } else {
        Value::Null
    };
    let export_request = scratch.write_json(
        &format!("export-{format}.json"),
        &json!({
            "schema":"3dp/model-export-request/1", "model":binding, "format":format,
            "attribute_loss":"allow_reported", "max_stl_position_error_mm":tolerance,
            "limits":{}
        }),
    );
    let published = export::export_from_request(
        &document,
        Some(&binding.revision),
        &export_request,
        &ImportLimits::default(),
    )
    .unwrap();
    assert_eq!(published["source_checks"], "clear", "{published}");
    assert_eq!(published["reopened_checks"], "clear", "{published}");
    assert_eq!(published["manufacturing_checks"], "unchecked");
    let record: Artifact = serde_json::from_value(published["record"].clone()).unwrap();
    assert!(record.path.is_file());
    let record_value: Value = serde_json::from_slice(&fs::read(&record.path).unwrap()).unwrap();
    assert_eq!(record_value["schema"], "3dp/model-export/1");
    assert_eq!(
        record_value["model"],
        serde_json::to_value(&binding).unwrap()
    );
    assert_eq!(record_value["triangles"], 12);
    let mesh_relative = PathBuf::from(record_value["mesh"]["path"].as_str().unwrap());
    let mesh = evidence::artifact(&document.join(mesh_relative)).unwrap();
    let geometry = Geometry {
        artifact: mesh,
        units: "mm".into(),
        source_to_part: IDENTITY,
        part_to_plate: IDENTITY,
    };
    let profile = scratch.0.join("profile.json");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example/profile.json"),
        &profile,
    )
    .unwrap();
    let profile = evidence::artifact(&profile).unwrap();
    let mut requirements: Vec<Requirement> =
        serde_json::from_value(record_value["requirements"].clone()).unwrap();
    for requirement in &mut requirements {
        let relative = requirement.origin.document.path.clone();
        let absolute = document.join(&relative);
        assert_eq!(
            evidence::artifact(&absolute).unwrap().sha256,
            requirement.origin.document.sha256
        );
        requirement.origin.document.path = absolute;
        if let Some(qualification) = &mut requirement.qualification {
            qualification.path = document.join(&qualification.path);
        }
    }
    if protected {
        assert_eq!(requirements.len(), 1);
        assert_eq!(requirements[0].feature_ids, [feature_id.clone().unwrap()]);
        assert_eq!(requirements[0].origin.pointer, "/features/0/constraints/0");
    } else {
        assert!(requirements.is_empty());
        assert_eq!(record_value["intent_audit"]["bound_sources"], 0);
    }
    let features = feature_id
        .into_iter()
        .map(|id| Feature {
            id,
            object_id: "model".into(),
            description: "Top faces bound to native feature".into(),
            lineage: vec!["native-select-top".into()],
            mapping: FeatureMapping::Direct {
                geometry: geometry.clone(),
                selector: Selector::Faces {
                    indices: vec![2, 3],
                },
            },
        })
        .collect();
    let request = PlanRequest {
        schema: "3dp/manufacturing-request/1".into(),
        family_id: "native-box".into(),
        source: WorkspaceSource::Model {
            export_record: record.clone(),
        },
        finished_target: FinishedTarget {
            geometry: geometry.clone(),
            acceptance_stage: AcceptanceStage::AfterRemoval,
            assembly_datums: vec![],
        },
        objects: vec![ManufacturingObject {
            id: "model".into(),
            instance_id: "model-1".into(),
            role: ObjectRole::FinishedModel,
            geometry,
            material_id: "example-polymer".into(),
            pin_contacts: vec![],
        }],
        features,
        requirements,
        design_freedom: vec![],
        machine: ProfileIdentity {
            id: "example-machine".into(),
            profile: profile.clone(),
        },
        material: ProfileIdentity {
            id: "example-polymer".into(),
            profile: profile.clone(),
        },
        process: ProfileIdentity {
            id: "example-process".into(),
            profile,
        },
        resources: ResourceBudget {
            memory_bytes: 512 * 1024 * 1024,
            wall_time_seconds: 120,
            max_candidates: 1,
            max_input_bytes: 64 * 1024 * 1024,
        },
        slabs: FixedSlabs {
            origin_z_mm: 0.0,
            height_mm: 0.1,
            count: 10,
        },
        layer_policy: None,
    };
    Fixture {
        scratch,
        document,
        record,
        request,
    }
}

fn publish_and_read(fixture: &Fixture, name: &str) -> manufacturing::FrozenPlan {
    let plan = manufacturing::freeze(&fixture.scratch.0, fixture.request.clone()).unwrap();
    plan.verify().unwrap();
    plan.verify().unwrap();
    let path = fixture.scratch.0.join(name);
    plan.publish(&path).unwrap();
    let first = manufacturing::FrozenPlan::read(&path).unwrap();
    let second = manufacturing::FrozenPlan::read(&path).unwrap();
    assert_eq!(first.request_sha256(), second.request_sha256());
    assert_eq!(first.plan_sha256(), second.plan_sha256());
    assert_eq!(first.candidate_sha256(), second.candidate_sha256());
    first.verify().unwrap();
    second.verify().unwrap();
    first
}

#[test]
fn empty_intent_stl_and_plain_3mf_freeze_from_real_checked_native_exports() {
    for format in ["stl", "3mf"] {
        let fixture = export_fixture(format, false);
        let frozen = publish_and_read(&fixture, &format!("frozen-{format}.json"));
        assert_eq!(
            frozen.request().source_binding().layout,
            WorkspaceKind::Model
        );
        assert!(frozen.request().declaration().requirements.is_empty());
        assert!(frozen.request().declaration().features.is_empty());
        assert_eq!(
            frozen
                .request()
                .source_binding()
                .model_export
                .as_ref()
                .unwrap()
                .triangles,
            12
        );
        assert_eq!(
            evidence::artifact(&fixture.record.path).unwrap().sha256,
            fixture.record.sha256
        );
        let geometry = &frozen
            .request()
            .declaration()
            .finished_target
            .geometry
            .artifact;
        assert_eq!(evidence::artifact(&geometry.path).unwrap(), *geometry);
        let bytes = fs::read(&geometry.path).unwrap();
        match format {
            "stl" => assert_eq!(bytes.len(), 84 + 12 * 50),
            "3mf" => assert!(bytes.starts_with(b"PK\x03\x04")),
            _ => unreachable!(),
        }
    }
}

#[test]
fn protected_native_declaration_carries_exact_requirement_and_faces_into_frozen_plan() {
    let fixture = export_fixture("stl", true);
    let frozen = publish_and_read(&fixture, "protected-frozen.json");
    assert_eq!(frozen.request().declaration().requirements.len(), 1);
    assert_eq!(frozen.request().declaration().features.len(), 1);
    assert_eq!(
        frozen.request().declaration().requirements[0].feature_ids,
        [frozen.request().declaration().features[0].id.clone()]
    );
    match &frozen.request().declaration().features[0].mapping {
        FeatureMapping::Direct {
            selector: Selector::Faces { indices },
            ..
        } => assert_eq!(indices, &[2, 3]),
        other => panic!("Lost native direct face mapping: {other:?}"),
    }
}

#[test]
fn nested_native_document_freezes_only_inside_its_declared_workspace() {
    let fixture = export_fixture_at("stl", true, true);
    let frozen = publish_and_read(&fixture, "nested-frozen.json");
    let bound = &frozen
        .request()
        .source_binding()
        .model_export
        .as_ref()
        .unwrap()
        .export_record;
    assert_eq!(bound, &fixture.record);
    assert!(
        bound
            .path
            .starts_with(fixture.scratch.0.join("nested/model-doc"))
    );

    let outside = Scratch::new();
    let error = manufacturing::freeze(&outside.0, fixture.request.clone()).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("model_intent_mismatch", 1)
    );
    frozen.verify().unwrap();
}

#[test]
fn dropped_requirement_changed_criterion_and_other_valid_faces_refuse_freeze() {
    let fixture = export_fixture("stl", true);
    let good = manufacturing::freeze(&fixture.scratch.0, fixture.request.clone()).unwrap();
    let head = fs::read(fixture.document.join("model.json")).unwrap();
    let record = fs::read(&fixture.record.path).unwrap();

    let mut dropped = fixture.request.clone();
    dropped.requirements.clear();
    let error = manufacturing::freeze(&fixture.scratch.0, dropped).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("model_intent_mismatch", 1)
    );

    let mut changed = fixture.request.clone();
    changed.requirements[0].criterion = Criterion::Qualitative {
        criterion: "An unrelated promise.".into(),
    };
    let error = manufacturing::freeze(&fixture.scratch.0, changed).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("model_intent_mismatch", 1)
    );

    let mut faces = fixture.request.clone();
    if let FeatureMapping::Direct {
        selector: Selector::Faces { indices },
        ..
    } = &mut faces.features[0].mapping
    {
        *indices = vec![0, 1]; // Valid, equally sized, and wrong native faces.
    } else {
        panic!("Fixture lost direct face mapping");
    }
    let error = manufacturing::freeze(&fixture.scratch.0, faces).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("model_intent_mismatch", 1)
    );
    assert_eq!(fs::read(fixture.document.join("model.json")).unwrap(), head);
    assert_eq!(fs::read(&fixture.record.path).unwrap(), record);
    good.verify().unwrap();
}

#[test]
fn stale_export_bytes_refuse_repeat_frozen_read() {
    let fixture = export_fixture("3mf", false);
    let frozen = publish_and_read(&fixture, "stale-frozen.json");
    let plan_path = fixture.scratch.0.join("stale-frozen.json");
    let before = fs::read(&fixture.record.path).unwrap();
    fs::write(&fixture.record.path, b"changed after freeze").unwrap();
    let error = manufacturing::FrozenPlan::read(&plan_path).unwrap_err();
    assert_eq!((error.code.as_str(), error.exit_code), ("stale_source", 5));
    fs::write(&fixture.record.path, &before).unwrap();
    assert_eq!(
        manufacturing::FrozenPlan::read(&plan_path)
            .unwrap()
            .plan_sha256(),
        frozen.plan_sha256()
    );
}
