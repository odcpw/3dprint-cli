//! FM08 local-stitch transaction tests through the real STL import, store, selection, feature,
//! edit, lineage, replay and undo pipeline. Root registers this as a `#[cfg(test)]` child of
//! `transaction` with `Operation::Repair { parameters: RepairParams::LocalStitch { .. } }`.
//! Analytic fixture only: it demonstrates the transaction contract, not production repair.
use super::*;
use crate::modeller::check::{ShellScope, check_asset};
use crate::modeller::feature::{FeatureInput, FeatureState, declare_feature, resolve_features};
use crate::modeller::import::stl::parse_stl;
use crate::modeller::lineage::{FaceClass, LineageMethod};
use crate::modeller::mesh::{ImportOptions, Mesh};
use crate::modeller::select::{Query, SelectOptions};
use crate::modeller::select_store::QueryProvenance;
use crate::modeller::spatial::FaceRef;
use std::fs;

type P = [f32; 3];
type Facet = ([P; 3], P);

/// A closed 1 x 1 x 2 box (the FM06/FM08 fixture corners and outward facets).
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
/// Existing midpoint of the top diagonal 4-6, stored exactly in f32.
const MID: P = [0.5, 0.5, 2.0];
/// Flap apex outside the bottom face, in the bottom plane. The flap and the two faces that
/// keep its shared bottom edge are geometrically disjoint from the four top seam-site faces.
const APEX: P = [0.5, -0.25, 0.0];
const NO_NORMAL: P = [0.0; 3];
const UP: P = [0.0, 0.0, 1.0];

// Parent face roles in `damaged_box`.
const HOST: usize = 2; // box top [4,5,6]: still uses the whole diagonal as 6 -> 4
const MATE_AB: usize = 3; // [4,M,7]: half of box top [4,6,7], uses 4 -> M
const MATE_BC: usize = 4; // [M,6,7]: other half, uses M -> 6
const SEAM: usize = 13; // collinear [M,4,6]: uses M -> 4, 4 -> 6, 6 -> M (zero area)
const FLAP: usize = 14; // [0,APEX,1]: third use of bottom edge 0-1, two sole-use edges

fn c(i: usize) -> P {
    CORNERS[i]
}

/// The closed box with one T-junction on the top diagonal compensated by an exactly
/// collinear zero-area face, plus one surplus flap. Every edge except the two flap boundary
/// edges and the three-use bottom edge 0-1 has exactly two opposite uses.
fn damaged_box(host_normal: P) -> Vec<Facet> {
    let mut facets = vec![
        (BOX[0].map(c), NO_NORMAL),
        (BOX[1].map(c), NO_NORMAL),
        ([c(4), c(5), c(6)], host_normal),
        ([c(4), MID, c(7)], NO_NORMAL),
        ([MID, c(6), c(7)], NO_NORMAL),
    ];
    facets.extend(BOX[4..].iter().map(|f| (f.map(c), NO_NORMAL)));
    facets.push(([MID, c(4), c(6)], NO_NORMAL));
    facets.push(([c(0), APEX, c(1)], NO_NORMAL));
    assert_eq!(facets.len(), 15);
    facets
}

/// The expected repaired surface, independently: the host is split at the existing midpoint
/// into [6,M,5] and [M,4,5]; the seam and flap are gone; every other facet is unchanged.
fn repaired_box() -> Vec<[P; 3]> {
    let mut facets = vec![
        BOX[0].map(c),
        BOX[1].map(c),
        [c(6), MID, c(5)],
        [MID, c(4), c(5)],
        [c(4), MID, c(7)],
        [MID, c(6), c(7)],
    ];
    facets.extend(BOX[4..].iter().map(|f| f.map(c)));
    facets
}

struct TestDirectory(PathBuf);
impl TestDirectory {
    fn new() -> Self {
        let root = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-stitch-tests"));
        let root = root.join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retained failed FM08 stitch test at {}", self.0.display());
        } else {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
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
    _scratch: TestDirectory,
    document: PathBuf,
    source: PathBuf,
    bytes: Vec<u8>,
    asset: ModelAsset,
    parent: ModelBinding,
}

fn create(facets: &[Facet]) -> Fixture {
    let scratch = TestDirectory::new();
    let document = scratch.0.join("document");
    let source = scratch.0.join("seamed-box.stl");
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
    assert_eq!(asset.meshes[0].triangles.len(), facets.len());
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

fn declare(
    document: &Path,
    parent: &ModelBinding,
    asset: &ModelAsset,
    name: &str,
    faces: &[usize],
    protect: bool,
) -> (ModelBinding, String) {
    let selection = save_faces(document, parent, asset, faces);
    let declared = declare_feature(
        document,
        parent,
        FeatureInput {
            constraints: vec![],
            source_bindings: vec![],
            name: name.into(),
            selections: vec![selection.id],
            protect,
            description: Some(format!("FM08 stitch test feature {name}")),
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

fn stitch() -> operations::StitchRequest {
    operations::StitchRequest {
        degenerate: f(SEAM),
        host: f(HOST),
        short_neighbors: [f(MATE_AB), f(MATE_BC)],
    }
}

fn stitch_request(
    parent: &ModelBinding,
    selection: SelectionRef,
    id: &str,
    stitches: Vec<operations::StitchRequest>,
    flaps: Vec<FaceRef>,
    protected_edges: Vec<operations::ProtectedEdge>,
) -> EditRequest {
    EditRequest {
        schema: EDIT_SCHEMA.into(),
        request_id: id.into(),
        expected_parent: parent.clone(),
        operations: vec![NamedOperation {
            id: "local-stitch".into(),
            selection: EditSelection::Stored { selection },
            edit: Operation::Repair {
                parameters: operations::RepairParams::LocalStitch {
                    stitches,
                    flaps,
                    protected_edges,
                },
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

/// A protected edge that no stitch touches: box bottom [0,2,1] edge 0 (0 -> 2).
fn remote_protected_edge() -> operations::ProtectedEdge {
    operations::ProtectedEdge {
        face: f(0),
        edge: 0,
    }
}

type Key = [u64; 3];
fn key(p: [f64; 3]) -> Key {
    p.map(|x| (x + 0.0).to_bits())
}
fn world_row(mesh: &Mesh, face: usize) -> [Key; 3] {
    mesh.triangles[face].map(|i| key(mesh.positions[i as usize]))
}
/// Rotation-canonical (winding-preserving) exact coordinate rows, sorted as a multiset.
fn canonical(mut rows: Vec<[Key; 3]>) -> Vec<[Key; 3]> {
    for row in &mut rows {
        let first = (0..3).min_by_key(|&i| row[i]).unwrap();
        row.rotate_left(first);
    }
    rows.sort_unstable();
    rows
}

fn head_bytes(document: &Path) -> Vec<u8> {
    fs::read(document.join("model.json")).unwrap()
}
fn head(document: &Path) -> ModelBinding {
    ModelBinding::from_status(&store::status(document).unwrap()).unwrap()
}

#[test]
fn collapsed_seam_and_surplus_flap_publish_one_closed_box_with_exact_lineage_features_replay_and_undo()
 {
    let fx = create(&damaged_box(UP));
    let document = &fx.document;
    // Independent defect oracle on the imported parent: zero-area seam face, surplus flap
    // boundary edges and the flap's three-use bottom edge.
    let parent_check = check_asset(&fx.asset, &world_checks().options).unwrap();
    assert!(!parent_check.all_clear);
    for name in [
        CheckName::DegenerateFaces,
        CheckName::BoundaryEdges,
        CheckName::NonmanifoldEdges,
    ] {
        assert!(parent_check.section(name).unwrap().findings > 0, "{name:?}");
    }

    // Remote protected bottom (untouched), an unprotected far side after the host (parent
    // 11, 12 -> child 12, 13 once the host becomes two faces), and an unprotected host patch.
    let (parent, bottom_id) = declare(document, &fx.parent, &fx.asset, "bottom", &[0, 1], true);
    let (parent, side_id) = declare(document, &parent, &fx.asset, "far-side", &[11, 12], false);
    let (parent, host_id) = declare(document, &parent, &fx.asset, "host-patch", &[HOST], false);
    let selection = save_faces(document, &parent, &fx.asset, &[HOST, SEAM, FLAP]);
    let request = stitch_request(
        &parent,
        selection,
        "stitch-seamed-box",
        vec![stitch()],
        vec![f(FLAP)],
        vec![remote_protected_edge()],
    );

    let published = edit(document, &request).unwrap();
    assert!(!published.replayed);
    assert_ne!(published.resulting, parent);
    assert_eq!(published.current_head, published.resulting);
    assert_eq!(head(document), published.resulting);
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
    assert_eq!(child.meshes.len(), 1);
    let cm = &child.meshes[0];
    let pm = &fx.asset.meshes[0];
    assert_eq!(cm.triangles.len(), 14);
    // No vertex moved or was created: the stored position table is the parent's.
    assert_eq!(cm.positions, pm.positions);
    // Independent surface oracle: exactly the expected repaired facets, winding included.
    let expected: Vec<[Key; 3]> = repaired_box()
        .into_iter()
        .map(|facet| facet.map(|p| key(p.map(f64::from))))
        .collect();
    let actual: Vec<[Key; 3]> = (0..cm.triangles.len()).map(|i| world_row(cm, i)).collect();
    assert_eq!(canonical(actual), canonical(expected));
    let child_check = check_asset(&child, &world_checks().options).unwrap();
    assert!(child_check.all_clear, "{child_check:?}");
    assert_eq!(child_check.inventory.closed_shells, 1);

    // Stored CSR: ExactRepair, one exact ancestor per child face, no generated face.
    let (_, parent_record) =
        store::read_records(document, Some(&parent.revision), &ImportLimits::default()).unwrap();
    let (_, child_record) = store::read_records(
        document,
        Some(&published.resulting.revision),
        &ImportLimits::default(),
    )
    .unwrap();
    let stored = child_record.lineage.as_ref().expect("stitch lineage");
    let csr = lineage_store::read_lineage(
        document,
        stored,
        &parent,
        &parent_record,
        &LineageStoreLimits::default(),
    )
    .unwrap();
    assert_eq!(csr.methods, vec![LineageMethod::ExactRepair]);
    assert!(csr.projection.is_empty());
    assert_eq!(csr.source_table.len(), 1);
    assert_eq!(csr.source_table[0].revision, parent);
    assert_eq!(
        csr.source_table[0].positions_sha256,
        parent_record.meshes[0].positions.sha256
    );
    assert_eq!(
        csr.source_table[0].triangles_sha256,
        parent_record.meshes[0].triangles.sha256
    );
    assert_eq!(csr.classes.len(), 14);
    let mut unchanged_sources = Vec::new();
    let mut split_faces = Vec::new();
    for child_face in 0..csr.classes.len() {
        let (begin, end) = (
            csr.offsets[child_face] as usize,
            csr.offsets[child_face + 1] as usize,
        );
        assert_eq!(end - begin, 1, "child face {child_face}");
        let entry = csr.entries[begin];
        assert_eq!((entry.source_mesh, entry.method), (0, 0));
        let source = entry.face as usize;
        match csr.classes[child_face] {
            FaceClass::Unchanged => {
                // Exact row, material and all three corner rows of the named parent face.
                assert_eq!(world_row(cm, child_face), world_row(pm, source));
                assert_eq!(cm.face_materials[child_face], pm.face_materials[source]);
                let rows = |m: &Mesh, face: usize| {
                    m.corner_normals.as_ref().unwrap()[3 * face..3 * face + 3].to_vec()
                };
                assert_eq!(rows(cm, child_face), rows(pm, source));
                unchanged_sources.push(source);
            }
            FaceClass::Split => {
                assert_eq!(source, HOST);
                split_faces.push(child_face);
            }
            ref other => panic!("unexpected class {other:?} for child face {child_face}"),
        }
    }
    unchanged_sources.sort_unstable();
    let expected_sources: Vec<usize> = (0..=12).filter(|&face| face != HOST).collect();
    assert_eq!(unchanged_sources, expected_sources);
    assert_eq!(split_faces.len(), 2);
    // Split traces: each output corner is an exact convex combination of the host corners.
    // The midpoint weights are dyadic, so the reconstruction is exact, not approximate.
    assert_eq!(csr.corner_traces.len(), 2);
    let host_points = pm.triangles[HOST].map(|i| pm.positions[i as usize]);
    for trace in &csr.corner_traces {
        let child_face = trace.child_face as usize;
        assert!(split_faces.contains(&child_face));
        let mut midpoint_rows = 0;
        for (corner, weights) in trace.weights.iter().enumerate() {
            assert_eq!(weights.iter().sum::<f64>(), 1.0);
            assert!(weights.iter().all(|&w| (0.0..=1.0).contains(&w)));
            let rebuilt: [f64; 3] =
                std::array::from_fn(|axis| (0..3).map(|j| weights[j] * host_points[j][axis]).sum());
            let actual = cm.positions[cm.triangles[child_face][corner] as usize];
            assert_eq!(
                key(rebuilt),
                key(actual),
                "face {child_face} corner {corner}"
            );
            midpoint_rows += usize::from(weights.iter().filter(|&&w| w == 0.5).count() == 2);
        }
        assert_eq!(midpoint_rows, 1, "one corner of each piece is the midpoint");
        // The host's authored normal is carried: copied corners and the interpolated,
        // renormalized midpoint corner are all exactly +z; the host material is inherited.
        let normals = &cm.corner_normals.as_ref().unwrap()[3 * child_face..3 * child_face + 3];
        assert!(normals.iter().all(|&n| n == [0.0, 0.0, 1.0]), "{normals:?}");
        assert_eq!(cm.face_materials[child_face], pm.face_materials[HOST]);
    }

    // Feature states: the remote protected bottom and the shifted far side carry exactly;
    // the split host has no direct identity and stays unresolved, never silently carried.
    assert_eq!(child_record.feature_states.len(), 3);
    let state = |id: &str| {
        child_record
            .feature_states
            .iter()
            .find(|s| s.feature_id() == id)
            .unwrap_or_else(|| panic!("no state for {id}"))
            .clone()
    };
    for (id, protect) in [(&bottom_id, true), (&side_id, false)] {
        let FeatureState::Carried(carried) = state(id) else {
            panic!("{id} was not carried exactly");
        };
        assert_eq!(
            (carried.parent.clone(), carried.protect, carried.faces),
            (parent.clone(), protect, 2)
        );
        assert_eq!(carried.changed_members, 0);
        assert_eq!(
            carried.before_geometry_sha256,
            carried.after_geometry_sha256
        );
    }
    let FeatureState::Unresolved(host_state) = state(&host_id) else {
        panic!("the split host feature must not be carried as if unchanged");
    };
    assert_eq!(
        (host_state.parent_faces, host_state.removed_members),
        (1, 1)
    );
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
        .find(|feature| feature.feature_id == id)
        .expect("resolved feature")
        .status
    {
        Resolution::Resolved { set, .. } => set.faces().to_vec(),
        Resolution::Unresolved { reason } => panic!("{id} unresolved: {reason}"),
    };
    assert_eq!(members(&bottom_id), vec![f(0), f(1)]);
    assert_eq!(members(&side_id), vec![f(12), f(13)]);
    for (child_face, parent_face) in [(12, 11), (13, 12)] {
        assert_eq!(world_row(cm, child_face), world_row(pm, parent_face));
    }

    // Replay, same-ID conflict and undo.
    let stable = head_bytes(document);
    let replay = edit(document, &request).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.resulting, published.resulting);
    assert_eq!(head_bytes(document), stable);
    let mut changed = request.clone();
    changed.limits.max_examples += 1;
    assert_eq!(edit(document, &changed).unwrap_err().exit_code, 5);
    assert_eq!(head_bytes(document), stable);
    let undone = undo(
        document,
        &UndoRequest {
            schema: UNDO_SCHEMA.into(),
            request_id: "undo-local-stitch".into(),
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
}

#[test]
fn zero_advisory_stl_normals_stitch_and_keep_an_exact_zero_midpoint_normal() {
    // The retained target's STL facets carry zero advisory normals; a zero host normal must
    // not be invented or refused, only kept exactly zero at the midpoint corner.
    let fx = create(&damaged_box(NO_NORMAL));
    let document = &fx.document;
    let selection = save_faces(document, &fx.parent, &fx.asset, &[HOST, SEAM, FLAP]);
    let published = edit(
        document,
        &stitch_request(
            &fx.parent,
            selection,
            "stitch-zero-normals",
            vec![stitch()],
            vec![f(FLAP)],
            vec![],
        ),
    )
    .unwrap();
    let child = store::load_document(
        document,
        Some(&published.resulting.revision),
        &ImportLimits::default(),
    )
    .unwrap();
    let normals = child.meshes[0].corner_normals.as_ref().unwrap();
    assert_eq!(normals.len(), 3 * 14);
    assert!(normals.iter().all(|&n| n == [0.0; 3]));
    assert!(
        check_asset(&child, &world_checks().options)
            .unwrap()
            .all_clear
    );
}

#[test]
fn protected_host_wrong_mate_protected_seam_or_omitted_flap_cannot_publish() {
    // 1. Protected host: local stitch runs on the topology candidate, so the stitch's own
    // touched-face protection refuses it.
    let fx = create(&damaged_box(UP));
    let document = &fx.document;
    let (parent, _) = declare(document, &fx.parent, &fx.asset, "host", &[HOST], true);
    let selection = save_faces(document, &parent, &fx.asset, &[HOST, SEAM, FLAP]);
    let stable = head_bytes(document);
    let error = edit(
        document,
        &stitch_request(
            &parent,
            selection,
            "protected-host",
            vec![stitch()],
            vec![f(FLAP)],
            vec![],
        ),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code, error.field.as_deref()),
        ("edit_stitch_refused", 2, Some("protected")),
        "{error:?}"
    );
    assert!(error.message.contains("protected"), "{error:?}");
    assert_eq!(head_bytes(document), stable);
    assert_eq!(head(document), parent);

    // 2. Wrong mates (A-B and B-C swapped) and 3. a protected seam edge (the A-B mate's
    // edge 0 is 4 -> M, a source seam) refuse in the stitch itself.
    let fx = create(&damaged_box(UP));
    let document = &fx.document;
    let stable = head_bytes(document);
    let mut swapped = stitch();
    swapped.short_neighbors.swap(0, 1);
    let seam_edge = operations::ProtectedEdge {
        face: f(MATE_AB),
        edge: 0,
    };
    for (id, stitches, edges, text) in [
        ("wrong-mate", vec![swapped], vec![], "mate"),
        (
            "protected-seam",
            vec![stitch()],
            vec![seam_edge],
            "protected",
        ),
    ] {
        let selection = save_faces(document, &fx.parent, &fx.asset, &[HOST, SEAM, FLAP]);
        let error = edit(
            document,
            &stitch_request(&fx.parent, selection, id, stitches, vec![f(FLAP)], edges),
        )
        .unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            ("edit_stitch_refused", 2),
            "{id}: {error:?}"
        );
        assert!(error.message.contains(text), "{id}: {error:?}");
        assert_eq!(head_bytes(document), stable, "{id} published");
    }

    // 4. The same stitch without the surplus flap is a valid local stitch, but the result
    // still has the flap's boundary edges, so the required world checks refuse publication.
    let selection = save_faces(document, &fx.parent, &fx.asset, &[HOST, SEAM]);
    let error = edit(
        document,
        &stitch_request(
            &fx.parent,
            selection,
            "omitted-flap",
            vec![stitch()],
            vec![],
            vec![],
        ),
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
    assert_eq!(
        store::load_document(document, None, &ImportLimits::default()).unwrap(),
        fx.asset
    );
}
