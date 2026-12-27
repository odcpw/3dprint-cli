//! FM07 constructive-union transaction tests through the real STL import, store, selection,
//! feature, edit/propose/accept, lineage, replay and undo pipeline with the ACTUAL companion
//! Boolean worker. Root registers this as a `#[cfg(test)]` child of `transaction` with
//! `Operation::Construct { parameters: ConstructParams }`. Analytic fixture only: it shows the
//! transaction contract, not a production base for a real sculpture.
use super::*;
use crate::modeller::check::{CheckReport, ShellScope, check_asset};
use crate::modeller::feature::{FeatureInput, FeatureState, declare_feature};
use crate::modeller::import::stl::parse_stl;
use crate::modeller::lineage::{FaceClass, LineageMethod};
use crate::modeller::mesh::{IDENTITY, ImportOptions, Matrix4, Mesh};
use crate::modeller::operations::{ConstructOp, KernelLimits, PrimitiveParams, PrimitiveShape};
use crate::modeller::select::{Query, SelectOptions};
use crate::modeller::select_store::QueryProvenance;
use crate::modeller::spatial::FaceRef;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The single integration point for the real companion Boolean worker. Root wires it to the
/// worker test helper, which must configure the actual backend (or fail the test); it must
/// never substitute a successful result.
fn ensure_construct_worker() {
    super::transaction_construct::ensure_test_worker();
}

type P = [f32; 3];

/// The "sculpture": a closed 1 x 1 x 2 box (the FM06/FM08 fixture corners and outward facets).
/// Faces 0, 1 are its bottom (z = 0), 2, 3 its top (z = 2), 4..=11 its sides.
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
const BOTTOM: [usize; 2] = [0, 1];
const TOP: [usize; 2] = [2, 3];
const SIDE: usize = 4; // crosses the base top plane z = 0.5, so a union must split it

/// Base plate centred under the sculpture: z in [-0.5, 0.5], so it overlaps the sculpture's
/// lowest 0.5 mm (attached by positive volume, not by touching).
const BASE_Z_MIN: f64 = -0.5;
const BASE_HEIGHT: f64 = 1.0;
const BASE_TOP: f64 = BASE_Z_MIN + BASE_HEIGHT;
/// Base depth (y) stays fixed; the workflow changes only the base width (x).
const BASE_DEPTH: f64 = 2.0;

fn cube_stl(facets: &[[usize; 3]]) -> Vec<u8> {
    let mut bytes = vec![0u8; 80];
    bytes.extend_from_slice(&(facets.len() as u32).to_le_bytes());
    for face in facets {
        bytes.extend_from_slice(&[0u8; 12]);
        for &corner in face {
            for value in CORNERS[corner] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        bytes.extend_from_slice(&0u16.to_le_bytes());
    }
    bytes
}

struct TestDirectory(PathBuf);
impl TestDirectory {
    fn new() -> Self {
        let root = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-construct-tests"));
        let root = root.join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "Retained failed FM07 construct test at {}",
                self.0.display()
            );
        } else {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

struct Fixture {
    _scratch: TestDirectory,
    document: PathBuf,
    source: PathBuf,
    bytes: Vec<u8>,
    asset: ModelAsset,
    parent: ModelBinding,
}

/// Import through the real STL path; `transform` optionally replaces the identity placement.
fn create(facets: &[[usize; 3]], transform: Option<Matrix4>) -> Fixture {
    let scratch = TestDirectory::new();
    let document = scratch.0.join("document");
    let source = scratch.0.join("sculpture.stl");
    let bytes = cube_stl(facets);
    fs::write(&source, &bytes).unwrap();
    let mut asset = parse_stl(
        &bytes,
        &ImportOptions {
            stl_unit_mm: Some(1.0),
            ..ImportOptions::default()
        },
    )
    .unwrap();
    assert_eq!(asset.objects.len(), 1);
    assert_eq!(asset.objects[0].transform, IDENTITY);
    if let Some(transform) = transform {
        asset.objects[0].transform = transform;
    }
    let parent = ModelBinding::from_status(
        &store::create_document(&document, &source, &bytes, "stl", &asset).unwrap(),
    )
    .unwrap();
    Fixture {
        _scratch: scratch,
        document,
        source,
        bytes,
        asset,
        parent,
    }
}

fn f(face: usize) -> FaceRef {
    FaceRef {
        object: 0,
        mesh: 0,
        face,
    }
}

fn save_faces(
    document: &Path,
    binding: &ModelBinding,
    asset: &ModelAsset,
    list: &[usize],
) -> SelectionRef {
    let refs: Vec<FaceRef> = list.iter().map(|&face| f(face)).collect();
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

fn whole(fx: &Fixture, parent: &ModelBinding) -> SelectionRef {
    let all: Vec<usize> = (0..fx.asset.meshes[0].triangles.len()).collect();
    save_faces(&fx.document, parent, &fx.asset, &all)
}

fn declare(
    fx: &Fixture,
    parent: &ModelBinding,
    name: &str,
    faces: &[usize],
    protect: bool,
) -> (ModelBinding, String) {
    declare_kind(fx, parent, name, faces, protect, None)
}

fn declare_kind(
    fx: &Fixture,
    parent: &ModelBinding,
    name: &str,
    faces: &[usize],
    protect: bool,
    kind: Option<&str>,
) -> (ModelBinding, String) {
    let selection = save_faces(&fx.document, parent, &fx.asset, faces);
    let declared = declare_feature(
        &fx.document,
        parent,
        FeatureInput {
            constraints: vec![],
            source_bindings: vec![],
            name: name.into(),
            selections: vec![selection.id],
            protect,
            description: Some(format!("FM07 construct test feature {name}")),
            kind: kind.map(str::to_owned),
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

/// A box base centred under the sculpture: variable width (x), fixed depth (y) and height.
fn base(width_mm: f64, z_min_mm: f64) -> PrimitiveParams {
    PrimitiveParams {
        id: format!("base-{width_mm}"),
        shape: PrimitiveShape::Box,
        center_xy_mm: [0.5, 0.5],
        z_min_mm,
        width_mm,
        depth_mm: BASE_DEPTH,
        height_mm: BASE_HEIGHT,
        material: None,
    }
}

fn construct_request(
    parent: &ModelBinding,
    selection: SelectionRef,
    id: &str,
    primitive: PrimitiveParams,
    propose: bool,
) -> EditRequest {
    EditRequest {
        schema: EDIT_SCHEMA.into(),
        request_id: id.into(),
        expected_parent: parent.clone(),
        operations: vec![NamedOperation {
            id: "attached-base".into(),
            selection: EditSelection::Stored { selection },
            edit: Operation::Construct {
                parameters: ConstructParams {
                    operation: ConstructOp::Union,
                    primitive,
                    limits: KernelLimits::default(),
                },
            },
        }],
        protect: vec![],
        propose,
        limits: EditLimits::default(),
        selection_limits: SelectionStoreLimits::default(),
        feature_limits: FeatureLimits::default(),
        publication_limits: PublicationLimits::default(),
        require: Some(world_checks()),
        observation: None,
    }
}

fn head_bytes(document: &Path) -> Vec<u8> {
    fs::read(document.join("model.json")).unwrap()
}
fn head(document: &Path) -> ModelBinding {
    ModelBinding::from_status(&store::status(document).unwrap()).unwrap()
}
/// A refused request leaves the head bytes, the stored head binding and the source unchanged.
fn assert_unpublished(fx: &Fixture, stable: &[u8], parent: &ModelBinding) {
    assert_eq!(head_bytes(&fx.document), stable);
    assert_eq!(&head(&fx.document), parent);
    assert_eq!(fs::read(&fx.source).unwrap(), fx.bytes);
}
fn revision_inventory(document: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(document.join("revisions"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    names
}

// ------------------------------------------------------------------ independent oracles

fn corners(mesh: &Mesh, face: usize) -> [[f64; 3]; 3] {
    mesh.triangles[face].map(|i| mesh.positions[i as usize])
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn area(t: [[f64; 3]; 3]) -> f64 {
    let n = cross(
        std::array::from_fn(|k| t[1][k] - t[0][k]),
        std::array::from_fn(|k| t[2][k] - t[0][k]),
    );
    (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt() / 2.0
}
fn signed_volume(mesh: &Mesh) -> f64 {
    (0..mesh.triangles.len())
        .map(|face| {
            let [a, b, c] = corners(mesh, face);
            let n = cross(b, c);
            (a[0] * n[0] + a[1] * n[1] + a[2] * n[2]) / 6.0
        })
        .sum()
}
fn bounds(mesh: &Mesh) -> [[f64; 3]; 2] {
    let mut out = [[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]];
    for face in 0..mesh.triangles.len() {
        for p in corners(mesh, face) {
            for k in 0..3 {
                out[0][k] = out[0][k].min(p[k]);
                out[1][k] = out[1][k].max(p[k]);
            }
        }
    }
    out
}
/// Area of faces lying exactly in the plane z = `z`, and of faces wholly above it.
fn area_at_and_above(mesh: &Mesh, z: f64) -> (f64, f64) {
    let (mut at, mut above) = (0.0, 0.0);
    for face in 0..mesh.triangles.len() {
        let t = corners(mesh, face);
        if t.iter().all(|p| p[2] == z) {
            at += area(t);
        } else if t.iter().all(|p| p[2] >= z) {
            above += area(t);
        }
    }
    (at, above)
}
/// Complete shell inventory: every shell closed, exactly one even-depth (solid) shell; odd
/// depths (cavities) are allowed.
fn assert_one_solid_shell(report: &CheckReport) {
    assert!(report.all_clear, "{report:?}");
    assert!(!report.shells_truncated);
    assert_eq!(report.inventory.closed_shells, report.shells.len() as u64);
    assert!(report.shells.iter().all(|s| s.closed));
    let solids = report
        .shells
        .iter()
        .filter(|s| s.nesting_depth.is_some_and(|d| d % 2 == 0))
        .count();
    assert_eq!(solids, 1, "{:?}", report.shells);
    assert!(report.shells.iter().all(|s| s.nesting_depth.is_some()));
}

/// Everything the positive test asserts about one published (or proposed) union.
fn inspect_union(
    fx: &Fixture,
    parent: &ModelBinding,
    child: &ModelBinding,
    width: f64,
) -> (Mesh, crate::modeller::document::RevisionRecord) {
    let (asset, status) = store::load_document_with_status(
        &fx.document,
        Some(&child.revision),
        &ImportLimits::default(),
    )
    .unwrap();
    assert_eq!(&ModelBinding::from_status(&status).unwrap(), child);
    assert_eq!(asset.objects.len(), 1);
    assert_eq!(asset.objects[0].transform, IDENTITY);
    let mesh = asset.meshes[asset.objects[0].mesh].clone();
    let (half_x, half_y) = (width / 2.0, BASE_DEPTH / 2.0);
    // Independent geometry oracle: exact extents, volume, base top ring and sculpture above it.
    assert_eq!(
        bounds(&mesh),
        [
            [0.5 - half_x, 0.5 - half_y, BASE_Z_MIN],
            [0.5 + half_x, 0.5 + half_y, 2.0]
        ]
    );
    let expected_volume = width * BASE_DEPTH * BASE_HEIGHT + 1.0 * 1.0 * (2.0 - BASE_TOP);
    assert!((signed_volume(&mesh) - expected_volume).abs() < 1e-9);
    let (ring, above) = area_at_and_above(&mesh, BASE_TOP);
    assert!(
        (ring - (width * BASE_DEPTH - 1.0)).abs() < 1e-9,
        "base top ring {ring}"
    );
    // Sculpture above the base: top 1 x 1 plus four 1 x 1.5 sides.
    assert!(
        (above - (1.0 + 4.0 * (2.0 - BASE_TOP))).abs() < 1e-9,
        "above {above}"
    );
    // Reopened all-eight world/all-object checks, one solid shell, complete inventory.
    let reopened = check_asset(&asset, &world_checks().options).unwrap();
    assert_eq!(reopened.scope, ShellScope::World);
    assert_one_solid_shell(&reopened);

    // Stored CSR: ExactBoolean; source faces keep exact ancestry, generated base faces none.
    let (_, parent_record) = store::read_records(
        &fx.document,
        Some(&parent.revision),
        &ImportLimits::default(),
    )
    .unwrap();
    let (_, record) = store::read_records(
        &fx.document,
        Some(&child.revision),
        &ImportLimits::default(),
    )
    .unwrap();
    let stored = record.lineage.as_ref().expect("construct lineage");
    let csr = lineage_store::read_lineage(
        &fx.document,
        stored,
        parent,
        &parent_record,
        &LineageStoreLimits::default(),
    )
    .unwrap();
    assert_eq!(csr.methods, vec![LineageMethod::ExactBoolean]);
    assert!(csr.projection.is_empty());
    assert_eq!(csr.source_table.len(), 1);
    assert_eq!(&csr.source_table[0].revision, parent);
    assert_eq!(
        csr.source_table[0].positions_sha256,
        parent_record.meshes[0].positions.sha256
    );
    assert_eq!(csr.classes.len(), mesh.triangles.len());
    let pm = &fx.asset.meshes[0];
    let (mut unchanged, mut split, mut generated) = (Vec::new(), 0, 0);
    for child_face in 0..csr.classes.len() {
        let ancestors =
            &csr.entries[csr.offsets[child_face] as usize..csr.offsets[child_face + 1] as usize];
        match csr.classes[child_face] {
            FaceClass::Unchanged => {
                assert_eq!(ancestors.len(), 1);
                let source = ancestors[0].face as usize;
                assert_eq!(corners(&mesh, child_face), corners(pm, source));
                assert_eq!(mesh.face_materials[child_face], pm.face_materials[source]);
                unchanged.push(source);
            }
            FaceClass::Split => {
                assert_eq!(ancestors.len(), 1);
                split += 1;
            }
            FaceClass::Generated(_) => {
                assert!(
                    ancestors.is_empty(),
                    "generated face {child_face} has a source"
                );
                generated += 1;
            }
            ref other => panic!("unexpected class {other:?} for child face {child_face}"),
        }
    }
    // The union retains source surface (the untouched sculpture top at least) and adds base.
    unchanged.sort_unstable();
    assert!(TOP.iter().all(|t| unchanged.contains(t)), "{unchanged:?}");
    assert!(unchanged.iter().all(|s| !BOTTOM.contains(s)));
    assert!(split > 0 && generated > 0);
    assert_eq!(csr.corner_traces.len(), split);
    (mesh, record)
}

#[test]
fn attached_base_union_keeps_protected_top_and_width_change_from_same_parent_preserves_height() {
    ensure_construct_worker();
    let fx = create(&BOX, None);
    // The imported parent is itself one clear solid.
    assert_one_solid_shell(&check_asset(&fx.asset, &world_checks().options).unwrap());
    let (parent, top_id) = declare(&fx, &fx.parent, "sculpture-top", &TOP, true);
    let (parent, bottom_id) = declare(&fx, &parent, "sculpture-bottom", &BOTTOM, false);

    // Two proposals from the SAME parent: the head never moves until one is accepted.
    let narrow = construct_request(
        &parent,
        whole(&fx, &parent),
        "base-w2",
        base(2.0, BASE_Z_MIN),
        true,
    );
    let first = edit(&fx.document, &narrow).unwrap();
    assert!(!first.replayed);
    assert_eq!(first.current_head, parent);
    assert_eq!(first.effects["checks"]["scope"], "world");
    assert_eq!(first.effects["checks"]["all_clear"], true);
    let stable = head_bytes(&fx.document);
    let replay = edit(&fx.document, &narrow).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.resulting, first.resulting);
    assert_eq!(head_bytes(&fx.document), stable);
    let wide = construct_request(
        &parent,
        whole(&fx, &parent),
        "base-w3",
        base(3.0, BASE_Z_MIN),
        true,
    );
    let second = edit(&fx.document, &wide).unwrap();
    assert_eq!(second.current_head, parent);
    assert_ne!(second.resulting, first.resulting);

    let (narrow_mesh, narrow_record) = inspect_union(&fx, &parent, &first.resulting, 2.0);
    let (wide_mesh, wide_record) = inspect_union(&fx, &parent, &second.resulting, 3.0);
    // Width (x) changed; depth (y), height (z) and the sculpture above the base did not.
    let (narrow_bounds, wide_bounds) = (bounds(&narrow_mesh), bounds(&wide_mesh));
    assert!(wide_bounds[0][0] < narrow_bounds[0][0] && wide_bounds[1][0] > narrow_bounds[1][0]);
    for axis in [1, 2] {
        assert_eq!(narrow_bounds[0][axis], wide_bounds[0][axis]);
        assert_eq!(narrow_bounds[1][axis], wide_bounds[1][axis]);
    }
    assert_eq!(
        area_at_and_above(&narrow_mesh, BASE_TOP).1,
        area_at_and_above(&wide_mesh, BASE_TOP).1
    );
    for record in [&narrow_record, &wide_record] {
        let state = |id: &str| {
            record
                .feature_states
                .iter()
                .find(|s| s.feature_id() == id)
                .unwrap_or_else(|| panic!("no state for {id}"))
                .clone()
        };
        let FeatureState::Carried(top) = state(&top_id) else {
            panic!("the protected sculpture top was not carried exactly");
        };
        assert_eq!(
            (top.parent.clone(), top.protect, top.faces),
            (parent.clone(), true, 2)
        );
        assert_eq!(top.changed_members, 0);
        assert_eq!(top.before_geometry_sha256, top.after_geometry_sha256);
        let FeatureState::Unresolved(bottom) = state(&bottom_id) else {
            panic!("the sculpture bottom buried in the base cannot be carried");
        };
        assert_eq!((bottom.parent_faces, bottom.removed_members), (2, 2));
    }

    // Accept the wider proposal, then undo back to the sculpture's exact geometry.
    let accepted = accept(
        &fx.document,
        &AcceptRequest {
            schema: ACCEPT_SCHEMA.into(),
            request_id: "accept-base-w3".into(),
            expected_parent: parent.clone(),
            proposal: second.resulting.clone(),
            limits: PublicationLimits::default(),
        },
    )
    .unwrap();
    assert_eq!(head(&fx.document), accepted.resulting);
    let undone = undo(
        &fx.document,
        &UndoRequest {
            schema: UNDO_SCHEMA.into(),
            request_id: "undo-base-w3".into(),
            expected_parent: accepted.resulting.clone(),
            limits: PublicationLimits::default(),
        },
    )
    .unwrap();
    assert_eq!(head(&fx.document), undone.resulting);
    let restored = store::load_document(
        &fx.document,
        Some(&undone.resulting.revision),
        &ImportLimits::default(),
    )
    .unwrap();
    assert_eq!(restored, fx.asset);
    assert_eq!(fs::read(&fx.source).unwrap(), fx.bytes);
}

#[test]
fn detached_base_and_protected_altered_face_refuse_without_publication() {
    ensure_construct_worker();
    // A base 4 mm below the sculpture shares no volume with it: a two-part "union" refuses.
    let fx = create(&BOX, None);
    let stable = head_bytes(&fx.document);
    let error = edit(
        &fx.document,
        &construct_request(
            &fx.parent,
            whole(&fx, &fx.parent),
            "detached",
            base(2.0, -5.0),
            false,
        ),
    )
    .unwrap_err();
    assert_eq!(error.code, "edit_construct_detached", "{error:?}");
    assert_unpublished(&fx, &stable, &fx.parent);

    // A protected sculpture side crosses the base top plane, so the union would split it.
    let fx = create(&BOX, None);
    let (parent, _) = declare(&fx, &fx.parent, "protected-side", &[SIDE], true);
    let stable = head_bytes(&fx.document);
    let error = edit(
        &fx.document,
        &construct_request(
            &parent,
            whole(&fx, &parent),
            "protected-side",
            base(2.0, BASE_Z_MIN),
            false,
        ),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_construct_refused", Some("protected")),
        "{error:?}"
    );
    assert_unpublished(&fx, &stable, &parent);
}

#[test]
fn coincident_union_cannot_publish_a_retriangulated_no_op() {
    ensure_construct_worker();
    let fx = create(&BOX, None);
    let stable = head_bytes(&fx.document);
    let revisions = revision_inventory(&fx.document);
    // Exactly the same closed 1 x 1 x 2 box as the real imported STL source.
    // The worker can return both source and generated face relations after
    // retriangulation, but enclosed material volume remains exactly 2 mm^3.
    let coincident = PrimitiveParams {
        id: "coincident-source-box".into(),
        shape: PrimitiveShape::Box,
        center_xy_mm: [0.5, 0.5],
        z_min_mm: 0.0,
        width_mm: 1.0,
        depth_mm: 1.0,
        height_mm: 2.0,
        material: None,
    };
    let failure = edit(
        &fx.document,
        &construct_request(
            &fx.parent,
            whole(&fx, &fx.parent),
            "coincident-union",
            coincident,
            false,
        ),
    )
    .unwrap_err();
    assert_eq!(failure.code, "edit_construct_no_attachment", "{failure:?}");
    assert!(failure.message.contains("volume"), "{failure:?}");
    assert_unpublished(&fx, &stable, &fx.parent);
    assert_eq!(revision_inventory(&fx.document), revisions);
}

#[test]
fn construct_input_check_honors_caller_shell_inventory_limit_above_64() {
    let fx = create(&BOX, None);
    let mut asset = fx.asset.clone();
    // One shared analytic 1 x 1 x 2 box mesh, instantiated as 65 disjoint
    // closed world shells. Object 0 stays identity-placed and is the selection.
    for i in 1..65 {
        let mut object = asset.objects[0].clone();
        object.id = format!("shell-{i}");
        object.name = object.id.clone();
        object.transform[0][3] = 4.0 * i as f64;
        asset.objects.push(object);
    }
    assert_eq!(asset.objects.len(), 65);
    let mut required = world_checks();
    required.options.limits.max_shell_records = 65;
    let mut work = Work::new(&EditLimits::default()).unwrap();
    let measured =
        super::transaction_construct::check_parent(&asset, &required, 0, true, &mut work)
            .unwrap()
            .expect("union input volume must be measured");
    assert!(
        (measured.mm3 - 2.0).abs() <= measured.error_mm3,
        "selected box volume {} +/- {}",
        measured.mm3,
        measured.error_mm3
    );

    // An explicitly insufficient caller inventory remains a located refusal;
    // the proof never treats a truncated list as complete.
    required.options.limits.max_shell_records = 64;
    let mut work = Work::new(&EditLimits::default()).unwrap();
    let failure = super::transaction_construct::check_parent(&asset, &required, 0, true, &mut work)
        .err()
        .expect("truncated input shell inventory must refuse");
    assert_eq!(
        failure.code, "edit_construct_attachment_unchecked",
        "{failure:?}"
    );
}

#[test]
fn invalid_parent_selection_placement_and_check_scope_refuse_before_publication() {
    // No worker is required: every case must refuse on its own precheck.
    // 1. An open parent (one top facet missing) is not a solid to union with.
    let open: Vec<[usize; 3]> = BOX
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != 3)
        .map(|(_, f)| *f)
        .collect();
    let fx = create(&open, None);
    let stable = head_bytes(&fx.document);
    let error = edit(
        &fx.document,
        &construct_request(
            &fx.parent,
            whole(&fx, &fx.parent),
            "open-parent",
            base(2.0, BASE_Z_MIN),
            false,
        ),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code, error.field.as_deref()),
        ("edit_construct_input_invalid", 1, Some("require")),
        "{error:?}"
    );
    assert!(error.message.contains("BoundaryEdges"), "{error:?}");
    assert!(error.message.contains("no Boolean was run"), "{error:?}");
    assert_unpublished(&fx, &stable, &fx.parent);

    // 2. Not exactly one complete object, and 3. a non-identity initial placement.
    let fx = create(&BOX, None);
    let stable = head_bytes(&fx.document);
    let partial = save_faces(&fx.document, &fx.parent, &fx.asset, &[0, 1, 2]);
    let error = edit(
        &fx.document,
        &construct_request(
            &fx.parent,
            partial,
            "partial-object",
            base(2.0, BASE_Z_MIN),
            false,
        ),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_construct_refused", Some("selected")),
        "{error:?}"
    );
    assert_unpublished(&fx, &stable, &fx.parent);
    let mut moved = IDENTITY;
    moved[0][3] = 3.0;
    let fx = create(&BOX, Some(moved));
    let stable = head_bytes(&fx.document);
    let error = edit(
        &fx.document,
        &construct_request(
            &fx.parent,
            whole(&fx, &fx.parent),
            "placed",
            base(2.0, BASE_Z_MIN),
            false,
        ),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_construct_refused", Some("selected.object.transform")),
        "{error:?}"
    );
    assert_unpublished(&fx, &stable, &fx.parent);

    // 4. All eight checks at world scope with all-object intersections are mandatory.
    let fx = create(&BOX, None);
    let stable = head_bytes(&fx.document);
    let base_request = construct_request(
        &fx.parent,
        whole(&fx, &fx.parent),
        "unused",
        base(2.0, BASE_Z_MIN),
        false,
    );
    let mut cases: Vec<(&str, EditRequest)> = Vec::new();
    let mut none = base_request.clone();
    none.require = None;
    cases.push(("require", none));
    let mut missing = base_request.clone();
    missing
        .require
        .as_mut()
        .unwrap()
        .checks
        .retain(|&name| name != CheckName::ShellOrientation);
    cases.push(("require.checks", missing));
    let mut per_object = base_request.clone();
    per_object.require.as_mut().unwrap().options.scope = ShellScope::PerObject;
    cases.push(("require.options.scope", per_object));
    let mut within = base_request.clone();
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
    for (index, (field, mut request)) in cases.into_iter().enumerate() {
        request.request_id = format!("construct-checks-{index}");
        let error = edit(&fx.document, &request).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code, error.field.as_deref()),
            ("edit_postcondition_unchecked", 1, Some(field)),
            "case {index}: {error:?}"
        );
        assert_unpublished(&fx, &stable, &fx.parent);
    }
}

#[test]
fn declared_opening_refuses_attached_union_before_boolean_even_when_its_faces_are_unchanged() {
    // Exact membership of an opening's faces does not prove added material leaves the passage
    // open. The same attached union that publishes with an ordinary protected top must refuse
    // when that top is declared an opening. The real worker is configured, so the refusal is
    // the declaration gate, not a missing backend.
    ensure_construct_worker();
    let fx = create(&BOX, None);
    let (parent, _) = declare_kind(&fx, &fx.parent, "top-opening", &TOP, true, Some("opening"));
    let selection = whole(&fx, &parent);
    let stable = head_bytes(&fx.document);
    let inventory = revision_inventory(&fx.document);
    let error = edit(
        &fx.document,
        &construct_request(
            &parent,
            selection,
            "union-over-opening",
            base(2.0, BASE_Z_MIN),
            false,
        ),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code, error.field.as_deref()),
        ("edit_feature_unresolved", 1, Some("features")),
        "{error:?}"
    );
    assert_unpublished(&fx, &stable, &parent);
    assert_eq!(revision_inventory(&fx.document), inventory);
}

#[test]
fn cancellation_and_work_budget_refuse_without_publication() {
    // The real worker is configured so that a budget stop cannot be a missing-worker error.
    ensure_construct_worker();
    let fx = create(&BOX, None);
    let stable = head_bytes(&fx.document);
    let selection = whole(&fx, &fx.parent);
    let flag = Arc::new(AtomicBool::new(true));
    let mut cancelled = construct_request(
        &fx.parent,
        selection.clone(),
        "cancelled",
        base(2.0, BASE_Z_MIN),
        false,
    );
    cancelled.limits.cancellation = Some(flag.clone());
    assert!(flag.load(Ordering::Relaxed));
    let error = edit(&fx.document, &cancelled).unwrap_err();
    assert_eq!(error.exit_code, 130, "{error:?}");
    assert_unpublished(&fx, &stable, &fx.parent);

    let mut starved = construct_request(
        &fx.parent,
        selection,
        "starved",
        base(2.0, BASE_Z_MIN),
        false,
    );
    starved.limits.max_work_steps = 16;
    let error = edit(&fx.document, &starved).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("edit_budget_exceeded", 2),
        "{error:?}"
    );
    assert_unpublished(&fx, &stable, &fx.parent);
}
