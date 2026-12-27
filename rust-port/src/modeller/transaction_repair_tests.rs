//! FM08 exact-cleanup transaction tests through the real store, selection, feature, edit,
//! replay and undo pipeline. Root registers this as a `#[cfg(test)]` child of `transaction`
//! once `Operation::Repair { parameters: operations::RepairParams::ExactCleanup }` exists.
//! Every expectation is an actual stored outcome: reopened assets, feature states, head bytes.
use super::*;
use crate::modeller::check::{ShellScope, check_asset};
use crate::modeller::feature::{FeatureInput, FeatureState, declare_feature, resolve_features};
use crate::modeller::import::stl::parse_stl;
use crate::modeller::mesh::{ImportOptions, Mesh};
use crate::modeller::select::{Query, SelectOptions};
use crate::modeller::select_store::QueryProvenance;
use crate::modeller::spatial::FaceRef;
use std::fs;

type P = [f32; 3];
type Facet = ([P; 3], P);

/// A closed 1 x 1 x 2 box: 12 outward facets over these corners (the FM06 fixture).
const CORNERS: [P; 8] = [
    [0.0, 0.0, 0.0],
    [1.0, 0.0, 0.0],
    [1.0, 1.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, 0.0, 2.0],
    [1.0, 0.0, 2.0],
    [1.0, 1.0, 2.0],
    [0.0, 1.0, 2.0],
];
const BOX: [[usize; 3]; 12] = [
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
/// Parent faces of the damaged box that exact cleanup must remove: 6 duplicates box facet 4,
/// 13 is collinear with distinct corners, 14 repeats a corner.
const BAD: [usize; 3] = [6, 13, 14];
const NO_NORMAL: P = [0.0; 3];

struct TestDirectory(PathBuf);
impl TestDirectory {
    fn new() -> Self {
        let root = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-repair-tests"));
        let root = root.join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "Retained failed FM08 transaction test at {}",
                self.0.display()
            );
        } else {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn box_facets() -> Vec<Facet> {
    BOX.iter()
        .map(|face| (face.map(|i| CORNERS[i]), NO_NORMAL))
        .collect()
}

/// The closed box with the three exact defects: parent faces 0..=5 and 7..=12 are box facets
/// 0..=5 and 6..=11, so every box facet after the inserted duplicate shifts by one.
fn damaged_box(duplicate_normal: P) -> Vec<Facet> {
    let cube = box_facets();
    let mut facets = cube[..6].to_vec();
    facets.push((cube[4].0, duplicate_normal));
    facets.extend_from_slice(&cube[6..]);
    facets.push((
        [[0.0, 0.0, 0.0], [0.5, 0.0, 0.0], [1.0, 0.0, 0.0]],
        NO_NORMAL,
    ));
    facets.push((
        [[0.0, 0.0, 2.0], [0.0, 0.0, 2.0], [1.0, 1.0, 2.0]],
        NO_NORMAL,
    ));
    assert_eq!(facets.len(), 15);
    facets
}

fn binary_stl(facets: &[Facet]) -> Vec<u8> {
    let mut bytes = vec![0u8; 80];
    bytes.extend_from_slice(&(facets.len() as u32).to_le_bytes());
    for (corners, normal) in facets {
        for value in normal {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        for corner in corners {
            for value in corner {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        bytes.extend_from_slice(&0u16.to_le_bytes());
    }
    bytes
}

struct Fixture {
    scratch: TestDirectory,
    document: PathBuf,
    source: PathBuf,
    bytes: Vec<u8>,
    asset: ModelAsset,
    parent: ModelBinding,
}

fn create(name: &str, facets: &[Facet]) -> Fixture {
    let scratch = TestDirectory::new();
    let document = scratch.0.join("document");
    let source = scratch.0.join(name);
    let bytes = binary_stl(facets);
    fs::write(&source, &bytes).unwrap();
    let asset = parse_stl(
        &bytes,
        &ImportOptions {
            stl_unit_mm: Some(1.0),
            ..ImportOptions::default()
        },
    )
    .unwrap();
    assert_eq!(asset.objects.len(), 1);
    assert_eq!(asset.meshes[0].triangles.len(), facets.len());
    let parent = ModelBinding::from_status(
        &store::create_document(&document, &source, &bytes, "stl", &asset).unwrap(),
    )
    .unwrap();
    Fixture {
        scratch,
        document,
        source,
        bytes,
        asset,
        parent,
    }
}

fn faces(list: &[usize]) -> Vec<FaceRef> {
    list.iter()
        .map(|&face| FaceRef {
            object: 0,
            mesh: 0,
            face,
        })
        .collect()
}

fn save_faces(
    document: &Path,
    binding: &ModelBinding,
    asset: &ModelAsset,
    list: &[usize],
) -> SelectionRef {
    let refs = faces(list);
    let result = super::super::select::select(
        asset,
        &Query::Faces {
            faces: refs.clone(),
        },
        &SelectOptions::default(),
    )
    .unwrap();
    assert_eq!(result.set.len(), list.len());
    select_store::save_selection(
        document,
        binding,
        &result.set,
        QueryProvenance {
            request: json!({"kind":"faces","faces":refs}),
            query_sha256: result.report.query_sha256.clone(),
            bound_selections: vec![],
        },
        &result.report,
        None,
        &SelectionStoreLimits::default(),
    )
    .unwrap()
}

fn declare(
    document: &Path,
    parent: &ModelBinding,
    name: &str,
    selection: &SelectionRef,
    protect: bool,
) -> (ModelBinding, String) {
    let declared = declare_feature(
        document,
        parent,
        FeatureInput {
            constraints: vec![],
            source_bindings: vec![],
            name: name.into(),
            selections: vec![selection.id.clone()],
            protect,
            description: Some(format!("FM08 repair test feature {name}")),
            kind: None,
        },
        &FeatureLimits::default(),
    )
    .unwrap();
    (declared.model, declared.feature.id)
}

fn world_checks() -> RequiredChecks {
    RequiredChecks {
        checks: vec![
            CheckName::DegenerateFaces,
            CheckName::DuplicateFaces,
            CheckName::BoundaryEdges,
            CheckName::NonmanifoldEdges,
            CheckName::NonmanifoldVertices,
            CheckName::WindingCoherence,
            CheckName::ShellOrientation,
            CheckName::Intersections,
        ],
        options: CheckOptions {
            scope: ShellScope::World,
            ..CheckOptions::default()
        },
        tolerate: Vec::new(),
    }
}

fn repair_request(parent: &ModelBinding, selection: SelectionRef, id: &str) -> EditRequest {
    EditRequest {
        schema: EDIT_SCHEMA.into(),
        request_id: id.into(),
        expected_parent: parent.clone(),
        operations: vec![NamedOperation {
            id: "exact-cleanup".into(),
            selection: EditSelection::Stored { selection },
            edit: Operation::Repair {
                parameters: operations::RepairParams::ExactCleanup,
            },
        }],
        protect: vec![],
        propose: false,
        limits: EditLimits::default(),
        selection_limits: SelectionStoreLimits::default(),
        feature_limits: FeatureLimits::default(),
        publication_limits: PublicationLimits::default(),
        require: Some(world_checks()),
        observation: None,
    }
}

/// Independent expected child mesh: the parent mesh with the removed triangle rows and their
/// material and corner rows dropped, every retained row and the position table unchanged.
fn without(mesh: &Mesh, removed: &[usize]) -> Mesh {
    let kept: Vec<usize> = (0..mesh.triangles.len())
        .filter(|face| !removed.contains(face))
        .collect();
    fn rows<T: Copy>(table: &Option<Vec<T>>, kept: &[usize]) -> Option<Vec<T>> {
        table.as_ref().map(|rows| {
            kept.iter()
                .flat_map(|&face| rows[3 * face..3 * face + 3].iter().copied())
                .collect()
        })
    }
    Mesh {
        id: mesh.id.clone(),
        positions: mesh.positions.clone(),
        triangles: kept.iter().map(|&face| mesh.triangles[face]).collect(),
        corner_normals: rows(&mesh.corner_normals, &kept),
        corner_uv0: rows(&mesh.corner_uv0, &kept),
        corner_colours: rows(&mesh.corner_colours, &kept),
        face_materials: kept.iter().map(|&face| mesh.face_materials[face]).collect(),
    }
}

fn head_bytes(document: &Path) -> Vec<u8> {
    fs::read(document.join("model.json")).unwrap()
}

fn head(document: &Path) -> ModelBinding {
    ModelBinding::from_status(&store::status(document).unwrap()).unwrap()
}

#[test]
fn exact_cleanup_publishes_closed_box_with_exact_survivors_feature_states_replay_and_undo() {
    let fx = create("damaged-box.stl", &damaged_box(NO_NORMAL));
    let document = &fx.document;
    // Independent defect oracle: the imported parent really fails world-scope checks.
    let parent_check = check_asset(&fx.asset, &world_checks().options).unwrap();
    assert!(!parent_check.all_clear);
    for name in [CheckName::DuplicateFaces, CheckName::DegenerateFaces] {
        assert!(
            parent_check.section(name).unwrap().findings > 0,
            "{name:?} did not see the parent defect"
        );
    }

    // Features declared on the damaged parent: a protected top whose indices do not move, an
    // unprotected side after the inserted duplicate (parent 11, 12 -> child 10, 11) and an
    // unprotected feature made only of the faces cleanup removes.
    let top = save_faces(document, &fx.parent, &fx.asset, &[2, 3]);
    let side = save_faces(document, &fx.parent, &fx.asset, &[11, 12]);
    let bad = save_faces(document, &fx.parent, &fx.asset, &BAD);
    let (parent, top_id) = declare(document, &fx.parent, "box-top", &top, true);
    let (parent, side_id) = declare(document, &parent, "box-side", &side, false);
    let (parent, bad_id) = declare(document, &parent, "defects", &bad, false);
    let selection = save_faces(document, &parent, &fx.asset, &BAD);
    let request = repair_request(&parent, selection, "exact-cleanup-box");

    let published = edit(document, &request).unwrap();
    assert!(!published.replayed);
    assert_ne!(published.resulting, parent);
    assert_eq!(published.current_head, published.resulting);
    assert_eq!(head(document), published.resulting);
    // The publication's own required checks ran at world scope and were clear.
    assert_eq!(published.effects["checks"]["scope"], "world");
    assert_eq!(published.effects["checks"]["all_clear"], true);

    let (child, child_status) = store::load_document_with_status(
        document,
        Some(&published.resulting.revision),
        &ImportLimits::default(),
    )
    .unwrap();
    assert_eq!(
        ModelBinding::from_status(&child_status).unwrap(),
        published.resulting
    );
    assert_eq!(child.objects, fx.asset.objects);
    assert_eq!(child.materials, fx.asset.materials);
    assert_eq!(child.meshes.len(), 1);
    assert_eq!(child.meshes[0].triangles.len(), 12);
    // Exact survivors: every kept row, material and corner row, and the whole position table.
    assert_eq!(child.meshes[0], without(&fx.asset.meshes[0], &BAD));
    // The duplicate's survivor is the unselected parent face 4, still at child index 4.
    assert_eq!(
        child.meshes[0].triangles[4],
        fx.asset.meshes[0].triangles[4]
    );
    // Independent postcondition on the reopened child: one closed, clear world solid.
    let child_check = check_asset(&child, &world_checks().options).unwrap();
    assert!(child_check.all_clear, "{child_check:?}");
    assert_eq!(child_check.inventory.closed_shells, 1);

    // Feature states: exact carries for survivors (with the shifted side remapped), and the
    // removed-only feature unresolved rather than transferred to the duplicate's survivor.
    let (_, child_record) = store::read_records(
        document,
        Some(&published.resulting.revision),
        &ImportLimits::default(),
    )
    .unwrap();
    assert_eq!(child_record.feature_states.len(), 3);
    let state = |id: &str| {
        child_record
            .feature_states
            .iter()
            .find(|s| s.feature_id() == id)
            .unwrap_or_else(|| panic!("no state for {id}"))
            .clone()
    };
    for (id, protect) in [(&top_id, true), (&side_id, false)] {
        let FeatureState::Carried(carried) = state(id) else {
            panic!("{id} was not carried exactly");
        };
        assert_eq!(carried.parent, parent);
        assert_eq!(carried.edit_request_id, "exact-cleanup-box");
        assert_eq!(carried.protect, protect);
        assert_eq!(carried.faces, 2);
        assert_eq!(carried.changed_members, 0);
        assert_eq!(
            carried.before_geometry_sha256,
            carried.after_geometry_sha256
        );
    }
    let FeatureState::Unresolved(removed) = state(&bad_id) else {
        panic!("a feature of removed faces must not be carried");
    };
    assert_eq!((removed.parent_faces, removed.removed_members), (3, 3));
    assert_eq!(removed.parent, parent);
    let resolved = resolve_features(
        document,
        &child_record,
        &published.resulting,
        &child,
        &FeatureLimits::default(),
    )
    .unwrap();
    let members = |id: &str| match &resolved
        .iter()
        .find(|f| f.feature_id == id)
        .expect("resolved feature")
        .status
    {
        Resolution::Resolved { set, .. } => set.faces().to_vec(),
        Resolution::Unresolved { reason } => panic!("{id} unresolved: {reason}"),
    };
    assert_eq!(members(&top_id), faces(&[2, 3]));
    assert_eq!(members(&side_id), faces(&[10, 11]));
    for (child_face, parent_face) in [(10, 11), (11, 12)] {
        assert_eq!(
            child.meshes[0].triangles[child_face],
            fx.asset.meshes[0].triangles[parent_face]
        );
    }

    // Identical retry replays without advancing; changed content under the same ID conflicts.
    let stable = head_bytes(document);
    let replay = edit(document, &request).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.resulting, published.resulting);
    assert_eq!(head_bytes(document), stable);
    let mut changed = request.clone();
    changed.limits.max_examples += 1;
    assert_eq!(edit(document, &changed).unwrap_err().exit_code, 5);
    assert_eq!(head_bytes(document), stable);

    // Undo restores the damaged parent geometry exactly; the source bytes never change.
    let undone = undo(
        document,
        &UndoRequest {
            schema: UNDO_SCHEMA.into(),
            request_id: "undo-exact-cleanup".into(),
            expected_parent: published.resulting.clone(),
            limits: PublicationLimits::default(),
        },
    )
    .unwrap();
    assert_eq!(head(document), undone.resulting);
    let restored = store::load_document(
        document,
        Some(&undone.resulting.revision),
        &ImportLimits::default(),
    )
    .unwrap();
    assert_eq!(restored, fx.asset);
    assert_eq!(fs::read(&fx.source).unwrap(), fx.bytes);
    drop(fx.scratch);
}

#[test]
fn repair_requires_one_operation_and_complete_world_all_object_checks_before_publication() {
    let fx = create("damaged-box.stl", &damaged_box(NO_NORMAL));
    let document = &fx.document;
    let selection = save_faces(document, &fx.parent, &fx.asset, &BAD);
    let base = repair_request(&fx.parent, selection, "unused");
    assert!(validate_request(&base).is_ok());
    let stable = head_bytes(document);

    let mut cases: Vec<(&str, EditRequest)> = Vec::new();
    let mut no_checks = base.clone();
    no_checks.require = None;
    cases.push(("require", no_checks));
    let mut missing = base.clone();
    missing
        .require
        .as_mut()
        .unwrap()
        .checks
        .retain(|&name| name != CheckName::Intersections);
    cases.push(("require.checks", missing));
    let mut per_object = base.clone();
    per_object.require.as_mut().unwrap().options.scope = ShellScope::PerObject;
    cases.push(("require.options.scope", per_object));
    let mut within = base.clone();
    within
        .require
        .as_mut()
        .unwrap()
        .options
        .intersections
        .as_mut()
        .unwrap()
        .scope = IntersectionScope::WithinObjects;
    cases.push(("require.options.intersections", within));
    let mut unchecked = base.clone();
    unchecked.require.as_mut().unwrap().options.intersections = None;
    cases.push(("require.options.intersections", unchecked));
    for (index, (field, mut request)) in cases.into_iter().enumerate() {
        request.request_id = format!("incomplete-checks-{index}");
        let error = edit(document, &request).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("edit_postcondition_unchecked", 1),
            "case {index}: {error:?}"
        );
        assert_eq!(
            error.field.as_deref(),
            Some(field),
            "case {index}: {error:?}"
        );
        assert_eq!(head_bytes(document), stable, "case {index} published");
    }

    // Exactly one repair operation per request.
    let mut batch = base.clone();
    batch.request_id = "repair-batch".into();
    let mut second = batch.operations[0].clone();
    second.id = "second-cleanup".into();
    batch.operations.push(second);
    let error = edit(document, &batch).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code, error.field.as_deref()),
        ("edit_invalid", 2, Some("operations"))
    );
    assert_eq!(head_bytes(document), stable);
    assert_eq!(head(document), fx.parent);
    assert_eq!(
        store::load_document(document, None, &ImportLimits::default()).unwrap(),
        fx.asset
    );
}

#[test]
fn cleanup_that_leaves_an_actually_open_box_is_not_published() {
    // Box facet 3 (half the top) is missing; parent 11 duplicates box facet 4. Removing the
    // duplicate is a valid exact cleanup, but the result is still open, so the required
    // world checks must refuse publication.
    let cube = box_facets();
    let mut facets: Vec<Facet> = cube
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != 3)
        .map(|(_, f)| *f)
        .collect();
    facets.push((cube[4].0, NO_NORMAL));
    let fx = create("open-box.stl", &facets);
    let document = &fx.document;
    let selection = save_faces(document, &fx.parent, &fx.asset, &[11]);
    let stable = head_bytes(document);
    let error = edit(
        document,
        &repair_request(&fx.parent, selection, "open-box-cleanup"),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("edit_postcondition_failed", 1),
        "{error:?}"
    );
    assert!(error.message.contains("BoundaryEdges"), "{error:?}");
    assert_eq!(head_bytes(document), stable);
    assert_eq!(head(document), fx.parent);
    // Independent oracle: the cleaned candidate really is open.
    let mut cleaned = fx.asset.clone();
    cleaned.meshes[0] = without(&fx.asset.meshes[0], &[11]);
    let check = check_asset(&cleaned, &world_checks().options).unwrap();
    assert!(check.section(CheckName::BoundaryEdges).unwrap().findings > 0);
}

#[test]
fn protected_or_attribute_conflicting_removal_refuses_without_publication() {
    // A protected feature containing the duplicate: exact cleanup must not remove it.
    let fx = create("damaged-box.stl", &damaged_box(NO_NORMAL));
    let document = &fx.document;
    let guard = save_faces(document, &fx.parent, &fx.asset, &[6]);
    let (parent, _) = declare(document, &fx.parent, "guarded-duplicate", &guard, true);
    let selection = save_faces(document, &parent, &fx.asset, &BAD);
    let stable = head_bytes(document);
    let error = edit(
        document,
        &repair_request(&parent, selection, "protected-removal"),
    )
    .unwrap_err();
    // The shared operation contract refuses a protected parent selection before the kernel.
    assert_eq!(
        (error.code.as_str(), error.exit_code, error.field.as_deref()),
        ("edit_invalid", 2, Some("faces")),
        "{error:?}"
    );
    assert!(error.message.contains("protected"), "{error:?}");
    assert_eq!(head_bytes(document), stable);
    assert_eq!(head(document), parent);

    // The same exact-coordinate duplicate with a different advisory STL normal (stored as its
    // corner normals) is not an exact duplicate: no survivor is chosen and nothing publishes.
    let fx = create("conflicting-duplicate.stl", &damaged_box([0.0, 0.0, 1.0]));
    let document = &fx.document;
    let normals = fx.asset.meshes[0].corner_normals.as_ref().unwrap();
    assert_ne!(normals[3 * 6], normals[3 * 4]);
    let selection = save_faces(document, &fx.parent, &fx.asset, &BAD);
    let stable = head_bytes(document);
    let error = edit(
        document,
        &repair_request(&fx.parent, selection, "attribute-conflict"),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("edit_repair_refused", 1),
        "{error:?}"
    );
    assert!(error.message.contains("corner normal"), "{error:?}");
    assert_eq!(head_bytes(document), stable);
    assert_eq!(head(document), fx.parent);
}
