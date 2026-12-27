//! Analytical tests: every expected membership and metric is derived by hand from the
//! authored geometry below, not read back from the implementation.
use super::*;
use crate::modeller::mesh::{IDENTITY, Material, Mesh, ModelObject};

type P = [f64; 3];

fn mesh(positions: Vec<P>, triangles: Vec<[u32; 3]>) -> Mesh {
    let n = triangles.len();
    Mesh {
        id: "m".into(),
        positions,
        triangles,
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
        face_materials: vec![None; n],
    }
}

fn asset(meshes: Vec<Mesh>, objects: Vec<(usize, Matrix4)>) -> ModelAsset {
    ModelAsset {
        objects: objects
            .into_iter()
            .enumerate()
            .map(|(i, (mesh, transform))| ModelObject {
                id: format!("o{i}"),
                name: format!("o{i}"),
                mesh,
                transform,
            })
            .collect(),
        meshes,
        materials: Vec::new(),
        textures: Vec::new(),
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: Vec::new(),
    }
}

fn translate(x: f64, y: f64, z: f64) -> Matrix4 {
    [
        [1.0, 0.0, 0.0, x],
        [0.0, 1.0, 0.0, y],
        [0.0, 0.0, 1.0, z],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn diag(a: f64, b: f64, c: f64) -> Matrix4 {
    [
        [a, 0.0, 0.0, 0.0],
        [0.0, b, 0.0, 0.0],
        [0.0, 0.0, c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// Outward unit box; vertex i has x from bit 0, y from bit 1, z from bit 2.
/// Faces 0,1 = -Z; 2,3 = +Z; 4,5 = -Y; 6,7 = +Y; 8,9 = -X; 10,11 = +X.
const BOX: [[u32; 3]; 12] = [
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

fn box_positions(lo: P, size: f64) -> Vec<P> {
    (0..8)
        .map(|i| {
            [
                lo[0] + if i & 1 == 0 { 0.0 } else { size },
                lo[1] + if i & 2 == 0 { 0.0 } else { size },
                lo[2] + if i & 4 == 0 { 0.0 } else { size },
            ]
        })
        .collect()
}

fn unit_box() -> Mesh {
    mesh(box_positions([0.0; 3], 1.0), BOX.to_vec())
}

/// Box [0,1]^3 (faces 0..11) and box [3,4]x[0,1]x[0,1] (faces 12..23) in one mesh.
fn two_boxes() -> Mesh {
    let mut positions = box_positions([0.0; 3], 1.0);
    positions.extend(box_positions([3.0, 0.0, 0.0], 1.0));
    let mut triangles = BOX.to_vec();
    triangles.extend(BOX.iter().map(|t| t.map(|v| v + 8)));
    mesh(positions, triangles)
}

/// Independent corners per face, as an unwelded STL soup stores them.
fn soup(m: &Mesh) -> Mesh {
    let positions = m
        .triangles
        .iter()
        .flat_map(|t| t.map(|v| m.positions[v as usize]))
        .collect();
    let triangles = (0..m.triangles.len() as u32)
        .map(|f| [3 * f, 3 * f + 1, 3 * f + 2])
        .collect();
    mesh(positions, triangles)
}

/// Unit squares i = 0..n along x; square i has a_i = face 2i and b_i = face 2i+1.
/// With `fold_at = Some(k)`, squares at or beyond k rise vertically in the plane x = k.
fn strip(n: usize, fold_at: Option<usize>) -> Mesh {
    let mut positions = Vec::new();
    for i in 0..=n {
        for y in 0..=1 {
            let y = y as f64;
            positions.push(match fold_at {
                Some(k) if i > k => [k as f64, y, (i - k) as f64],
                _ => [i as f64, y, 0.0],
            });
        }
    }
    let mut triangles = Vec::new();
    for i in 0..n as u32 {
        triangles.push([2 * i, 2 * i + 2, 2 * i + 3]);
        triangles.push([2 * i, 2 * i + 3, 2 * i + 1]);
    }
    mesh(positions, triangles)
}

fn f(object: usize, mesh: usize, face: usize) -> FaceRef {
    FaceRef { object, mesh, face }
}

fn run(asset: &ModelAsset, query: Query) -> Selection {
    select(asset, &query, &SelectOptions::default()).unwrap()
}

fn faces(selection: &Selection) -> Vec<usize> {
    selection.set.faces().iter().map(|r| r.face).collect()
}

fn err(asset: &ModelAsset, query: Query, options: &SelectOptions) -> ModelError {
    select(asset, &query, options).unwrap_err()
}

fn grow(seeds: Vec<FaceRef>, distance: f64) -> Query {
    Query::Grow {
        seeds,
        connectivity: Connectivity::ExactPosition,
        max_distance_mm: distance,
        max_normal_turn_degrees: None,
        exclude: None,
        within: None,
        require_single_component: true,
    }
}

#[test]
fn face_sets_validate_sort_and_combine_exactly() {
    let a = asset(
        vec![unit_box()],
        vec![(0, IDENTITY), (0, translate(5.0, 0.0, 0.0))],
    );
    let x = FaceSet::from_faces(&a, [f(1, 0, 3), f(0, 0, 7), f(1, 0, 3), f(0, 0, 1)]).unwrap();
    assert_eq!(x.faces(), [f(0, 0, 1), f(0, 0, 7), f(1, 0, 3)]);
    let y = FaceSet::from_faces(&a, [f(0, 0, 7), f(1, 0, 0)]).unwrap();
    assert_eq!(
        x.union(&y).unwrap().faces(),
        [f(0, 0, 1), f(0, 0, 7), f(1, 0, 0), f(1, 0, 3)]
    );
    assert_eq!(x.intersection(&y).unwrap().faces(), [f(0, 0, 7)]);
    assert_eq!(x.difference(&y).unwrap().faces(), [f(0, 0, 1), f(1, 0, 3)]);
    assert!(x.contains(f(1, 0, 3)) && !x.contains(f(1, 0, 4)));
    for bad in [f(2, 0, 0), f(0, 0, 12), f(0, 1, 0)] {
        assert_eq!(
            FaceSet::from_faces(&a, [bad]).unwrap_err().code,
            "selection_invalid",
            "{bad:?}"
        );
    }
    assert!(FaceSet::from_sorted_unique(&a, vec![f(0, 0, 2), f(0, 0, 1)]).is_err());
    assert_eq!(
        FaceSet::from_sorted_unique(&a, vec![f(0, 0, 1), f(0, 0, 2)])
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn a_replaced_mesh_never_inherits_an_old_selection() {
    let mut a = asset(vec![unit_box(), unit_box()], vec![(0, IDENTITY)]);
    let old = FaceSet::from_faces(&a, [f(0, 0, 2)]).unwrap();
    a.objects[0].mesh = 1; // the object's mesh was replaced on a new revision
    let e = FaceSet::from_faces(&a, [f(0, 0, 2)]).unwrap_err();
    assert_eq!(e.code, "selection_invalid");
    assert!(e.message.contains("replaced mesh"), "{}", e.message);
    let mut bindings = BTreeMap::new();
    bindings.insert("old".to_string(), old);
    let e = select_bound(
        &a,
        &Query::Bound { name: "old".into() },
        &bindings,
        &SelectOptions::default(),
    )
    .unwrap_err();
    assert_eq!(e.code, "selection_invalid");
}

#[test]
fn membership_digest_is_canonical_and_pages_are_bounded() {
    let a = asset(vec![unit_box()], vec![(0, IDENTITY)]);
    let x = FaceSet::from_faces(&a, [f(0, 0, 3), f(0, 0, 1), f(0, 0, 2)]).unwrap();
    let y = FaceSet::from_faces(&a, [f(0, 0, 2), f(0, 0, 3), f(0, 0, 1), f(0, 0, 1)]).unwrap();
    assert_eq!(x.membership_sha256(), y.membership_sha256());
    assert_ne!(
        x.membership_sha256(),
        FaceSet::from_faces(&a, [f(0, 0, 1)])
            .unwrap()
            .membership_sha256()
    );
    assert_eq!(x.page(1, 5), [f(0, 0, 2), f(0, 0, 3)]);
    assert!(x.page(9, 5).is_empty());
}

#[test]
fn objects_and_materials_select_exact_instances() {
    let mut m = unit_box();
    m.face_materials[0] = Some(0);
    m.face_materials[1] = Some(0);
    let mut a = asset(vec![m], vec![(0, IDENTITY), (0, translate(5.0, 0.0, 0.0))]);
    a.materials.push(Material {
        name: "red".into(),
        definition: serde_json::json!({}),
    });
    let s = run(&a, Query::Objects { objects: vec![1] });
    assert_eq!(s.set.len(), 12);
    assert!(s.set.faces().iter().all(|r| r.object == 1 && r.mesh == 0));
    let s = run(
        &a,
        Query::Materials {
            materials: vec![0],
            unassigned: false,
        },
    );
    assert_eq!(
        s.set.faces(),
        [f(0, 0, 0), f(0, 0, 1), f(1, 0, 0), f(1, 0, 1)]
    );
    assert_eq!(
        run(
            &a,
            Query::Materials {
                materials: vec![],
                unassigned: true
            }
        )
        .set
        .len(),
        20
    );
    assert_eq!(
        err(
            &a,
            Query::Materials {
                materials: vec![1],
                unassigned: false
            },
            &SelectOptions::default()
        )
        .code,
        "selection_invalid"
    );
    assert_eq!(
        err(
            &a,
            Query::Objects { objects: vec![2] },
            &SelectOptions::default()
        )
        .code,
        "selection_invalid"
    );
}

#[test]
fn frames_apply_the_object_transform_once_and_ignore_provenance() {
    let mut a = asset(
        vec![unit_box()],
        vec![(0, IDENTITY), (0, translate(5.0, 0.0, 0.0))],
    );
    // Provenance matrices describe conversions already applied; they must not move geometry.
    a.source_to_mm_z_up = diag(1000.0, 1000.0, 1000.0);
    a.normalization = diag(7.0, 7.0, 7.0);
    let world = run(
        &a,
        Query::Bounds {
            frame: Frame::World,
            lo_mm: [4.5, -0.5, -0.5],
            hi_mm: [6.5, 1.5, 1.5],
            rule: CornerRule::AllCorners,
        },
    );
    assert_eq!(world.set.len(), 12);
    assert!(world.set.faces().iter().all(|r| r.object == 1));
    let local = run(
        &a,
        Query::Bounds {
            frame: Frame::ObjectLocal { object: 1 },
            lo_mm: [-0.5; 3],
            hi_mm: [1.5; 3],
            rule: CornerRule::AllCorners,
        },
    );
    assert_eq!(local.set.len(), 12);
    assert!(
        local.set.faces().iter().all(|r| r.object == 1),
        "object_local selects only that object"
    );
    let b = local.report.bounds_mm.unwrap();
    assert_eq!(
        b,
        [[5.0, 0.0, 0.0], [6.0, 1.0, 1.0]],
        "reported bounds are world millimetres"
    );
    assert_eq!(
        err(
            &a,
            Query::Bounds {
                frame: Frame::World,
                lo_mm: [1.0; 3],
                hi_mm: [0.0; 3],
                rule: CornerRule::Centroid
            },
            &SelectOptions::default()
        )
        .code,
        "selection_invalid"
    );
}

#[test]
fn half_space_slab_and_normal_cone_follow_their_rules() {
    let a = asset(vec![unit_box()], vec![(0, IDENTITY)]);
    let up = [0.0, 0.0, 1.0];
    let hs = |rule| {
        faces(&run(
            &a,
            Query::HalfSpace {
                frame: Frame::World,
                normal: up,
                offset_mm: 1.0,
                rule,
            },
        ))
    };
    assert_eq!(hs(CornerRule::AllCorners), [2, 3]);
    assert_eq!(hs(CornerRule::AnyCorner), [2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
    assert_eq!(hs(CornerRule::Centroid), [2, 3]);
    let base = run(
        &a,
        Query::Slab {
            frame: Frame::World,
            normal: [0.0, 0.0, 2.0],
            offset_mm: 0.0,
            half_width_mm: 0.0,
            rule: CornerRule::AllCorners,
        },
    );
    assert_eq!(faces(&base), [0, 1], "a non-unit normal is normalized");
    let cone = |a: &ModelAsset| {
        faces(&run(
            a,
            Query::NormalCone {
                frame: Frame::World,
                direction: up,
                max_angle_degrees: 10.0,
            },
        ))
    };
    assert_eq!(cone(&a), [2, 3]);
    // Revised convention (FM02 review, finding 1). This assertion previously expected [2, 3],
    // encoding the det-flipped transformed winding, which picks a mirrored instance's world
    // BOTTOM for an upward cone. The contract is now the source face side (inverse-transpose):
    // mirroring z sends the source bottom faces 0,1 to world z = 0, the top of [-1, 0].
    let mirrored = asset(vec![unit_box()], vec![(0, diag(1.0, 1.0, -1.0))]);
    assert_eq!(cone(&mirrored), [0, 1]);
    let mut degenerate = unit_box();
    degenerate.triangles.push([0, 0, 1]);
    degenerate.face_materials.push(None);
    let d = asset(vec![degenerate], vec![(0, IDENTITY)]);
    let s = run(
        &d,
        Query::NormalCone {
            frame: Frame::World,
            direction: up,
            max_angle_degrees: 180.0,
        },
    );
    assert_eq!(
        s.set.len(),
        12,
        "the degenerate face is never kept, even by a full cone"
    );
    assert_eq!(s.report.diagnostics.get("undefined_face_normal"), Some(&1));
    assert_eq!(s.report.examples[0].face, Some(f(0, 0, 12)));
    for bad in [
        Query::HalfSpace {
            frame: Frame::World,
            normal: [0.0; 3],
            offset_mm: 0.0,
            rule: CornerRule::Centroid,
        },
        Query::Slab {
            frame: Frame::World,
            normal: up,
            offset_mm: 0.0,
            half_width_mm: -1.0,
            rule: CornerRule::Centroid,
        },
        Query::NormalCone {
            frame: Frame::World,
            direction: up,
            max_angle_degrees: 190.0,
        },
    ] {
        assert_eq!(
            err(&a, bad, &SelectOptions::default()).code,
            "selection_invalid"
        );
    }
}

#[test]
fn normal_cone_keeps_the_source_face_side_of_mirrored_instances() {
    // An outward unit box. Source sides: 0,1 = -Z; 2,3 = +Z; 8,9 = -X; 10,11 = +X.
    // Under a reflection the source side must survive, so world "top"/"bottom" follow
    // where each face lands, and the selected sides stay outward.
    let cone = |transform: Matrix4, direction: P, frame: Frame| {
        let a = asset(vec![unit_box()], vec![(0, transform)]);
        run(
            &a,
            Query::NormalCone {
                frame,
                direction,
                max_angle_degrees: 10.0,
            },
        )
    };
    let (up, down, east, west) = (
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
    );
    let w = Frame::World;
    assert_eq!(faces(&cone(IDENTITY, up, w)), [2, 3]);
    assert_eq!(faces(&cone(IDENTITY, down, w)), [0, 1]);
    // Mirror z: z in [-1, 0]; source bottom lands on top and faces +Z.
    let mz = diag(1.0, 1.0, -1.0);
    assert_eq!(faces(&cone(mz, up, w)), [0, 1]);
    assert_eq!(faces(&cone(mz, down, w)), [2, 3]);
    // Mirror x (the review's counterexample): top stays top; source -X lands at world x = 0,
    // the +X side of [-1, 0].
    let mx = diag(-1.0, 1.0, 1.0);
    assert_eq!(faces(&cone(mx, up, w)), [2, 3]);
    assert_eq!(faces(&cone(mx, down, w)), [0, 1]);
    assert_eq!(faces(&cone(mx, east, w)), [8, 9]);
    assert_eq!(faces(&cone(mx, west, w)), [10, 11]);
    // Scaling does not change the side; the report states the convention.
    let s = cone(diag(-3.0, 0.5, 2.0), up, w);
    assert_eq!(faces(&s), [2, 3]);
    assert!(s.report.notes.iter().any(|n| n == NORMAL_SIDE_CONVENTION));
    // object_local uses the stored winding, whatever the placement.
    assert_eq!(
        faces(&cone(mz, up, Frame::ObjectLocal { object: 0 })),
        [2, 3]
    );
    // A singular placement has no face side: nothing is kept, every face is diagnosed.
    let flat = cone(diag(1.0, 1.0, 0.0), up, w);
    assert!(flat.set.is_empty());
    assert_eq!(
        flat.report
            .diagnostics
            .get("undefined_face_side_singular_transform"),
        Some(&12)
    );

    // Grow's normal barrier compares two faces of one instance, which flip together: a
    // mirrored folded strip is still stopped at its 90 degree crease.
    let folded = asset(vec![strip(4, Some(2))], vec![(0, diag(-1.0, 1.0, 1.0))]);
    let barrier = Query::Grow {
        seeds: vec![f(0, 0, 0)],
        connectivity: Connectivity::ExactPosition,
        max_distance_mm: 100.0,
        max_normal_turn_degrees: Some(45.0),
        exclude: None,
        within: None,
        require_single_component: true,
    };
    assert_eq!(faces(&run(&folded, barrier)), [0, 1, 2, 3]);
}

#[test]
fn components_follow_the_explicit_policy_and_never_bridge_contacts() {
    // Unwelded soup: indexed policy sees no shared edges; exact positions reconnect it.
    let s = asset(vec![soup(&unit_box())], vec![(0, IDENTITY)]);
    let indexed = run(
        &s,
        Query::Components {
            seeds: vec![f(0, 0, 0)],
            connectivity: Connectivity::Indexed,
        },
    );
    assert_eq!(faces(&indexed), [0]);
    assert!(
        indexed
            .report
            .notes
            .iter()
            .any(|n| n.contains("under Indexed: 0 shared edges")),
        "{:?}",
        indexed.report.notes
    );
    let exact = run(
        &s,
        Query::Components {
            seeds: vec![f(0, 0, 0)],
            connectivity: Connectivity::ExactPosition,
        },
    );
    assert_eq!(exact.set.len(), 12);
    assert_eq!(s.meshes[0].positions.len(), 36, "storage is never welded");

    // Two closed tetrahedra meeting only at the apex (a bow-tie vertex).
    let positions = vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
        [1.0, 1.0, 1.0],
        [-1.0, 0.0, -1.0],
        [0.0, -1.0, -1.0],
        [-1.0, -1.0, -1.0],
    ];
    let tetra = |a: u32, b: u32, c: u32| vec![[0, a, b], [0, b, c], [0, c, a], [a, c, b]];
    let mut triangles = tetra(1, 2, 3);
    triangles.extend(tetra(4, 5, 6));
    let bowtie = asset(vec![mesh(positions, triangles)], vec![(0, IDENTITY)]);
    assert_eq!(
        faces(&run(
            &bowtie,
            Query::Components {
                seeds: vec![f(0, 0, 0)],
                connectivity: Connectivity::Indexed
            }
        )),
        [0, 1, 2, 3]
    );

    // F0 and F3 share a manifold edge; edge 0-1 has three uses (F0, F1, F2).
    let fin = asset(
        vec![mesh(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, -1.0, 0.0],
                [0.0, 0.0, 1.0],
                [1.0, 1.0, 0.0],
            ],
            vec![[0, 1, 2], [1, 0, 3], [0, 1, 4], [1, 5, 2]],
        )],
        vec![(0, IDENTITY)],
    );
    assert_eq!(
        faces(&run(
            &fin,
            Query::Components {
                seeds: vec![f(0, 0, 0)],
                connectivity: Connectivity::Indexed
            }
        )),
        [0, 3]
    );
    let g = run(&fin, grow(vec![f(0, 0, 0)], 100.0));
    assert_eq!(faces(&g), [0, 3]);
    assert!(g.report.growth[0].blocked_nonmanifold_crossings >= 1);

    // Two instances touching face to face at x = 1 never merge.
    let touching = asset(
        vec![unit_box()],
        vec![(0, IDENTITY), (0, translate(1.0, 0.0, 0.0))],
    );
    let c = run(
        &touching,
        Query::Components {
            seeds: vec![f(0, 0, 0)],
            connectivity: Connectivity::ExactPosition,
        },
    );
    assert_eq!(c.set.len(), 12);
    assert!(c.set.faces().iter().all(|r| r.object == 0));
}

#[test]
fn growth_uses_the_documented_face_graph_distance() {
    // Steps from a_0: a_i<->b_i across the diagonal cost sqrt(2)/3; a_i<->b_(i+1) across
    // x = i+1 cost sqrt(5)/3. Distances: b_0 0.4714, b_1 0.7454, a_1 1.2168, b_2 1.9621, a_2 2.4335.
    let a = asset(vec![strip(4, None)], vec![(0, IDENTITY)]);
    assert_eq!(faces(&run(&a, grow(vec![f(0, 0, 0)], 1.0))), [0, 1, 3]);
    let s = run(&a, grow(vec![f(0, 0, 0)], 2.0));
    assert_eq!(faces(&s), [0, 1, 2, 3, 5]);
    let r = &s.report.growth[0];
    let expected = (2.0 * 5f64.sqrt() + 2f64.sqrt()) / 3.0;
    assert!(
        (r.farthest_mm - expected).abs() < 1e-12,
        "{}",
        r.farthest_mm
    );
    assert_eq!(r.reached, 5);
    assert!(r.blocked_distance_crossings > 0);
    assert!(r.method.contains("not an exact continuous geodesic"));
    assert_eq!(
        faces(&run(&a, grow(vec![f(0, 0, 0)], 0.0))),
        [0],
        "zero distance keeps only the seed"
    );
}

#[test]
fn growth_stops_at_normal_barriers_exclusions_and_within() {
    let folded = asset(vec![strip(4, Some(2))], vec![(0, IDENTITY)]);
    let barrier = Query::Grow {
        seeds: vec![f(0, 0, 0)],
        connectivity: Connectivity::ExactPosition,
        max_distance_mm: 100.0,
        max_normal_turn_degrees: Some(45.0),
        exclude: None,
        within: None,
        require_single_component: true,
    };
    let s = run(&folded, barrier);
    assert_eq!(
        faces(&s),
        [0, 1, 2, 3],
        "the 90 degree crease at x = 2 is not crossed"
    );
    assert!(s.report.growth[0].blocked_normal_crossings >= 1);
    assert_eq!(
        run(&folded, grow(vec![f(0, 0, 0)], 100.0)).set.len(),
        8,
        "without a barrier the crease is crossed"
    );

    let flat = asset(vec![strip(4, None)], vec![(0, IDENTITY)]);
    let excluded = run(
        &flat,
        Query::Grow {
            seeds: vec![f(0, 0, 0)],
            connectivity: Connectivity::ExactPosition,
            max_distance_mm: 100.0,
            max_normal_turn_degrees: None,
            exclude: Some(Box::new(Query::Faces {
                faces: vec![f(0, 0, 3)],
            })),
            within: None,
            require_single_component: true,
        },
    );
    assert_eq!(
        faces(&excluded),
        [0, 1],
        "b_1 is the only way onward from square 0"
    );
    assert!(excluded.report.growth[0].blocked_exclusion_crossings >= 1);
    let within = run(
        &flat,
        Query::Grow {
            seeds: vec![f(0, 0, 0)],
            connectivity: Connectivity::ExactPosition,
            max_distance_mm: 100.0,
            max_normal_turn_degrees: None,
            exclude: None,
            within: Some(Box::new(Query::Faces {
                faces: (0..4).map(|i| f(0, 0, i)).collect(),
            })),
            require_single_component: true,
        },
    );
    assert_eq!(faces(&within), [0, 1, 2, 3]);
    assert!(within.report.growth[0].blocked_within_crossings >= 1);
}

#[test]
fn ambiguous_or_invalid_seeds_are_refused_not_merged() {
    let a = asset(vec![two_boxes()], vec![(0, IDENTITY)]);
    let e = err(
        &a,
        grow(vec![f(0, 0, 0), f(0, 0, 12)], 100.0),
        &SelectOptions::default(),
    );
    assert_eq!(
        (e.code.as_str(), e.exit_code),
        ("selection_ambiguous_seeds", 2)
    );
    assert!(e.message.contains("0/0/12"), "{}", e.message);
    let explicit = Query::Grow {
        seeds: vec![f(0, 0, 0), f(0, 0, 12)],
        connectivity: Connectivity::ExactPosition,
        max_distance_mm: 100.0,
        max_normal_turn_degrees: None,
        exclude: None,
        within: None,
        require_single_component: false,
    };
    let s = run(&a, explicit);
    assert_eq!(s.set.len(), 24);
    assert_eq!(
        s.report.components,
        Some(2),
        "two separate components are reported, not merged"
    );

    let instances = asset(
        vec![unit_box()],
        vec![(0, IDENTITY), (0, translate(1.0, 0.0, 0.0))],
    );
    assert_eq!(
        err(
            &instances,
            grow(vec![f(0, 0, 0), f(1, 0, 0)], 100.0),
            &SelectOptions::default()
        )
        .code,
        "selection_ambiguous_seeds"
    );

    for seeds in [vec![], vec![f(0, 0, 99)]] {
        assert_eq!(
            err(&a, grow(seeds, 1.0), &SelectOptions::default()).code,
            "selection_invalid_seed"
        );
    }
    let seed_excluded = Query::Grow {
        seeds: vec![f(0, 0, 0)],
        connectivity: Connectivity::ExactPosition,
        max_distance_mm: 1.0,
        max_normal_turn_degrees: None,
        exclude: Some(Box::new(Query::Faces {
            faces: vec![f(0, 0, 0)],
        })),
        within: None,
        require_single_component: true,
    };
    assert_eq!(
        err(&a, seed_excluded, &SelectOptions::default()).code,
        "selection_invalid_seed"
    );
    assert_eq!(
        err(&a, grow(vec![f(0, 0, 0)], -1.0), &SelectOptions::default()).code,
        "selection_invalid"
    );
}

#[test]
fn bound_sets_compose_and_report_without_membership_in_query_json() {
    let a = asset(vec![unit_box()], vec![(0, IDENTITY)]);
    let visible = FaceSet::from_faces(&a, [f(0, 0, 2), f(0, 0, 3), f(0, 0, 4)]).unwrap();
    let query = Query::Intersection {
        of: vec![
            Query::Bound {
                name: "visible".into(),
            },
            Query::HalfSpace {
                frame: Frame::World,
                normal: [0.0, 0.0, 1.0],
                offset_mm: 1.0,
                rule: CornerRule::AllCorners,
            },
        ],
    };
    let mut bindings = BTreeMap::new();
    bindings.insert("visible".to_string(), visible);
    let s = select_bound(&a, &query, &bindings, &SelectOptions::default()).unwrap();
    assert_eq!(faces(&s), [2, 3]);
    // Same query JSON, different bound membership: provenance must differ.
    let mut other = BTreeMap::new();
    other.insert(
        "visible".to_string(),
        FaceSet::from_faces(&a, [f(0, 0, 2)]).unwrap(),
    );
    let t = select_bound(&a, &query, &other, &SelectOptions::default()).unwrap();
    assert_ne!(s.report.query_sha256, t.report.query_sha256);
    assert_eq!(
        select_bound(
            &a,
            &Query::Bound {
                name: "missing".into()
            },
            &bindings,
            &SelectOptions::default()
        )
        .unwrap_err()
        .code,
        "selection_invalid"
    );

    let top = FaceSet::from_faces(&a, [f(0, 0, 2), f(0, 0, 3)]).unwrap();
    let r = report(
        &a,
        &top,
        &serde_json::json!({"view": "o0001", "polygon": [[0, 0], [9, 0], [9, 9]]}),
        &SelectOptions::default(),
    )
    .unwrap();
    assert_eq!(r.membership_sha256, top.membership_sha256());
    assert_eq!(
        (r.faces, r.objects, r.components, r.boundary_edges),
        (2, 1, Some(1), Some(4))
    );
    assert!(
        (r.area_mm2 - 1.0).abs() < 1e-12 && (r.boundary_length_mm.unwrap() - 4.0).abs() < 1e-12
    );
    assert_eq!(r.bounds_mm, Some([[0.0, 0.0, 1.0], [1.0, 1.0, 1.0]]));
}

#[test]
fn report_metrics_state_their_connectivity_policy() {
    let closed = run(&asset(vec![unit_box()], vec![(0, IDENTITY)]), Query::All);
    assert_eq!(
        (closed.report.components, closed.report.boundary_edges),
        (Some(1), Some(0))
    );
    assert!((closed.report.area_mm2 - 6.0).abs() < 1e-12);

    let s = asset(vec![soup(&unit_box())], vec![(0, IDENTITY)]);
    let indexed = SelectOptions {
        metrics_connectivity: Connectivity::Indexed,
        ..SelectOptions::default()
    };
    let r = select(&s, &Query::All, &indexed).unwrap().report;
    assert_eq!((r.components, r.boundary_edges), (Some(12), Some(36)));
    assert!((r.boundary_length_mm.unwrap() - 12.0 * (2.0 + 2f64.sqrt())).abs() < 1e-9);
    let r = select(&s, &Query::All, &SelectOptions::default())
        .unwrap()
        .report;
    assert_eq!(
        (r.metrics_connectivity, r.components, r.boundary_edges),
        (Connectivity::ExactPosition, Some(1), Some(0))
    );

    let touching = asset(
        vec![unit_box()],
        vec![(0, IDENTITY), (0, translate(1.0, 0.0, 0.0))],
    );
    let r = run(&touching, Query::All).report;
    assert_eq!(
        (r.objects, r.components),
        (2, Some(2)),
        "objects are never merged by metrics"
    );
}

#[test]
fn a_metrics_budget_stop_is_unchecked_not_zero() {
    let a = asset(vec![unit_box()], vec![(0, IDENTITY)]);
    // Revised budget (root finding: membership allocations are now charged). This was 100 B,
    // below the 12 x 24 = 288 B the Objects membership now correctly charges. 1000 B still
    // admits the selection but not the 12 x 256 B adjacency the metrics need.
    let options = SelectOptions {
        limits: SelectLimits {
            max_bytes: 1000,
            ..SelectLimits::default()
        },
        ..SelectOptions::default()
    };
    let s = select(&a, &Query::Objects { objects: vec![0] }, &options).unwrap();
    assert_eq!(s.set.len(), 12, "the selection itself needed no adjacency");
    assert!(
        s.report
            .metrics_unchecked
            .as_deref()
            .is_some_and(|r| r.contains("selection_budget_exceeded"))
    );
    assert_eq!(
        (
            s.report.components,
            s.report.boundary_edges,
            s.report.boundary_length_mm
        ),
        (None, None, None)
    );
    assert!(
        (s.report.area_mm2 - 6.0).abs() < 1e-12,
        "non-topological metrics remain exact"
    );
    // Growth needs adjacency, so the same budget refuses the selection outright.
    assert_eq!(
        err(&a, grow(vec![f(0, 0, 0)], 1.0), &options).code,
        "selection_budget_exceeded"
    );
}

#[test]
fn extreme_finite_coordinates_are_never_read_as_inside() {
    // Sol2 counterexample 1: the plain centroid sum of three x = 7e307 overflows to +inf,
    // although the true x centroid is 7e307.
    let a = asset(
        vec![mesh(
            vec![[7e307, 0.0, 0.0], [7e307, 1.0, 0.0], [7e307, 0.0, 1.0]],
            vec![[0, 1, 2]],
        )],
        vec![(0, IDENTITY)],
    );
    let hs = |offset_mm: f64| {
        run(
            &a,
            Query::HalfSpace {
                frame: Frame::World,
                normal: [1.0, 0.0, 0.0],
                offset_mm,
                rule: CornerRule::Centroid,
            },
        )
    };
    assert!(
        hs(1e308).set.is_empty(),
        "the true centroid 7e307 lies below 1e308"
    );
    assert_eq!(hs(6e307).set.len(), 1, "and above 6e307");

    // Sol2 counterexample 2: three identical corners [1.7e308; 3]. The first two terms of
    // dot([1,1,-1]/sqrt(3), p) overflow to +inf although the true value (about 9.81e307) is
    // below 1.2e308. The corner is undecided and diagnosed, never kept.
    let b = asset(
        vec![mesh(vec![[1.7e308; 3]; 3], vec![[0, 1, 2]])],
        vec![(0, IDENTITY)],
    );
    let s = run(
        &b,
        Query::HalfSpace {
            frame: Frame::World,
            normal: [1.0, 1.0, -1.0],
            offset_mm: 1.2e308,
            rule: CornerRule::AllCorners,
        },
    );
    assert!(s.set.is_empty());
    assert_eq!(
        s.report.diagnostics.get("unresolved_predicate_overflow"),
        Some(&1)
    );
    let s = run(
        &b,
        Query::Slab {
            frame: Frame::World,
            normal: [1.0, 1.0, -1.0],
            offset_mm: 0.0,
            half_width_mm: 1e308,
            rule: CornerRule::AnyCorner,
        },
    );
    assert!(s.set.is_empty());
    assert_eq!(
        s.report.diagnostics.get("unresolved_predicate_overflow"),
        Some(&1)
    );
}

fn bytes(max_bytes: u64) -> SelectOptions {
    SelectOptions {
        limits: SelectLimits {
            max_bytes,
            ..SelectLimits::default()
        },
        ..SelectOptions::default()
    }
}

#[test]
fn membership_allocations_are_charged_before_they_exist() {
    let a = asset(vec![unit_box()], vec![(0, IDENTITY)]);
    let face = std::mem::size_of::<FaceRef>() as u64;
    // One byte admits no membership at all: scans, object lists, explicit faces and bound
    // sets are refused rather than allocated and reported as success.
    for q in [
        Query::All,
        Query::Objects { objects: vec![0] },
        Query::Faces {
            faces: vec![f(0, 0, 0)],
        },
    ] {
        let e = err(&a, q.clone(), &bytes(1));
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("selection_budget_exceeded", 2),
            "{q:?}"
        );
    }
    let mut bindings = BTreeMap::new();
    bindings.insert(
        "all".to_string(),
        FaceSet::from_faces(&a, (0..12).map(|i| f(0, 0, i))).unwrap(),
    );
    let e = select_bound(
        &a,
        &Query::Bound { name: "all".into() },
        &bindings,
        &bytes(1),
    )
    .unwrap_err();
    assert_eq!(e.code, "selection_budget_exceeded");

    // Explicit faces are charged with their duplicates, before deduplication.
    let triple = Query::Faces {
        faces: vec![f(0, 0, 0); 3],
    };
    assert_eq!(
        err(&a, triple.clone(), &bytes(3 * face - 1)).code,
        "selection_budget_exceeded"
    );
    let s = select(&a, &triple, &bytes(3 * face)).unwrap();
    assert_eq!(s.set.faces(), [f(0, 0, 0)]);

    // Union[All, All]: 12 + 12 scanned slots fit in 700 B, but the worst-case merged
    // output (24 slots) is charged before it is allocated and refuses the request.
    let twice = |union: bool| {
        let of = vec![Query::All, Query::All];
        if union {
            Query::Union { of }
        } else {
            Query::Intersection { of }
        }
    };
    for union in [true, false] {
        assert!(24 * face <= 700 && 48 * face > 700);
        assert_eq!(
            err(&a, twice(union), &bytes(700)).code,
            "selection_budget_exceeded",
            "union={union}"
        );
    }

    // Exactly the membership charge (two scans of 12 slots, one merge of 24 slots = 48 slots)
    // is admitted: with 48 slots the union succeeds, and only the later metrics adjacency
    // (12 x 256 B) is left unchecked. One slot fewer refuses the membership itself.
    let s = select(&a, &twice(true), &bytes(48 * face)).unwrap();
    assert_eq!(s.set.len(), 12);
    assert!(s.report.metrics_unchecked.is_some() && s.report.components.is_none());
    assert_eq!(
        err(&a, twice(true), &bytes(47 * face)).code,
        "selection_budget_exceeded"
    );

    // A sufficient budget keeps the exact membership and completes the metrics; the report
    // states a charge covering at least the membership slots and the adjacency estimate.
    let s = select(&a, &twice(true), &bytes(1 << 20)).unwrap();
    assert_eq!(s.set.len(), 12);
    assert_eq!(s.report.components, Some(1));
    assert!(
        s.report.charged_bytes >= 48 * face + 12 * 256,
        "{}",
        s.report.charged_bytes
    );
}

#[test]
fn budgets_cancellation_and_query_limits_refuse() {
    let a = asset(vec![unit_box()], vec![(0, IDENTITY)]);
    let limits = |l: SelectLimits| SelectOptions {
        limits: l,
        ..SelectOptions::default()
    };
    let e = err(
        &a,
        Query::All,
        &limits(SelectLimits {
            max_faces: 11,
            ..SelectLimits::default()
        }),
    );
    assert_eq!(
        (e.code.as_str(), e.field.as_deref()),
        ("selection_budget_exceeded", Some("max_faces"))
    );
    assert_eq!(
        err(
            &a,
            Query::All,
            &limits(SelectLimits {
                max_work_steps: 5,
                ..SelectLimits::default()
            })
        )
        .code,
        "selection_budget_exceeded"
    );
    let cancelled = limits(SelectLimits {
        cancellation: Some(Arc::new(AtomicBool::new(true))),
        ..SelectLimits::default()
    });
    let e = err(&a, Query::All, &cancelled);
    assert_eq!((e.code.as_str(), e.exit_code), ("selection_cancelled", 130));
    let three = Query::Union {
        of: vec![Query::All, Query::All, Query::All],
    };
    assert_eq!(
        err(
            &a,
            three,
            &limits(SelectLimits {
                max_query_nodes: 2,
                ..SelectLimits::default()
            })
        )
        .code,
        "selection_invalid"
    );
    let nested = Query::Difference {
        base: Box::new(Query::Union {
            of: vec![Query::All],
        }),
        minus: Box::new(Query::All),
    };
    assert_eq!(
        err(
            &a,
            nested,
            &limits(SelectLimits {
                max_query_depth: 1,
                ..SelectLimits::default()
            })
        )
        .code,
        "selection_invalid"
    );
    assert_eq!(
        err(&a, Query::Union { of: vec![] }, &SelectOptions::default()).code,
        "selection_invalid"
    );
}

#[test]
fn provenance_hashing_and_object_lists_are_inside_the_budget() {
    let a = asset(vec![unit_box()], vec![(0, IDENTITY)]); // one object, 12 faces
    let with = |l: SelectLimits| SelectOptions {
        limits: l,
        ..SelectOptions::default()
    };
    let steps = |n: u64| {
        with(SelectLimits {
            max_work_steps: n,
            ..SelectLimits::default()
        })
    };
    let one = Query::Faces {
        faces: vec![f(0, 0, 0)],
    };
    let everything = FaceSet::from_faces(&a, (0..12).map(|i| f(0, 0, i))).unwrap();
    let mut bindings = BTreeMap::new();
    bindings.insert("unused".to_string(), everything);

    // Cancelled before start: both entry points refuse with 130 before hashing anything.
    let cancelled = with(SelectLimits {
        cancellation: Some(Arc::new(AtomicBool::new(true))),
        ..SelectLimits::default()
    });
    let e = select_bound(&a, &one, &bindings, &cancelled).unwrap_err();
    assert_eq!((e.code.as_str(), e.exit_code), ("selection_cancelled", 130));
    let small = FaceSet::from_faces(&a, [f(0, 0, 0)]).unwrap();
    let e = report(
        &a,
        &small,
        &serde_json::json!({"view": "o0001"}),
        &cancelled,
    )
    .unwrap_err();
    assert_eq!((e.code.as_str(), e.exit_code), ("selection_cancelled", 130));

    // Hashing a bound membership is work. Without the binding, 11 steps cover every fatal
    // step of this one-face query (topology may stop as unchecked, which is not a failure);
    // hashing the unused 12-face binding charges 12 steps before evaluation and must refuse.
    assert!(select(&a, &one, &steps(11)).is_ok());
    let e = select_bound(&a, &one, &bindings, &steps(11)).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.field.as_deref()),
        ("selection_budget_exceeded", Some("max_work_steps"))
    );
    // The same binding with room completes, and the hashed membership is charged exactly.
    let unbound = select(&a, &one, &SelectOptions::default()).unwrap();
    let bound = select_bound(&a, &one, &bindings, &SelectOptions::default()).unwrap();
    assert_eq!(bound.report.work_steps, unbound.report.work_steps + 12);
    assert_eq!(
        bound.report.membership_sha256,
        unbound.report.membership_sha256
    );

    // Report provenance is streamed and charged per 64 serialized bytes: a 64 KiB string is at
    // least 1024 steps, so 100 steps refuse it while a short description completes.
    let large = serde_json::json!({ "polygon": "x".repeat(64 * 1024) });
    let e = report(&a, &small, &large, &steps(100)).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.field.as_deref()),
        ("selection_budget_exceeded", Some("max_work_steps"))
    );
    assert!(
        report(
            &a,
            &small,
            &serde_json::json!({"view": "o0001"}),
            &steps(100)
        )
        .is_ok()
    );

    // A duplicate-laden object list is copied only after its 8-byte slots are charged:
    // 100 x 8 B = 800 B, then 12 face slots x 24 B = 288 B; 1088 B total before metrics.
    let face = std::mem::size_of::<FaceRef>() as u64;
    let dupes = || Query::Objects {
        objects: vec![0; 100],
    };
    let limit = 100 * 8 + 12 * face;
    let e = err(&a, dupes(), &bytes(limit - 1));
    assert_eq!(
        (e.code.as_str(), e.field.as_deref()),
        ("selection_budget_exceeded", Some("max_bytes"))
    );
    // One byte more is exactly enough for the membership; the adjacency estimate then no
    // longer fits, so the topology metrics are stated unchecked rather than zero.
    let s = select(&a, &dupes(), &bytes(limit)).unwrap();
    assert_eq!(s.set.len(), 12);
    assert!(s.report.metrics_unchecked.is_some() && s.report.components.is_none());
    // The same membership from a single-entry list fits well under the duplicate charge.
    assert!(select(&a, &Query::Objects { objects: vec![0] }, &bytes(limit - 1)).is_ok());
}

#[test]
fn queries_parse_from_json_and_reject_unknown_fields() {
    let q: Query = serde_json::from_str(
        r#"{"kind":"grow","seeds":[{"object":0,"mesh":0,"face":0}],"connectivity":"exact_position","max_distance_mm":2.0}"#,
    )
    .unwrap();
    assert_eq!(
        q,
        grow(vec![f(0, 0, 0)], 2.0),
        "require_single_component defaults to true"
    );
    let q: Query = serde_json::from_str(
        r#"{"kind":"difference","base":{"kind":"all"},"minus":{"kind":"objects","objects":[0]}}"#,
    )
    .unwrap();
    assert!(matches!(q, Query::Difference { .. }));
    let q: Query = serde_json::from_str(
        r#"{"kind":"bounds","frame":{"object_local":{"object":1}},"lo_mm":[0,0,0],"hi_mm":[1,1,1],"rule":"centroid"}"#,
    )
    .unwrap();
    assert!(matches!(
        q,
        Query::Bounds {
            frame: Frame::ObjectLocal { object: 1 },
            ..
        }
    ));
    for bad in [
        r#"{"kind":"objects","objects":[0],"extra":1}"#,
        r#"{"kind":"everything"}"#,
        r#"{"kind":"grow","seeds":[],"connectivity":"welded","max_distance_mm":1.0}"#,
    ] {
        assert!(serde_json::from_str::<Query>(bad).is_err(), "{bad}");
    }
    let o: SelectOptions = serde_json::from_str(r#"{"limits":{"max_examples":2}}"#).unwrap();
    assert_eq!(
        (o.limits.max_examples, o.metrics_connectivity),
        (2, Connectivity::ExactPosition)
    );
    assert!(serde_json::from_str::<SelectOptions>(r#"{"limits":{"max_exampels":2}}"#).is_err());
}

#[test]
fn refused_buffer_charge_does_not_inflate_admitted_bytes_and_metadata_is_capped() {
    let mut budget = Budget::new(&SelectLimits {
        max_bytes: 24,
        ..SelectLimits::default()
    });
    budget.charge(24, "max_bytes").unwrap();
    assert_eq!(
        budget.charge(1, "max_bytes").unwrap_err().code,
        "selection_budget_exceeded"
    );
    assert_eq!(budget.charged(), 24);
    let a = asset(vec![unit_box()], vec![(0, IDENTITY)]);
    for limits in [
        SelectLimits {
            max_examples: usize::MAX,
            ..SelectLimits::default()
        },
        SelectLimits {
            max_object_summaries: usize::MAX,
            ..SelectLimits::default()
        },
    ] {
        assert_eq!(
            select(
                &a,
                &Query::All,
                &SelectOptions {
                    limits,
                    ..SelectOptions::default()
                }
            )
            .unwrap_err()
            .code,
            "selection_invalid"
        );
    }
}
