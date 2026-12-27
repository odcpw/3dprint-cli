//! Independent FM05 checked-export integration cases. The source document is
//! made through the public store API from authored, closed meshes; expected
//! exported corners, indices and intent origins below are literal test oracles.
//! Root integrates and executes these independently of the export implementation.

use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use threedp_rs::{
    evidence::Artifact,
    manufacturing::{AcceptanceStage, Criterion, Requirement, RequirementClass, RequirementOrigin},
    modeller::{
        adapters::export::export_from_request,
        feature::{self, FeatureInput, FeatureLimits},
        intent::{
            ConstraintOrigin, FeatureConstraint, FeatureSourceBinding, IntentKind, IntentLimits,
        },
        intent_store::IntentInput,
        mesh::{IDENTITY, ImportLimits, Matrix4, Mesh, ModelAsset, ModelObject},
        observation::ModelBinding,
        select::{self, Query, SelectOptions},
        select_store::{self, QueryProvenance, SelectionStoreLimits},
        spatial::FaceRef,
        store,
    },
};

const FACES: [[u32; 3]; 4] = [[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
const UNIT: [[f64; 3]; 4] = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];

struct Scratch(PathBuf);
impl Scratch {
    fn new(name: &str) -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-export-tests"));
        fs::create_dir_all(&base).unwrap();
        let path = base.join(format!("{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn bytes(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, bytes).unwrap();
        path
    }
    fn request(&self, name: &str, value: &Value) -> PathBuf {
        self.bytes(name, &serde_json::to_vec(value).unwrap())
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("retained failed FM05 export fixture: {}", self.0.display());
        } else {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn mesh(id: &str, scale: f64, soup: bool) -> Mesh {
    let positions: Vec<_> = UNIT.iter().map(|p| p.map(|x| x * scale)).collect();
    let (positions, triangles) = if soup {
        let corners = FACES
            .iter()
            .flat_map(|face| face.iter().map(|&i| positions[i as usize]))
            .collect();
        (
            corners,
            (0..4).map(|i| [3 * i, 3 * i + 1, 3 * i + 2]).collect(),
        )
    } else {
        (positions, FACES.to_vec())
    };
    Mesh {
        id: id.into(),
        positions,
        triangles,
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
        face_materials: vec![None; 4],
    }
}
fn object(id: &str, mesh: usize, transform: Matrix4) -> ModelObject {
    ModelObject {
        id: id.into(),
        name: id.into(),
        mesh,
        transform,
    }
}
fn placed(scale: [f64; 3], offset: [f64; 3]) -> Matrix4 {
    [
        [scale[0], 0., 0., offset[0]],
        [0., scale[1], 0., offset[1]],
        [0., 0., scale[2], offset[2]],
        [0., 0., 0., 1.],
    ]
}
fn asset(meshes: Vec<Mesh>, objects: Vec<ModelObject>) -> ModelAsset {
    ModelAsset {
        meshes,
        objects,
        materials: vec![],
        textures: vec![],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: vec![],
    }
}
fn one(soup: bool) -> ModelAsset {
    asset(
        vec![mesh("tetra", 1., soup)],
        vec![object("part", 0, IDENTITY)],
    )
}
fn many() -> ModelAsset {
    asset(
        vec![mesh("small", 1., false), mesh("large", 2., false)],
        vec![
            object("first", 0, IDENTITY),
            object("scaled-instance", 0, placed([2., 1., 1.], [10., 0., 0.])),
            object("other-mesh", 1, placed([1., 1., 1.], [30., 0., 0.])),
        ],
    )
}
fn world(m: &Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|axis| {
        m[axis][0] * p[0] + m[axis][1] * p[1] + m[axis][2] * p[2] + m[axis][3]
    })
}
/// Real binary STL bytes representing the authored world's face soup. The
/// store API accepts an already parsed ModelAsset; these tests exercise export,
/// not the import parser's recovery of mesh or instance grouping.
fn source_stl(asset: &ModelAsset) -> Vec<u8> {
    let count: usize = asset
        .objects
        .iter()
        .map(|o| asset.meshes[o.mesh].triangles.len())
        .sum();
    let mut bytes = vec![0_u8; 80];
    let label = b"FM05 authored closed source faces";
    bytes[..label.len()].copy_from_slice(label);
    bytes.extend_from_slice(&(count as u32).to_le_bytes());
    for object in &asset.objects {
        let mesh = &asset.meshes[object.mesh];
        for face in &mesh.triangles {
            for _ in 0..3 {
                bytes.extend_from_slice(&0_f32.to_le_bytes());
            }
            for &index in face {
                for value in world(&object.transform, mesh.positions[index as usize]) {
                    bytes.extend_from_slice(&(value as f32).to_le_bytes());
                }
            }
            bytes.extend_from_slice(&0_u16.to_le_bytes());
        }
    }
    assert_eq!(bytes.len(), 84 + 50 * count);
    bytes
}
fn create(s: &Scratch, asset: &ModelAsset) -> (PathBuf, ModelBinding) {
    let source = source_stl(asset);
    let source_path = s.bytes("source.stl", &source);
    let document = s.path("document");
    let status = store::create_document(&document, &source_path, &source, "stl", asset).unwrap();
    (document, ModelBinding::from_status(&status).unwrap())
}
fn request(
    s: &Scratch,
    model: &ModelBinding,
    format: &str,
    attribute_loss: &str,
    stl_error: Option<f64>,
    extra: Vec<Requirement>,
    limits: Value,
) -> PathBuf {
    s.request(
        "export-request.json",
        &json!({
            "schema":"3dp/model-export-request/1", "model":model, "format":format,
            "attribute_loss":attribute_loss, "max_stl_position_error_mm":stl_error,
            "additional_requirements":extra, "limits":limits,
        }),
    )
}
fn export(document: &Path, model: &ModelBinding, request: &Path) -> Value {
    export_from_request(
        document,
        Some(&model.revision),
        request,
        &ImportLimits::default(),
    )
    .unwrap()
}
fn artifact(value: &Value) -> Artifact {
    serde_json::from_value(value.clone()).unwrap()
}
fn member(document: &Path, value: &Value) -> PathBuf {
    let item = artifact(value);
    assert!(
        !item.path.is_absolute(),
        "record members must be document-relative"
    );
    let path = document.join(item.path);
    assert_eq!(threedp_rs::evidence::digest(&path).unwrap(), item.sha256);
    path
}
fn record(reply: &Value) -> Value {
    let item = artifact(&reply["record"]);
    assert!(
        item.path.is_absolute(),
        "publication returns its actual path"
    );
    assert_eq!(
        threedp_rs::evidence::digest(&item.path).unwrap(),
        item.sha256
    );
    serde_json::from_slice(&fs::read(item.path).unwrap()).unwrap()
}
fn head(document: &Path) -> Vec<u8> {
    fs::read(document.join("model.json")).unwrap()
}
fn revision_entries(document: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(document.join("revisions"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
fn export_entries(document: &Path) -> Vec<String> {
    let path = document.join("exports");
    if !path.exists() {
        return vec![];
    }
    let mut names: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn closed_multimesh_instances_export_literal_world_corners_once() {
    let s = Scratch::new("world-stl");
    let (document, model) = create(&s, &many());
    let original_head = head(&document);
    let req = request(
        &s,
        &model,
        "stl",
        "allow_reported",
        Some(0.),
        vec![],
        json!({}),
    );
    let original_request = fs::read(&req).unwrap();
    let reply = export(&document, &model, &req);
    assert_eq!(reply["triangles"], 12);
    assert_eq!(
        (
            reply["source_checks"].as_str(),
            reply["reopened_checks"].as_str()
        ),
        (Some("clear"), Some("clear"))
    );
    assert_eq!(reply["manufacturing_checks"], "unchecked");
    let record = record(&reply);
    assert_eq!(record["model"], serde_json::to_value(&model).unwrap());
    assert_eq!(record["bounds_mm"], json!([[0., 0., 0.], [32., 2., 2.]]));
    assert_eq!(
        fs::read(member(&document, &record["request"])).unwrap(),
        original_request
    );
    for sidecar in ["source_check", "reopened_check"] {
        let check: Value =
            serde_json::from_slice(&fs::read(member(&document, &record[sidecar])).unwrap())
                .unwrap();
        assert_eq!(check["checks"]["schema"], "3dp/model-check/1");
        assert_eq!(check["checks"]["scope"], "world");
        assert_eq!(check["checks"]["verdict"], "clear");
        assert_eq!(check["checks"]["inventory"]["triangles"], 12);
    }
    let stl = fs::read(member(&document, &record["mesh"])).unwrap();
    assert_eq!(stl.len(), 684);
    assert_eq!(u32::from_le_bytes(stl[80..84].try_into().unwrap()), 12);
    let face = |i: usize| -> [[f32; 3]; 3] {
        std::array::from_fn(|corner| {
            std::array::from_fn(|axis| {
                let start = 84 + 50 * i + 12 + 12 * corner + 4 * axis;
                f32::from_le_bytes(stl[start..start + 4].try_into().unwrap())
            })
        })
    };
    assert_eq!(face(0), [[0., 0., 0.], [0., 1., 0.], [1., 0., 0.]]);
    assert_eq!(face(4), [[10., 0., 0.], [10., 1., 0.], [12., 0., 0.]]);
    assert_eq!(face(8), [[30., 0., 0.], [30., 2., 0.], [32., 0., 0.]]);
    let map: Value =
        serde_json::from_slice(&fs::read(member(&document, &record["feature_map"])).unwrap())
            .unwrap();
    assert_eq!(
        map["ranges"],
        json!([
            {"object":0,"object_id":"first","mesh":0,"first_face":0,"face_count":4,"winding_reversed":false},
            {"object":1,"object_id":"scaled-instance","mesh":0,"first_face":4,"face_count":4,"winding_reversed":false},
            {"object":2,"object_id":"other-mesh","mesh":1,"first_face":8,"face_count":4,"winding_reversed":false}
        ])
    );
    assert_eq!(head(&document), original_head);
    assert_eq!(export_entries(&document), vec!["e0001".to_string()]);
}

#[test]
fn stl_quantization_requires_declared_position_allowance_and_keeps_head() {
    let s = Scratch::new("stl-error");
    let mut authored = one(false);
    authored.objects[0].transform[0][3] = 1000.0001;
    let (document, model) = create(&s, &authored);
    let original_head = head(&document);
    let strict = request(
        &s,
        &model,
        "stl",
        "allow_reported",
        Some(0.),
        vec![],
        json!({}),
    );
    let error = export_from_request(
        &document,
        Some(&model.revision),
        &strict,
        &ImportLimits::default(),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code, error.field.as_deref()),
        (
            "model_export_position_error",
            1,
            Some("max_stl_position_error_mm")
        )
    );
    assert_eq!(head(&document), original_head);
    assert!(
        export_entries(&document).is_empty(),
        "failed stage became visible"
    );
    let allowed = s.request(
        "allowed.json",
        &json!({
            "schema":"3dp/model-export-request/1", "model":model, "format":"stl",
            "attribute_loss":"allow_reported", "max_stl_position_error_mm":0.001,
            "limits":{}
        }),
    );
    let reply = export(&document, &model, &allowed);
    let record = record(&reply);
    let error_mm = record["codec"]["stl_quantization"]["max_position_error_mm"]
        .as_f64()
        .unwrap();
    assert!(
        error_mm > 0. && error_mm < 0.001,
        "actual f32 position loss: {error_mm}"
    );
    let source_bounds = &record["resource"]["source_original_bounds_mm"];
    for (side, expected) in [(0, 1000.0001), (1, 1001.0001)] {
        let actual = source_bounds[side][0].as_f64().unwrap();
        assert!(
            (actual - expected).abs() < 1e-12,
            "source x bound {side}: {actual}"
        );
    }
    assert_eq!(source_bounds[0][1].as_f64(), Some(0.));
    assert_eq!(source_bounds[1][2].as_f64(), Some(1.));
    assert_eq!(head(&document), original_head);
}

fn attribute(element: &BytesStart<'_>, name: &[u8]) -> String {
    let value = element
        .attributes()
        .with_checks(false)
        .find_map(|entry| {
            let entry = entry.unwrap();
            (entry.key.as_ref() == name).then(|| entry.value.into_owned())
        })
        .expect("required 3MF attribute");
    String::from_utf8(value).unwrap()
}
fn indexed_3mf(path: &Path) -> (Vec<[f64; 3]>, Vec<[usize; 3]>) {
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut xml = String::new();
    archive
        .by_name("3D/3dmodel.model")
        .unwrap()
        .read_to_string(&mut xml)
        .unwrap();
    assert!(xml.contains("unit=\"millimeter\""));
    let mut reader = Reader::from_reader(xml.as_bytes());
    let mut bytes = Vec::new();
    let mut vertices = Vec::new();
    let mut faces = Vec::new();
    loop {
        match reader.read_event_into(&mut bytes).unwrap() {
            Event::Empty(e) if e.name().as_ref() == b"vertex" => vertices.push([
                attribute(&e, b"x").parse().unwrap(),
                attribute(&e, b"y").parse().unwrap(),
                attribute(&e, b"z").parse().unwrap(),
            ]),
            Event::Empty(e) if e.name().as_ref() == b"triangle" => faces.push([
                attribute(&e, b"v1").parse().unwrap(),
                attribute(&e, b"v2").parse().unwrap(),
                attribute(&e, b"v3").parse().unwrap(),
            ]),
            Event::Eof => break,
            _ => {}
        }
        bytes.clear();
    }
    (vertices, faces)
}

#[test]
fn plain_3mf_reindexes_equal_soup_corners_into_shared_closed_edges() {
    let s = Scratch::new("indexed-3mf");
    let (document, model) = create(&s, &one(true));
    let req = request(&s, &model, "3mf", "allow_reported", None, vec![], json!({}));
    let reply = export(&document, &model, &req);
    let record = record(&reply);
    assert_eq!(record["codec"]["vertex_count"], 4);
    let (vertices, faces) = indexed_3mf(&member(&document, &record["mesh"]));
    assert_eq!(vertices, vec![UNIT[0], UNIT[2], UNIT[1], UNIT[3]]);
    assert_eq!(faces.len(), 4);
    assert_eq!(faces[0], [0, 1, 2]);
    assert_eq!(faces[1], [0, 2, 3]);
    for left in 0..4 {
        for right in left + 1..4 {
            let a: BTreeSet<_> = faces[left].into_iter().collect();
            let b: BTreeSet<_> = faces[right].into_iter().collect();
            assert_eq!(
                a.intersection(&b).count(),
                2,
                "tetra faces {left} and {right} must share an indexed edge"
            );
        }
    }
    assert_eq!(record["bounds_mm"], json!([[0., 0., 0.], [1., 1., 1.]]));
    assert_eq!(record["manufacturing_checks"], "unchecked");
}

#[test]
fn protected_face_carries_exact_selection_and_both_intent_origins() {
    let s = Scratch::new("intent-carry");
    let authored = one(false);
    let source = source_stl(&authored);
    let source_path = s.bytes("source.stl", &source);
    let brief = json!({"schema":"3dp/brief/1",
        "interfaces":[{"id":"datum-base","contact":"fit",
                       "dims":{"span":{"unit":"mm","value":1.0,"tolerance_mm":0.01}}}],
        "requirements":[]});
    let brief_path = s.request("brief.json", &brief);
    let document = s.path("document");
    let initial = store::create_document_with_intent(
        &document,
        &source_path,
        &source,
        "stl",
        &authored,
        &[IntentInput {
            kind: IntentKind::Brief,
            path: &brief_path,
        }],
        &IntentLimits::default(),
    )
    .unwrap();
    let parent = ModelBinding::from_status(&initial).unwrap();
    let revision: Value =
        serde_json::from_slice(&fs::read(document.join("revisions/r0001/record.json")).unwrap())
            .unwrap();
    let brief_ref = artifact(&revision["intent_sources"][0]["artifact"]);
    assert_eq!(
        brief_ref.sha256,
        hex_digest(&fs::read(&brief_path).unwrap())
    );
    let face = FaceRef {
        object: 0,
        mesh: 0,
        face: 0,
    };
    let query = Query::Faces { faces: vec![face] };
    let selected = select::select(&authored, &query, &SelectOptions::default()).unwrap();
    assert_eq!(selected.set.faces(), &[face]);
    let saved = select_store::save_selection(
        &document,
        &parent,
        &selected.set,
        QueryProvenance {
            request: serde_json::to_value(&query).unwrap(),
            query_sha256: selected.report.query_sha256.clone(),
            bound_selections: vec![],
        },
        &selected.report,
        None,
        &SelectionStoreLimits::default(),
    )
    .unwrap();
    let local = FeatureConstraint {
        id: "keep-datum-surface".into(),
        purpose: "Preserve the selected datum face".into(),
        class: RequirementClass::HardGeometry,
        stage: AcceptanceStage::AfterFinishing,
        criterion: Criterion::Qualitative {
            criterion: "Keep base face identifiable".into(),
        },
        evidence_method: "surface inspection".into(),
        qualification: None,
        origin: ConstraintOrigin::Declaration {
            conversation: "design-thread-42".into(),
        },
    };
    let source_binding = FeatureSourceBinding {
        source: RequirementOrigin {
            document: brief_ref.clone(),
            pointer: "/interfaces/0".into(),
            conversation: "design-thread-42".into(),
        },
        source_id: "datum-base".into(),
    };
    let initial_head = head(&document);
    let initial_revisions = revision_entries(&document);
    let mut stale_pointer = source_binding.clone();
    stale_pointer.source.pointer = "/interfaces/1".into();
    let mut unpreserved_source = source_binding.clone();
    unpreserved_source.source.document.sha256 = "0".repeat(64);
    let mut wrong_source_id = source_binding.clone();
    wrong_source_id.source_id = "other-datum".into();
    for (bad_binding, field) in [
        (stale_pointer, "source_bindings.pointer"),
        (unpreserved_source, "source_bindings.document"),
        (wrong_source_id, "source_bindings.source_id"),
    ] {
        let error = feature::declare_feature(
            &document,
            &parent,
            FeatureInput {
                name: "datum-base".into(),
                selections: vec![saved.id.clone()],
                protect: true,
                constraints: vec![local.clone()],
                source_bindings: vec![bad_binding],
                description: None,
                kind: None,
            },
            &FeatureLimits::default(),
        )
        .unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code, error.field.as_deref()),
            ("intent_lost", 1, Some(field))
        );
        assert_eq!(head(&document), initial_head, "failed feature changed HEAD");
        assert_eq!(
            revision_entries(&document),
            initial_revisions,
            "failed feature published a revision"
        );
    }
    let published = feature::declare_feature(
        &document,
        &parent,
        FeatureInput {
            name: "datum-base".into(),
            selections: vec![saved.id.clone()],
            protect: true,
            constraints: vec![local],
            source_bindings: vec![source_binding],
            description: None,
            kind: None,
        },
        &FeatureLimits::default(),
    )
    .unwrap();
    assert_eq!(published.feature.id, "f0001");
    let model = published.model;
    let original_head = head(&document);
    let external = Requirement {
        id: "datum-span".into(),
        purpose: "Preserve the one millimetre datum span".into(),
        class: RequirementClass::HardGeometry,
        feature_ids: vec!["f0001".into()],
        stage: AcceptanceStage::AfterFinishing,
        criterion: Criterion::Dimension {
            nominal_mm: 1.,
            minimum_mm: 0.99,
            maximum_mm: 1.01,
        },
        evidence_method: "caliper".into(),
        origin: RequirementOrigin {
            document: brief_ref.clone(),
            pointer: "/interfaces/0/dims/span".into(),
            conversation: "design-thread-42".into(),
        },
        qualification: None,
    };
    let req = request(
        &s,
        &model,
        "3mf",
        "allow_reported",
        None,
        vec![external.clone()],
        json!({}),
    );
    let reply = export(&document, &model, &req);
    let record = record(&reply);
    let requirements: Vec<Requirement> =
        serde_json::from_value(record["requirements"].clone()).unwrap();
    assert_eq!(requirements.len(), 2);
    assert!(requirements.contains(&external));
    let local = requirements
        .iter()
        .find(|r| r.id == "keep-datum-surface")
        .unwrap();
    assert_eq!(local.feature_ids, vec!["f0001".to_string()]);
    assert_eq!(local.origin.pointer, "/features/0/constraints/0");
    assert_eq!(local.origin.conversation, "design-thread-42");
    assert_eq!(
        local.origin.document.path,
        PathBuf::from("revisions")
            .join(&model.revision)
            .join("record.json")
    );
    assert_eq!(local.origin.document.sha256, model.revision_sha256);
    assert_eq!(record["intent_audit"]["bound_sources"], 1);
    assert_eq!(record["intent_audit"]["source_carriers"], 1);
    let map: Value =
        serde_json::from_slice(&fs::read(member(&document, &record["feature_map"])).unwrap())
            .unwrap();
    let mapped = &map["features"][0];
    assert_eq!(mapped["feature_id"], "f0001");
    assert_eq!(mapped["protect"], true);
    assert_eq!(mapped["mapping"]["runs"], json!([[0, 1]]));
    assert_eq!(mapped["mapping"]["faces"], 1);
    assert_eq!(
        mapped["mapping"]["model_face_set_sha256"].as_str(),
        Some(saved.membership_sha256.as_str())
    );
    let mut domain = b"3dp/export-face-set/1\0".to_vec();
    domain.extend_from_slice(&1_u64.to_le_bytes());
    domain.extend_from_slice(&0_u64.to_le_bytes());
    assert_eq!(
        mapped["mapping"]["export_face_set_sha256"],
        hex_digest(&domain)
    );
    assert_eq!(
        mapped["lineage"]["source"]["selections"][0]["id"].as_str(),
        Some(saved.id.as_str())
    );
    assert_eq!(head(&document), original_head);
    assert_eq!(record["manufacturing_checks"], "unchecked");
}

#[test]
fn reported_attribute_loss_is_required_before_any_export_becomes_visible() {
    let s = Scratch::new("loss-refusal");
    let mut authored = one(false);
    authored.meshes[0].corner_uv0 = Some(vec![[0., 0.]; 12]);
    let (document, model) = create(&s, &authored);
    let original_head = head(&document);
    let req = request(&s, &model, "3mf", "require_none", None, vec![], json!({}));
    let error = export_from_request(
        &document,
        Some(&model.revision),
        &req,
        &ImportLimits::default(),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code, error.field.as_deref()),
        ("model_export_attribute_loss", 1, Some("attribute_loss"))
    );
    assert_eq!(head(&document), original_head);
    assert!(
        export_entries(&document).is_empty(),
        "partial stage or export was published"
    );
    assert_eq!(
        ModelBinding::from_status(&store::status(&document).unwrap()).unwrap(),
        model
    );
}
