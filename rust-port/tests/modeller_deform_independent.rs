//! Independent analytic FM10 deformation fixtures. The Sol3 operation tests
//! follow its finalized API; this scratch test is unlinked and unexecuted.
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use threedp_rs::modeller::measure::basic::{DistanceOptions, DistanceTarget, PointRef, distance};
use threedp_rs::modeller::measure::{MeasureLimits, Work as MeasureWork};
use threedp_rs::modeller::mesh::{IDENTITY, Material, Matrix4, Mesh, ModelAsset, ModelObject};
use threedp_rs::modeller::operations::{
    Candidate, EditLimits, GapOptions, MovingSide, OffsetParams, Work, check_protected_gap,
    local_offset, require_separation,
};
use threedp_rs::modeller::select::FaceSet;
use threedp_rs::modeller::spatial::FaceRef;

const GRID: usize = 9;
const GRID_VERTICES: usize = GRID * GRID;
const BOTTOM_FACES: usize = 2 * (GRID - 1) * (GRID - 1);
const TOP_FACES: usize = BOTTOM_FACES;
const SIDE_FACES: usize = 8 * (GRID - 1);

fn grid_index(i: usize, j: usize) -> u32 {
    (j * GRID + i) as u32
}

/// An 8×8×1 mm closed plate. The underside is z=1 and visible top z=2;
/// there are four whole one-mm rings between the central area and the side
/// wall. A local underside change can leave the top and rim bit-equal.
fn gridded_slab() -> Mesh {
    let mut positions = Vec::new();
    for z in [1.0, 2.0] {
        for j in 0..GRID {
            for i in 0..GRID {
                positions.push([i as f64 - 4.0, j as f64 - 4.0, z]);
            }
        }
    }
    let top = GRID_VERTICES as u32;
    let mut triangles = Vec::new();
    // Bottom order is -Z. Split every square on the same declared diagonal.
    for j in 0..GRID - 1 {
        for i in 0..GRID - 1 {
            let (a, b, c, d) = (
                grid_index(i, j),
                grid_index(i + 1, j),
                grid_index(i, j + 1),
                grid_index(i + 1, j + 1),
            );
            triangles.extend([[a, d, b], [a, c, d]]);
        }
    }
    // Top order is +Z and its vertices have independent indices.
    for j in 0..GRID - 1 {
        for i in 0..GRID - 1 {
            let (a, b, c, d) = (
                grid_index(i, j) + top,
                grid_index(i + 1, j) + top,
                grid_index(i, j + 1) + top,
                grid_index(i + 1, j + 1) + top,
            );
            triangles.extend([[a, b, d], [a, d, c]]);
        }
    }
    // The perimeter walks counterclockwise viewed from +Z. Two triangles per
    // segment share the top and bottom edges with opposite directed incidence.
    let mut rim = Vec::new();
    rim.extend((0..GRID - 1).map(|i| grid_index(i, 0)));
    rim.extend((0..GRID - 1).map(|j| grid_index(GRID - 1, j)));
    rim.extend((1..GRID).rev().map(|i| grid_index(i, GRID - 1)));
    rim.extend((1..GRID).rev().map(|j| grid_index(0, j)));
    for k in 0..rim.len() {
        let a = rim[k];
        let b = rim[(k + 1) % rim.len()];
        triangles.extend([[a, b, b + top], [a, b + top, a + top]]);
    }
    let mut normals = Vec::new();
    let mut uv0 = Vec::new();
    let mut colours = Vec::new();
    for (face, row) in triangles.iter().enumerate() {
        let [a, b, c] = row.map(|v| positions[v as usize]);
        let n = cross(
            [b[0] - a[0], b[1] - a[1], b[2] - a[2]],
            [c[0] - a[0], c[1] - a[1], c[2] - a[2]],
        );
        let length = dot(n, n).sqrt();
        assert!(length > 0.0);
        for corner in 0..3 {
            normals.push(n.map(|v| v / length));
            uv0.push([face as f64 / 320.0, corner as f64 / 3.0]);
            colours.push([face as f64 / 320.0, 0.25, 0.5, 1.0]);
        }
    }
    Mesh {
        id: "analytic-gridded-slab".into(),
        positions,
        face_materials: vec![Some(0); triangles.len()],
        triangles,
        corner_normals: Some(normals),
        corner_uv0: Some(uv0),
        corner_colours: Some(colours),
    }
}

/// A separate qualified outer shell below the slab; its upper face is z=.3.
/// Initial central gap is .7 mm. A .25 mm downward underside offset would
/// leave .45 mm; a .5 mm offset would leave only .2 mm.
fn clearance_blocker() -> Mesh {
    let positions = vec![
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [-1.0, 1.0, 0.0],
        [1.0, 1.0, 0.0],
        [-1.0, -1.0, 0.3],
        [1.0, -1.0, 0.3],
        [-1.0, 1.0, 0.3],
        [1.0, 1.0, 0.3],
    ];
    let triangles = vec![
        [0, 2, 1],
        [1, 2, 3],
        [4, 5, 6],
        [5, 7, 6],
        [0, 1, 4],
        [1, 5, 4],
        [2, 6, 3],
        [3, 6, 7],
        [0, 4, 2],
        [2, 4, 6],
        [1, 3, 5],
        [3, 7, 5],
    ];
    Mesh {
        id: "separate-clearance-blocker".into(),
        positions,
        face_materials: vec![Some(0); triangles.len()],
        triangles,
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
    }
}

fn slab_asset(with_blocker: bool, placement: Matrix4) -> ModelAsset {
    let mut meshes = vec![gridded_slab()];
    let mut objects = vec![ModelObject {
        id: "slab".into(),
        name: "slab".into(),
        mesh: 0,
        transform: placement,
    }];
    if with_blocker {
        meshes.push(clearance_blocker());
        objects.push(ModelObject {
            id: "blocker".into(),
            name: "blocker".into(),
            mesh: 1,
            transform: IDENTITY,
        });
    }
    ModelAsset {
        meshes,
        objects,
        materials: vec![Material {
            name: "analytic".into(),
            definition: serde_json::Value::Null,
        }],
        textures: Vec::new(),
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: Vec::new(),
    }
}

fn world(transform: &Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|axis| {
        transform[axis][0] * p[0]
            + transform[axis][1] * p[1]
            + transform[axis][2] * p[2]
            + transform[axis][3]
    })
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn volume(mesh: &Mesh, transform: &Matrix4) -> f64 {
    mesh.triangles
        .iter()
        .map(|row| {
            let [a, b, c] = row.map(|i| world(transform, mesh.positions[i as usize]));
            dot(a, cross(b, c)) / 6.0
        })
        .sum()
}
fn key(p: [f64; 3]) -> [u64; 3] {
    p.map(|x| {
        if x == 0.0 {
            0.0f64.to_bits()
        } else {
            x.to_bits()
        }
    })
}
fn assert_closed_directed(mesh: &Mesh) {
    let mut edges = BTreeMap::<([u64; 3], [u64; 3]), [usize; 2]>::new();
    for row in &mesh.triangles {
        for k in 0..3 {
            let a = key(mesh.positions[row[k] as usize]);
            let b = key(mesh.positions[row[(k + 1) % 3] as usize]);
            assert_ne!(a, b);
            let (pair, direction) = if a < b { ((a, b), 0) } else { ((b, a), 1) };
            edges.entry(pair).or_default()[direction] += 1;
        }
    }
    assert!(!edges.is_empty());
    for (edge, incidence) in edges {
        assert_eq!(
            incidence,
            [1, 1],
            "not a closed outward two-manifold at {edge:?}"
        );
    }
}
fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() <= 1e-10, "{actual} != {expected}");
}

fn face(object: usize, mesh: usize, face: usize) -> FaceRef {
    FaceRef { object, mesh, face }
}
fn selected_underside(asset: &ModelAsset) -> FaceSet {
    FaceSet::from_faces(asset, (0..BOTTOM_FACES).map(|f| face(0, 0, f))).unwrap()
}
fn visible_top(asset: &ModelAsset) -> FaceSet {
    FaceSet::from_faces(
        asset,
        (BOTTOM_FACES..BOTTOM_FACES + TOP_FACES).map(|f| face(0, 0, f)),
    )
    .unwrap()
}
fn params(direction_world: [f64; 3], displacement_mm: f64, travel_cap_mm: f64) -> OffsetParams {
    OffsetParams {
        moving_side: MovingSide::Interior,
        direction_world,
        displacement_mm,
        transition_rings: 2,
        max_displacement_mm: travel_cap_mm,
    }
}
fn centre_bottom(asset: &ModelAsset) -> [f64; 3] {
    asset.meshes[asset.objects[0].mesh].positions[grid_index(4, 4) as usize]
}
fn vertex_handle(
    asset: &ModelAsset,
    object: usize,
    vertex: u32,
    faces: std::ops::Range<usize>,
) -> PointRef {
    let mesh_index = asset.objects[object].mesh;
    let mesh = &asset.meshes[mesh_index];
    let face_index = faces
        .into_iter()
        .find(|&f| mesh.triangles[f].contains(&vertex))
        .unwrap();
    let corner = mesh.triangles[face_index]
        .iter()
        .position(|&i| i == vertex)
        .unwrap();
    let mut barycentric = [0.0; 3];
    barycentric[corner] = 1.0;
    PointRef::FaceBarycentric {
        face: face(object, mesh_index, face_index),
        barycentric,
    }
}
/// Face-bound, independently located vertical column and blocker gap. The
/// exact fixture places the target handles at the same XY point; this is not
/// a global wall or clearance bound.
fn measured_centre_columns(asset: &ModelAsset) -> (f64, f64) {
    let bottom = vertex_handle(asset, 0, grid_index(4, 4), 0..BOTTOM_FACES);
    let top = vertex_handle(
        asset,
        0,
        GRID_VERTICES as u32 + grid_index(4, 4),
        BOTTOM_FACES..BOTTOM_FACES + TOP_FACES,
    );
    let blocker = PointRef::FaceBarycentric {
        face: face(1, 1, 2),
        barycentric: [0.0, 0.5, 0.5], // top diagonal midpoint = (0,0,.3)
    };
    let limits = MeasureLimits::default();
    let mut work = MeasureWork::new(&limits).unwrap();
    let wall = distance(
        asset,
        &DistanceOptions {
            source: bottom.clone(),
            target: DistanceTarget::Point { point: top },
        },
        &mut work,
    )
    .unwrap();
    let gap = distance(
        asset,
        &DistanceOptions {
            source: bottom,
            target: DistanceTarget::Point { point: blocker },
        },
        &mut work,
    )
    .unwrap();
    assert!(!wall.numerically_unresolved && !gap.numerically_unresolved);
    (wall.distance_mm, gap.distance_mm)
}

#[test]
fn local_underside_offset_gains_column_thickness_with_pinned_appearance_and_remaining_gap() {
    let parent = slab_asset(true, IDENTITY);
    let before = parent.clone();
    let selected = selected_underside(&parent);
    let appearance = visible_top(&parent);
    near(measured_centre_columns(&parent).0, 1.0);
    near(measured_centre_columns(&parent).1, 0.7);
    let mut candidate =
        Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let result = local_offset(
        &mut candidate,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.25, 0.30),
    )
    .unwrap();
    assert_eq!(parent, before, "the parent remains immutable");
    assert_eq!(result.effect.intersections, "unchecked");
    assert!(result.effect.moved_vertices > 0);
    near(result.effect.max_world_displacement_mm, 0.25);
    assert!(!result.moved_parent_faces.is_empty());
    assert!(
        result
            .moved_parent_faces
            .faces()
            .iter()
            .all(|f| f.object == 0 && f.face < BOTTOM_FACES)
    );
    let after = candidate.asset();
    near(centre_bottom(after)[2], 0.75);
    assert_eq!(
        after.meshes[1], parent.meshes[1],
        "the gap blocker is unselected"
    );
    for i in GRID_VERTICES..2 * GRID_VERTICES {
        assert_eq!(
            after.meshes[0].positions[i], parent.meshes[0].positions[i],
            "visible top moved"
        );
    }
    for j in 0..GRID {
        for i in 0..GRID {
            if i == 0 || j == 0 || i == GRID - 1 || j == GRID - 1 {
                let v = grid_index(i, j) as usize;
                assert_eq!(
                    after.meshes[0].positions[v], parent.meshes[0].positions[v],
                    "unselected side-wall rim moved"
                );
            }
        }
    }
    assert!(
        after.meshes[0]
            .positions
            .iter()
            .take(GRID_VERTICES)
            .any(|p| p[2] > 0.75 && p[2] < 1.0),
        "a finite transition band should interpolate between moving patch and pinned rim"
    );
    assert_eq!(after.meshes[0].triangles, parent.meshes[0].triangles);
    assert_eq!(
        after.meshes[0].corner_normals,
        parent.meshes[0].corner_normals
    );
    assert_eq!(after.meshes[0].corner_uv0, parent.meshes[0].corner_uv0);
    assert_eq!(
        after.meshes[0].corner_colours,
        parent.meshes[0].corner_colours
    );
    assert!(result.effect.stale_authored_normals > 0);
    assert_closed_directed(&after.meshes[0]);
    let (wall, gap) = measured_centre_columns(after);
    near(wall, 1.25);
    near(gap, 0.45);
    assert!(
        gap > 0.40,
        "declared gap remains above this fixture's 0.40 mm target"
    );
    candidate.verify_preservation().unwrap();
}

#[test]
fn mirrored_nonuniform_placement_converts_a_world_offset_once() {
    let transform = [
        [-2.0, 0.0, 0.0, 5.0],
        [0.0, 3.0, 0.0, 7.0],
        [0.0, 0.0, 4.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let parent = slab_asset(false, transform);
    let selected = selected_underside(&parent);
    let appearance = visible_top(&parent);
    let mut candidate =
        Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let result = local_offset(
        &mut candidate,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.40, 0.50),
    )
    .unwrap();
    near(result.effect.max_world_displacement_mm, 0.40);
    let after = candidate.asset();
    assert_eq!(after.objects[0].transform, transform);
    near(centre_bottom(after)[2], 0.90); // 0.4 world mm / 4 world mm per local z
    near(world(&transform, centre_bottom(after))[2], 3.60);
    near(
        world(
            &transform,
            after.meshes[0].positions[GRID_VERTICES + grid_index(4, 4) as usize],
        )[2],
        8.0,
    );
    assert!(
        volume(&after.meshes[0], &transform) < 0.0,
        "a mirror reverses signed world volume; no implicit rewind"
    );
    assert_closed_directed(&after.meshes[0]);
    candidate.verify_preservation().unwrap();
}

#[test]
fn displacement_cap_is_distinct_from_measured_gap() {
    let parent = slab_asset(true, IDENTITY);
    let selected = selected_underside(&parent);
    let appearance = visible_top(&parent);
    let mut capped = Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    assert!(
        local_offset(
            &mut capped,
            &selected,
            &appearance,
            &params([0.0, 0.0, -1.0], 0.50, 0.20)
        )
        .is_err()
    );
    assert!(capped.is_failed());
    let mut candidate =
        Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let result = local_offset(
        &mut candidate,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.50, 0.60),
    )
    .unwrap();
    assert_eq!(result.effect.intersections, "unchecked");
    let (_, gap) = measured_centre_columns(candidate.asset());
    near(gap, 0.20);
    assert!(
        gap < 0.40,
        "post-edit measurement must disqualify this candidate for a 0.40 mm gap target"
    );
}

fn declared_gap_sets(
    candidate: &Candidate<'_>,
    moved_parent_faces: &FaceSet,
) -> (FaceSet, FaceSet) {
    let moved = FaceSet::from_faces(
        candidate.asset(),
        moved_parent_faces
            .faces()
            .iter()
            .map(|&f| candidate.mapping().try_map(f).unwrap().unwrap()),
    )
    .unwrap();
    let gap = FaceSet::from_faces(candidate.asset(), [face(1, 1, 2), face(1, 1, 3)]).unwrap();
    (moved, gap)
}

/// Two disconnected triangle surfaces with matching XY vertices. The gap
/// triangle has a low corner that a centroid-only query would miss.
fn two_triangle_gap_asset(gap_heights: [f64; 3]) -> ModelAsset {
    let xy = [[-1.0, -1.0], [1.0, -1.0], [0.0, 1.0]];
    let meshes = [
        ("moving-triangle", [0.0; 3]),
        ("declared-gap-triangle", gap_heights),
    ]
    .into_iter()
    .map(|(id, heights)| Mesh {
        id: id.into(),
        positions: std::array::from_fn::<_, 3, _>(|i| [xy[i][0], xy[i][1], heights[i]]).to_vec(),
        triangles: vec![[0, 1, 2]],
        face_materials: vec![Some(0)],
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
    })
    .collect();
    ModelAsset {
        meshes,
        objects: vec![
            ModelObject {
                id: "moving".into(),
                name: "moving".into(),
                mesh: 0,
                transform: IDENTITY,
            },
            ModelObject {
                id: "protected-gap".into(),
                name: "protected-gap".into(),
                mesh: 1,
                transform: IDENTITY,
            },
        ],
        materials: vec![Material {
            name: "analytic".into(),
            definition: serde_json::Value::Null,
        }],
        textures: Vec::new(),
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: Vec::new(),
    }
}

#[test]
fn declared_triangle_gap_proves_parallel_sheet_and_detects_corner_below_centroid_screen() {
    let options = GapOptions {
        min_separation_mm: 0.40,
        margin_mm: 0.001,
        max_examples: 2,
    };
    let safe = two_triangle_gap_asset([0.8; 3]);
    let safe_moved = FaceSet::from_faces(&safe, [face(0, 0, 0)]).unwrap();
    let safe_gap = FaceSet::from_faces(&safe, [face(1, 1, 0)]).unwrap();
    let gap_limits = EditLimits::default();
    let mut work = Work::new(&gap_limits).unwrap();
    let safe_report =
        check_protected_gap(&safe, &safe_moved, &safe_gap, &options, &mut work).unwrap();
    assert_eq!(safe_report.pairs_in_scope, 1);
    assert!(safe_report.proven, "parallel sheets are 0.8 mm apart");
    require_separation(&safe_report).unwrap();

    let bumped = two_triangle_gap_asset([0.8, 0.8, 0.25]);
    let bumped_moved = FaceSet::from_faces(&bumped, [face(0, 0, 0)]).unwrap();
    let bumped_gap = FaceSet::from_faces(&bumped, [face(1, 1, 0)]).unwrap();
    let moving = &bumped.meshes[0].positions;
    let protected = &bumped.meshes[1].positions;
    near(protected[2][2] - moving[2][2], 0.25);
    let centroid_separation = (0..3).map(|i| protected[i][2] - moving[i][2]).sum::<f64>() / 3.0;
    assert!(centroid_separation > options.min_separation_mm);
    let gap_limits = EditLimits::default();
    let mut work = Work::new(&gap_limits).unwrap();
    let bumped_report =
        check_protected_gap(&bumped, &bumped_moved, &bumped_gap, &options, &mut work).unwrap();
    assert_eq!(bumped_report.pairs_in_scope, 1);
    assert!(!bumped_report.proven);
    let error = require_separation(&bumped_report).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("edit_gap_below_minimum", 1)
    );
}

#[test]
fn exact_declared_gap_query_proves_safe_offset_and_refuses_closing_offset() {
    let parent = slab_asset(true, IDENTITY);
    let selected = selected_underside(&parent);
    let appearance = visible_top(&parent);
    let options = GapOptions {
        min_separation_mm: 0.40,
        margin_mm: 0.001,
        max_examples: 4,
    };
    let mut safe = Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let safe_offset = local_offset(
        &mut safe,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.25, 0.30),
    )
    .unwrap();
    let (safe_moved, safe_gap) = declared_gap_sets(&safe, &safe_offset.moved_parent_faces);
    let gap_limits = EditLimits::default();
    let mut work = Work::new(&gap_limits).unwrap();
    let report =
        check_protected_gap(safe.asset(), &safe_moved, &safe_gap, &options, &mut work).unwrap();
    assert!(report.pairs_in_scope > 0);
    assert!(report.proven);
    require_separation(&report).unwrap();
    near(measured_centre_columns(safe.asset()).1, 0.45);

    let mut closing = Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let closing_offset = local_offset(
        &mut closing,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.50, 0.60),
    )
    .unwrap();
    let (closing_moved, closing_gap) =
        declared_gap_sets(&closing, &closing_offset.moved_parent_faces);
    let gap_limits = EditLimits::default();
    let mut work = Work::new(&gap_limits).unwrap();
    let report = check_protected_gap(
        closing.asset(),
        &closing_moved,
        &closing_gap,
        &options,
        &mut work,
    )
    .unwrap();
    assert!(!report.proven);
    near(measured_centre_columns(closing.asset()).1, 0.20);
    let error = require_separation(&report).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("edit_gap_below_minimum", 1)
    );
    assert_eq!(
        parent.meshes[0].positions[grid_index(4, 4) as usize][2],
        1.0
    );
}

#[test]
fn opposite_direction_is_geometrically_thinning_and_is_not_certified_by_the_kernel() {
    let parent = slab_asset(true, IDENTITY);
    let selected = selected_underside(&parent);
    let appearance = visible_top(&parent);
    let mut candidate =
        Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let result = local_offset(
        &mut candidate,
        &selected,
        &appearance,
        &params([0.0, 0.0, 1.0], 0.25, 0.30),
    )
    .unwrap();
    let (wall, gap) = measured_centre_columns(candidate.asset());
    near(wall, 0.75);
    near(gap, 0.95);
    assert!(
        wall < 1.0,
        "transaction's required gain must refuse this thinning direction"
    );
    assert_eq!(result.effect.intersections, "unchecked");
}

#[test]
fn whole_slab_selection_cannot_masquerade_as_local_thickening_by_translation() {
    let parent = slab_asset(true, IDENTITY);
    let selected = FaceSet::from_faces(
        &parent,
        (0..parent.meshes[0].triangles.len()).map(|f| face(0, 0, f)),
    )
    .unwrap();
    let appearance = FaceSet::from_faces(&parent, [face(1, 1, 2)]).unwrap();
    let mut candidate =
        Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let error = local_offset(
        &mut candidate,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.25, 0.30),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_unanchored_patch", Some("faces"))
    );
    assert!(candidate.is_failed());
    assert_eq!(
        parent.meshes[0].positions[grid_index(4, 4) as usize][2],
        1.0
    );
}

#[test]
fn one_coarse_triangle_with_all_shared_vertices_cannot_claim_a_thickening() {
    let parent = slab_asset(false, IDENTITY);
    let selected = FaceSet::from_faces(&parent, [face(0, 0, 0)]).unwrap();
    let appearance = visible_top(&parent);
    let mut candidate =
        Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let error = local_offset(
        &mut candidate,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.25, 0.30),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_no_change", Some("faces"))
    );
    assert!(candidate.is_failed());
    assert_eq!(
        candidate.asset().meshes[0].positions,
        parent.meshes[0].positions
    );
}

/// The base is protected and the three sides form one moving fan around apex 3.
/// Moving that apex from z=2 to z=-1 reverses face [0,1,3]'s normal from -Y
/// to +Y, independently of any implementation-specific transition weights.
fn foldover_tetra() -> ModelAsset {
    let mesh = Mesh {
        id: "foldover-tetra".into(),
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 2.0],
        ],
        triangles: vec![[0, 2, 1], [0, 1, 3], [1, 2, 3], [2, 0, 3]],
        face_materials: vec![Some(0); 4],
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
    };
    ModelAsset {
        meshes: vec![mesh],
        objects: vec![ModelObject {
            id: "tetra".into(),
            name: "tetra".into(),
            mesh: 0,
            transform: IDENTITY,
        }],
        materials: vec![Material {
            name: "analytic".into(),
            definition: serde_json::Value::Null,
        }],
        textures: Vec::new(),
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: Vec::new(),
    }
}

#[test]
fn closed_selected_fan_refuses_an_actual_face_normal_reversal() {
    let parent = foldover_tetra();
    assert_closed_directed(&parent.meshes[0]);
    near(volume(&parent.meshes[0], &IDENTITY), 1.0 / 3.0);
    let appearance = FaceSet::from_faces(&parent, [face(0, 0, 0)]).unwrap();
    let selected = FaceSet::from_faces(&parent, [1, 2, 3].map(|f| face(0, 0, f))).unwrap();
    let mut params = params([0.0, 0.0, -1.0], 3.0, 3.1);
    params.transition_rings = 1;
    let mut candidate =
        Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let error = local_offset(&mut candidate, &selected, &appearance, &params).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_local_foldover", Some("faces"))
    );
    assert!(candidate.is_failed());
    assert_eq!(parent.meshes[0].positions[3], [0.0, 0.0, 2.0]);
}

#[test]
fn offset_byte_step_and_mid_request_cancel_limits_poison_without_parent_mutation() {
    let parent = slab_asset(false, IDENTITY);
    let before = parent.clone();
    let selected = selected_underside(&parent);
    let appearance = visible_top(&parent);
    let baseline = Candidate::new(&parent, appearance.clone(), &EditLimits::default()).unwrap();
    let initial_bytes = baseline.work().resident_bytes();
    let initial_steps = baseline.work().steps();
    drop(baseline);

    let mut bytes = EditLimits::default();
    bytes.max_bytes = initial_bytes + 1024;
    let mut candidate = Candidate::new(&parent, appearance.clone(), &bytes).unwrap();
    let error = local_offset(
        &mut candidate,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.25, 0.30),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_budget_exceeded", Some("max_bytes"))
    );
    assert!(candidate.is_failed());

    let mut steps = EditLimits::default();
    steps.max_work_steps = initial_steps + 1;
    let mut candidate = Candidate::new(&parent, appearance.clone(), &steps).unwrap();
    let error = local_offset(
        &mut candidate,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.25, 0.30),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_budget_exceeded", Some("max_work_steps"))
    );
    assert!(candidate.is_failed());

    let flag = Arc::new(AtomicBool::new(false));
    let mut limits = EditLimits::default();
    limits.cancellation = Some(flag.clone());
    let mut candidate = Candidate::new(&parent, appearance.clone(), &limits).unwrap();
    flag.store(true, Ordering::Relaxed);
    let error = local_offset(
        &mut candidate,
        &selected,
        &appearance,
        &params([0.0, 0.0, -1.0], 0.25, 0.30),
    )
    .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("edit_cancelled", 130)
    );
    assert!(candidate.is_failed());
    assert_eq!(parent, before);
}

#[test]
fn independent_fixture_is_two_closed_solid_sides_with_literal_starting_dimensions() {
    let asset = slab_asset(true, IDENTITY);
    let slab = &asset.meshes[0];
    assert_eq!(slab.positions.len(), 2 * GRID_VERTICES);
    assert_eq!(slab.triangles.len(), BOTTOM_FACES + TOP_FACES + SIDE_FACES);
    assert_closed_directed(slab);
    assert_closed_directed(&asset.meshes[1]);
    near(volume(slab, &IDENTITY), 64.0);
    near(volume(&asset.meshes[1], &IDENTITY), 1.2);
    near(slab.positions[grid_index(4, 4) as usize][2], 1.0);
    near(
        slab.positions[GRID_VERTICES + grid_index(4, 4) as usize][2],
        2.0,
    );
    let blocker_top = asset.meshes[1]
        .positions
        .iter()
        .map(|p| p[2])
        .fold(f64::NEG_INFINITY, f64::max);
    near(blocker_top, 0.3);
    near(
        slab.positions[grid_index(4, 4) as usize][2] - blocker_top,
        0.7,
    );
}
