//! Analytic FM06 cut-kernel cases. The four-vertex tetrahedron has a horizontal
//! half-height section with vertices (0,0), (1,0), (0,1). Its retained volume is
//! the original 8/3 mm³ minus a similar 1/3 mm³ lower tetrahedron.
//! Scratch integration test: root links, compiles and executes it centrally.

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use threedp_rs::evidence::digest_bytes;
use threedp_rs::modeller::{
    feature::{CarrySource, Resolution, ResolvedFeature},
    lineage::{
        Ancestor, CornerTrace, CsrLineage, DomainMaps, FaceClass, FaceDomain, FeatureTransfer,
        GeneratedKind, LineageLimits, LineageMethod, ProjectionEvidence, ProtectionKind,
        SourceMesh, transfer_feature, validate_lineage,
    },
    mesh::{IDENTITY, Material, Matrix4, Mesh, ModelAsset, ModelObject},
    observation::ModelBinding,
    operations::{
        Closure, CutParams, CutPlane, EditLimits, FaceOrigin, GeneratedRole, GeneratedStyle,
        KeepSide, Work, cut_mesh,
    },
    select::FaceSet,
    spatial::FaceRef,
};

const TOP: [[f64; 3]; 4] = [
    [0.0, 0.0, 2.0],
    [2.0, 0.0, 2.0],
    [0.0, 2.0, 2.0],
    [0.0, 0.0, -2.0],
];
const OUTWARD: [[u32; 3]; 4] = [[0, 1, 2], [0, 3, 1], [1, 3, 2], [2, 3, 0]];
const GENERATED_COLOUR: [f64; 4] = [0.9, 0.1, 0.2, 1.0];

fn tetra(attributes: bool) -> Mesh {
    let normals = [
        [0.0, 0.0, 1.0],
        [0.0, -1.0, 0.0],
        [2.0 / 3.0, 2.0 / 3.0, -1.0 / 3.0],
        [-1.0, 0.0, 0.0],
    ];
    let mut corner_normals = Vec::new();
    let mut corner_uv0 = Vec::new();
    let mut corner_colours = Vec::new();
    for (face, row) in OUTWARD.iter().enumerate() {
        for &vertex in row {
            let p = TOP[vertex as usize];
            corner_normals.push(normals[face]);
            corner_uv0.push([p[0] / 2.0, (p[2] + 2.0) / 4.0]);
            corner_colours.push([p[0] / 2.0, p[1] / 2.0, (p[2] + 2.0) / 4.0, 1.0]);
        }
    }
    Mesh {
        id: "analytic-tetra".into(),
        positions: TOP.to_vec(),
        triangles: OUTWARD.to_vec(),
        corner_normals: attributes.then_some(corner_normals),
        corner_uv0: attributes.then_some(corner_uv0),
        corner_colours: attributes.then_some(corner_colours),
        face_materials: vec![Some(0); 4],
    }
}

fn params(closure: Closure) -> CutParams {
    CutParams {
        plane: CutPlane {
            point_mm: [0.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
        },
        keep: KeepSide::Positive,
        snap_tolerance_mm: 0.0,
        closure,
        style: GeneratedStyle {
            material: Some(1),
            colour: Some(GENERATED_COLOUR),
        },
        max_loop_vertices: 16,
        max_miter_ratio: 4.0,
    }
}

fn run(
    mesh: &Mesh,
    transform: &Matrix4,
    params: &CutParams,
) -> threedp_rs::modeller::operations::CutResult {
    let mut work = Work::new(&EditLimits::default()).unwrap();
    cut_mesh(mesh, transform, 2, params, &mut work).unwrap()
}

fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() <= 1e-10, "{actual} != {expected}");
}
fn unit_local_face_normal(mesh: &Mesh, face: usize) -> [f64; 3] {
    let [a, b, c] = mesh.triangles[face].map(|i| mesh.positions[i as usize]);
    let n = cross(
        [b[0] - a[0], b[1] - a[1], b[2] - a[2]],
        [c[0] - a[0], c[1] - a[1], c[2] - a[2]],
    );
    let length = dot(n, n).sqrt();
    assert!(length > 0.0);
    n.map(|v| v / length)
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
fn signed_volume(mesh: &Mesh, transform: &Matrix4) -> f64 {
    mesh.triangles
        .iter()
        .map(|row| {
            let [a, b, c] = row.map(|i| world(transform, mesh.positions[i as usize]));
            dot(a, cross(b, c)) / 6.0
        })
        .sum()
}
fn referenced_bounds(mesh: &Mesh, transform: &Matrix4) -> [[f64; 3]; 2] {
    let mut bounds = [[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]];
    for row in &mesh.triangles {
        for &index in row {
            let p = world(transform, mesh.positions[index as usize]);
            for axis in 0..3 {
                bounds[0][axis] = bounds[0][axis].min(p[axis]);
                bounds[1][axis] = bounds[1][axis].max(p[axis]);
            }
        }
    }
    bounds
}
fn key(p: [f64; 3]) -> [u64; 3] {
    p.map(|v| {
        if v == 0.0 {
            0.0f64.to_bits()
        } else {
            v.to_bits()
        }
    })
}
fn edge_incidence(mesh: &Mesh) -> BTreeMap<([u64; 3], [u64; 3]), [u32; 2]> {
    let mut edges: BTreeMap<([u64; 3], [u64; 3]), [u32; 2]> = BTreeMap::new();
    for row in &mesh.triangles {
        for side in 0..3 {
            let a = key(mesh.positions[row[side] as usize]);
            let b = key(mesh.positions[row[(side + 1) % 3] as usize]);
            assert_ne!(a, b, "zero-length triangle edge");
            let (pair, direction) = if a < b { ((a, b), 0) } else { ((b, a), 1) };
            edges.entry(pair).or_default()[direction] += 1;
        }
    }
    edges
}
/// Exact coordinate edges, so this also checks an indexed result made from a
/// triangle soup whose original corners have distinct vertex indices.
fn assert_closed_oriented(mesh: &Mesh) {
    let edges = edge_incidence(mesh);
    assert!(!edges.is_empty());
    for (edge, sides) in edges {
        assert_eq!(
            sides,
            [1, 1],
            "edge {edge:?} is open or inconsistently wound"
        );
    }
}

#[test]
fn open_cut_exposes_only_the_three_known_section_edges() {
    let result = run(&tetra(false), &IDENTITY, &params(Closure::Open));
    assert_eq!(result.report.closure, "open");
    assert_eq!(result.report.section_edges, 3);
    assert!(result.report.loops.is_empty());
    assert_eq!(result.mesh.triangles.len(), 7);
    assert!(
        result
            .faces
            .iter()
            .all(|origin| !matches!(origin, FaceOrigin::Generated { .. }))
    );
    let boundary: Vec<_> = edge_incidence(&result.mesh)
        .into_iter()
        .filter_map(|(endpoints, counts)| {
            if counts == [1, 1] {
                None
            } else {
                assert_eq!(counts[0] + counts[1], 1, "unexpected nonmanifold edge");
                Some(endpoints)
            }
        })
        .collect();
    assert_eq!(boundary.len(), 3);
    let cut = [
        key([0.0, 0.0, 0.0]),
        key([1.0, 0.0, 0.0]),
        key([0.0, 1.0, 0.0]),
    ];
    for (a, b) in boundary {
        assert!(cut.contains(&a) && cut.contains(&b));
    }
    assert_eq!(
        referenced_bounds(&result.mesh, &IDENTITY),
        [[0.0, 0.0, 0.0], [2.0, 2.0, 2.0]]
    );
}

#[test]
fn cap_retains_exact_top_attributes_and_closes_known_half_tetra() {
    let parent = tetra(true);
    let original = parent.clone();
    let result = run(&parent, &IDENTITY, &params(Closure::Cap));
    assert_eq!(parent, original, "pure cut mutated its borrowed mesh");
    assert_eq!(result.mesh.positions[..4], TOP);
    assert_eq!(result.mesh.positions.len(), 7);
    let cut_points: Vec<_> = result.mesh.positions[4..].iter().map(|p| key(*p)).collect();
    for expected in [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        assert!(cut_points.contains(&key(expected)));
    }
    assert_eq!(result.report.frame, "world_mm");
    assert_eq!(result.report.plane_point_mm, [0.0, 0.0, 0.0]);
    assert_eq!(result.report.plane_unit_normal, [0.0, 0.0, 1.0]);
    assert_eq!(result.report.cap_normal, [0.0, 0.0, -1.0]);
    assert_eq!(result.report.faces_unchanged, 1);
    assert_eq!(result.report.faces_split, 3);
    assert_eq!(result.report.split_output_faces, 6);
    assert_eq!(result.report.faces_removed, 0);
    assert_eq!(result.report.new_cut_vertices, 3);
    assert_eq!(result.report.section_edges, 3);
    assert_eq!(result.report.cap_faces, 1);
    assert_eq!(result.report.loops.len(), 1);
    assert_eq!(result.report.loops[0].vertices, 3);
    near(result.report.loops[0].area_mm2, 0.5);
    near(result.report.loops[0].perimeter_mm, 2.0 + 2.0f64.sqrt());
    assert_eq!(result.mesh.triangles.len(), 8);
    assert_eq!(result.faces.len(), 8);
    assert_eq!(result.faces[0], FaceOrigin::Unchanged { parent: 0 });
    assert_eq!(result.mesh.triangles[0], OUTWARD[0]);
    assert_eq!(result.mesh.face_materials[0], Some(0));
    assert_eq!(
        result.mesh.corner_normals.as_ref().unwrap()[..3],
        original.corner_normals.unwrap()[..3]
    );
    assert_eq!(
        result.mesh.corner_uv0.as_ref().unwrap()[..3],
        original.corner_uv0.unwrap()[..3]
    );
    assert_eq!(
        result.mesh.corner_colours.as_ref().unwrap()[..3],
        original.corner_colours.unwrap()[..3]
    );
    assert_eq!(
        result.faces[7],
        FaceOrigin::Generated {
            role: GeneratedRole::Cap,
            loop_index: 0
        }
    );
    assert_eq!(result.mesh.face_materials[7], Some(1));
    for corner in 21..24 {
        assert_eq!(result.mesh.corner_uv0.as_ref().unwrap()[corner], [0.0, 0.0]);
        assert_eq!(
            result.mesh.corner_colours.as_ref().unwrap()[corner],
            GENERATED_COLOUR
        );
        assert_eq!(
            result.mesh.corner_normals.as_ref().unwrap()[corner],
            [0.0, 0.0, -1.0]
        );
    }
    let mut found_interpolated_corner = false;
    for (face, origin) in result.faces.iter().enumerate() {
        if !matches!(origin, FaceOrigin::Split { parent: 1 | 3 }) {
            continue;
        }
        for corner in 0..3 {
            let position = result.mesh.positions[result.mesh.triangles[face][corner] as usize];
            if position == [0.0, 0.0, 0.0] {
                assert_eq!(
                    result.mesh.corner_uv0.as_ref().unwrap()[3 * face + corner],
                    [0.0, 0.5]
                );
                assert_eq!(
                    result.mesh.corner_colours.as_ref().unwrap()[3 * face + corner],
                    [0.0, 0.0, 0.5, 1.0]
                );
                found_interpolated_corner = true;
            }
        }
    }
    assert!(found_interpolated_corner);
    assert_eq!(
        referenced_bounds(&result.mesh, &IDENTITY),
        [[0.0, 0.0, 0.0], [2.0, 2.0, 2.0]]
    );
    near(signed_volume(&result.mesh, &IDENTITY), 7.0 / 3.0);
    assert_closed_oriented(&result.mesh);
}

#[test]
fn nonzero_offset_plinth_has_literal_footprint_height_and_frustum_volume() {
    let parent = tetra(true);
    let result = run(
        &parent,
        &IDENTITY,
        &params(Closure::Plinth {
            height_mm: 1.0,
            footprint_offset_mm: 0.25,
        }),
    );
    let side = 1.0 + (2.0 + 2.0f64.sqrt()) * 0.25;
    let far = 1.0 + (1.0 + 2.0f64.sqrt()) * 0.25;
    assert_eq!(result.report.closure, "plinth");
    assert_eq!(result.report.cap_faces, 0);
    assert_eq!(result.report.wall_faces, 6);
    assert_eq!(result.report.bottom_faces, 1);
    assert_eq!(result.report.plinth_vertices, 3);
    let bottom: Vec<_> = result
        .faces
        .iter()
        .enumerate()
        .filter(|(_, relation)| {
            matches!(
                relation,
                FaceOrigin::Generated {
                    role: GeneratedRole::Bottom,
                    ..
                }
            )
        })
        .flat_map(|(face, _)| {
            result.mesh.triangles[face].map(|i| result.mesh.positions[i as usize])
        })
        .collect();
    assert_eq!(bottom.len(), 3);
    assert!(bottom.iter().all(|p| p[2] == -1.0));
    near(
        bottom.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min),
        -0.25,
    );
    near(
        bottom.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min),
        -0.25,
    );
    near(
        bottom
            .iter()
            .map(|p| p[0])
            .fold(f64::NEG_INFINITY, f64::max),
        far,
    );
    near(
        bottom
            .iter()
            .map(|p| p[1])
            .fold(f64::NEG_INFINITY, f64::max),
        far,
    );
    assert_eq!(referenced_bounds(&result.mesh, &IDENTITY)[0][2], -1.0);
    near(
        signed_volume(&result.mesh, &IDENTITY),
        7.0 / 3.0 + (1.0 + side + side * side) / 6.0,
    );
    assert_closed_oriented(&result.mesh);
    for (face, origin) in result.faces.iter().enumerate() {
        if matches!(origin, FaceOrigin::Generated { .. }) {
            assert_eq!(result.mesh.face_materials[face], Some(1));
            for corner in 0..3 {
                assert_eq!(
                    result.mesh.corner_colours.as_ref().unwrap()[3 * face + corner],
                    GENERATED_COLOUR
                );
            }
        }
    }
}

#[test]
fn world_plane_under_nonuniform_instance_transform_applies_once() {
    let parent = tetra(false);
    let transform = [
        [2.0, 0.0, 0.0, 5.0],
        [0.0, 3.0, 0.0, -7.0],
        [0.0, 0.0, 2.0, 10.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let mut p = params(Closure::Cap);
    p.plane = CutPlane {
        point_mm: [5.0, -7.0, 10.0],
        normal: [0.0, 0.0, 10.0],
    };
    let result = run(&parent, &transform, &p);
    assert_eq!(result.mesh.positions[..4], parent.positions);
    assert!(result.mesh.positions[4..].iter().all(|v| v[2] == 0.0));
    assert_eq!(
        referenced_bounds(&result.mesh, &transform),
        [[5.0, -7.0, 10.0], [9.0, -1.0, 14.0]]
    );
    near(result.report.loops[0].area_mm2, 3.0);
    near(signed_volume(&result.mesh, &transform), 28.0);
    assert_closed_oriented(&result.mesh);
}

fn mirror_x() -> Matrix4 {
    [
        [-1.0, 0.0, 0.0, 3.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn assert_generated_normals_follow_local_rows(
    result: &threedp_rs::modeller::operations::CutResult,
) {
    let normals = result.mesh.corner_normals.as_ref().unwrap();
    for (face, origin) in result.faces.iter().enumerate() {
        if matches!(origin, FaceOrigin::Generated { .. }) {
            let expected = unit_local_face_normal(&result.mesh, face);
            for corner in 0..3 {
                let actual = normals[3 * face + corner];
                for axis in 0..3 {
                    near(actual[axis], expected[axis]);
                }
            }
        }
    }
}
fn assert_unchanged_face_copy(
    parent: &Mesh,
    result: &threedp_rs::modeller::operations::CutResult,
    child_face: usize,
    source_face: usize,
) {
    assert_eq!(
        result.mesh.triangles[child_face],
        parent.triangles[source_face]
    );
    assert_eq!(
        result.mesh.face_materials[child_face],
        parent.face_materials[source_face]
    );
    let child = 3 * child_face..3 * child_face + 3;
    let source = 3 * source_face..3 * source_face + 3;
    assert_eq!(
        result.mesh.corner_normals.as_ref().unwrap()[child.clone()],
        parent.corner_normals.as_ref().unwrap()[source.clone()]
    );
    assert_eq!(
        result.mesh.corner_uv0.as_ref().unwrap()[child.clone()],
        parent.corner_uv0.as_ref().unwrap()[source.clone()]
    );
    assert_eq!(
        result.mesh.corner_colours.as_ref().unwrap()[child],
        parent.corner_colours.as_ref().unwrap()[source]
    );
}

#[test]
fn mirrored_tetra_cap_keeps_source_winding_and_local_outward_normals() {
    let parent = tetra(true);
    let transform = mirror_x();
    let result = run(&parent, &transform, &params(Closure::Cap));
    assert!(result.report.world_winding_reversed);
    assert_eq!(result.report.cap_normal, [0.0, 0.0, -1.0]);
    near(result.report.loops[0].area_mm2, 0.5);
    near(signed_volume(&parent, &IDENTITY), 8.0 / 3.0);
    near(signed_volume(&parent, &transform), -8.0 / 3.0);
    near(signed_volume(&result.mesh, &IDENTITY), 7.0 / 3.0);
    near(signed_volume(&result.mesh, &transform), -7.0 / 3.0);
    assert_closed_oriented(&result.mesh);
    for (child_face, origin) in result.faces.iter().enumerate() {
        if let FaceOrigin::Unchanged {
            parent: source_face,
        } = origin
        {
            assert_unchanged_face_copy(&parent, &result, child_face, *source_face as usize);
        }
        if let FaceOrigin::Generated {
            role: GeneratedRole::Cap,
            ..
        } = origin
        {
            let [a, b, c] = result.mesh.triangles[child_face]
                .map(|i| world(&transform, result.mesh.positions[i as usize]));
            assert_eq!([a[2], b[2], c[2]], [0.0; 3]);
            assert!(
                cross(
                    [b[0] - a[0], b[1] - a[1], 0.0],
                    [c[0] - a[0], c[1] - a[1], 0.0]
                )[2] > 0.0,
                "mirrored world face order must retain the source's reversed winding"
            );
            for corner in 0..3 {
                assert_eq!(
                    result.mesh.corner_normals.as_ref().unwrap()[3 * child_face + corner],
                    [0.0, 0.0, -1.0]
                );
            }
        }
    }
    assert_generated_normals_follow_local_rows(&result);
}

#[test]
fn mirrored_tetra_offset_plinth_expands_world_footprint_without_rewinding() {
    let parent = tetra(true);
    let transform = mirror_x();
    let result = run(
        &parent,
        &transform,
        &params(Closure::Plinth {
            height_mm: 1.0,
            footprint_offset_mm: 0.25,
        }),
    );
    let side = 1.0 + (2.0 + 2.0f64.sqrt()) * 0.25;
    let far = 1.0 + (1.0 + 2.0f64.sqrt()) * 0.25;
    let volume = 7.0 / 3.0 + (1.0 + side + side * side) / 6.0;
    assert!(result.report.world_winding_reversed);
    assert_eq!(
        (result.report.wall_faces, result.report.bottom_faces),
        (6, 1)
    );
    assert_closed_oriented(&result.mesh);
    near(signed_volume(&result.mesh, &IDENTITY), volume);
    near(signed_volume(&result.mesh, &transform), -volume);
    let bounds = referenced_bounds(&result.mesh, &transform);
    // The retained upper tetra vertex (local x=2, world x=1) extends beyond
    // the new footprint, so whole-mesh bounds cannot locate that footprint.
    near(bounds[0][0], 1.0);
    near(bounds[1][0], 3.25);
    near(bounds[0][1], -0.25);
    near(bounds[1][1], 2.0);
    near(bounds[0][2], -1.0);
    near(bounds[1][2], 2.0);
    let mut bottom_area = 0.0;
    let mut bottom_points = Vec::new();
    for (face, origin) in result.faces.iter().enumerate() {
        if let FaceOrigin::Unchanged {
            parent: source_face,
        } = origin
        {
            assert_unchanged_face_copy(&parent, &result, face, *source_face as usize);
        }
        if let FaceOrigin::Generated {
            role: GeneratedRole::Bottom,
            ..
        } = origin
        {
            let [a, b, c] = result.mesh.triangles[face]
                .map(|i| world(&transform, result.mesh.positions[i as usize]));
            assert_eq!([a[2], b[2], c[2]], [-1.0; 3]);
            let ordered = cross(
                [b[0] - a[0], b[1] - a[1], 0.0],
                [c[0] - a[0], c[1] - a[1], 0.0],
            );
            assert!(
                ordered[2] > 0.0,
                "mirrored bottom keeps inward world row order"
            );
            bottom_area += ordered[2] * 0.5;
            bottom_points.extend([a, b, c]);
        }
    }
    // The three bottom corners prove the +0.25 mm world-space expansion
    // independently of the unchanged upper tetra's more distant vertices.
    bottom_points.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
    assert_eq!(bottom_points.len(), 3);
    for (actual, expected) in bottom_points.iter().zip([
        [3.0 - far, -0.25, -1.0],
        [3.25, -0.25, -1.0],
        [3.25, far, -1.0],
    ]) {
        for axis in 0..3 {
            near(actual[axis], expected[axis]);
        }
    }
    near(bottom_area, side * side * 0.5);
    assert_generated_normals_follow_local_rows(&result);
}

#[test]
fn triangle_soup_cut_shares_exact_geometric_edge_intersections() {
    let indexed = tetra(false);
    let mut soup = indexed.clone();
    soup.positions.clear();
    soup.triangles.clear();
    for row in &indexed.triangles {
        let start = soup.positions.len() as u32;
        soup.positions
            .extend(row.map(|i| indexed.positions[i as usize]));
        soup.triangles.push([start, start + 1, start + 2]);
    }
    let result = run(&soup, &IDENTITY, &params(Closure::Cap));
    assert_eq!(result.report.new_cut_vertices, 3);
    assert_eq!(result.mesh.positions.len(), 15);
    near(signed_volume(&result.mesh, &IDENTITY), 7.0 / 3.0);
    assert_closed_oriented(&result.mesh);
}

fn append(first: &Mesh, second: &Mesh) -> Mesh {
    let mut result = first.clone();
    let offset = result.positions.len() as u32;
    result.positions.extend_from_slice(&second.positions);
    result
        .triangles
        .extend(second.triangles.iter().map(|row| row.map(|i| i + offset)));
    result
        .face_materials
        .extend_from_slice(&second.face_materials);
    result
}
fn refused_section(mesh: &Mesh) {
    let before = mesh.clone();
    let mut work = Work::new(&EditLimits::default()).unwrap();
    let error = cut_mesh(mesh, &IDENTITY, 2, &params(Closure::Cap), &mut work).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code, error.field.as_deref()),
        ("edit_cut_refused", 2, Some("section"))
    );
    assert_eq!(mesh, &before);
}

#[test]
fn cap_refuses_an_existing_opening_nested_cavity_and_touching_loops() {
    let mut open = tetra(false);
    open.triangles.remove(1); // a missing side face crosses the cut section
    open.face_materials.remove(1);
    refused_section(&open);

    let outer = tetra(false);
    let mut cavity = tetra(false);
    for p in &mut cavity.positions {
        p[0] = 0.2 + 0.2 * p[0];
        p[1] = 0.2 + 0.2 * p[1];
        p[2] *= 0.2;
    }
    for row in &mut cavity.triangles {
        row.swap(1, 2);
    } // cavity's material side is inward
    refused_section(&append(&outer, &cavity));

    let mut touching = tetra(false);
    for p in &mut touching.positions {
        p[0] = -p[0];
        p[1] = -p[1];
    }
    refused_section(&append(&outer, &touching));
}

#[test]
fn wholly_removed_component_has_no_fabricated_child_relation() {
    let outer = tetra(false);
    let mut lower = tetra(false);
    for p in &mut lower.positions {
        p[2] -= 10.0;
    }
    let combined = append(&outer, &lower);
    let result = run(&combined, &IDENTITY, &params(Closure::Cap));
    assert_eq!(result.report.faces_removed, 4);
    assert!(result.faces.iter().all(|relation| match relation {
        FaceOrigin::Unchanged { parent } | FaceOrigin::Split { parent } => *parent < 4,
        FaceOrigin::Generated { .. } => true,
    }));
    near(signed_volume(&result.mesh, &IDENTITY), 7.0 / 3.0);
}

#[test]
fn cut_refuses_low_bytes_steps_and_cancellation_without_mutating_source() {
    let parent = tetra(false);
    let original = parent.clone();
    let mut small = EditLimits::default();
    small.max_bytes = 8;
    let mut work = Work::new(&small).unwrap();
    let error = cut_mesh(&parent, &IDENTITY, 2, &params(Closure::Cap), &mut work).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_budget_exceeded", Some("max_bytes"))
    );
    assert_eq!(parent, original);

    let mut small = EditLimits::default();
    small.max_work_steps = 1;
    let mut work = Work::new(&small).unwrap();
    let error = cut_mesh(&parent, &IDENTITY, 2, &params(Closure::Cap), &mut work).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.field.as_deref()),
        ("edit_budget_exceeded", Some("max_work_steps"))
    );
    assert_eq!(parent, original);

    let flag = Arc::new(AtomicBool::new(false));
    let mut limits = EditLimits::default();
    limits.cancellation = Some(flag.clone());
    let mut work = Work::new(&limits).unwrap();
    flag.store(true, Ordering::Relaxed);
    let error = cut_mesh(&parent, &IDENTITY, 2, &params(Closure::Cap), &mut work).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("edit_cancelled", 130)
    );
    assert_eq!(parent, original);
}

fn asset(mesh: Mesh) -> ModelAsset {
    ModelAsset {
        meshes: vec![mesh],
        objects: vec![ModelObject {
            id: "analytic-body".into(),
            name: "Analytic body".into(),
            mesh: 0,
            transform: IDENTITY,
        }],
        materials: ["source", "generated"]
            .map(|name| Material {
                name: name.into(),
                definition: serde_json::Value::Null,
            })
            .to_vec(),
        textures: Vec::new(),
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: Vec::new(),
    }
}

fn f64_buffer_hash<const N: usize>(rows: &[[f64; N]]) -> String {
    let bytes: Vec<u8> = rows
        .iter()
        .flat_map(|row| row.iter().flat_map(|v| v.to_le_bytes()))
        .collect();
    digest_bytes(&bytes)
}
fn u32_buffer_hash<const N: usize>(rows: &[[u32; N]]) -> String {
    let bytes: Vec<u8> = rows
        .iter()
        .flat_map(|row| row.iter().flat_map(|v| v.to_le_bytes()))
        .collect();
    digest_bytes(&bytes)
}
fn fixture_source(parent: &ModelAsset) -> SourceMesh {
    let mesh = &parent.meshes[0];
    let materials: Vec<u8> = mesh
        .face_materials
        .iter()
        .flat_map(|material| material.unwrap_or(u32::MAX).to_le_bytes())
        .collect();
    SourceMesh {
        object: 0,
        mesh: 0,
        // Pure in-memory lineage: the source buffer hashes below use the actual FM00
        // little-endian encoding. Publication must bind this fixture revision token to
        // an immutable record; this test does not claim store authentication.
        revision: ModelBinding {
            document_id: "analytic-cut".into(),
            revision: "r0001".into(),
            revision_sha256: digest_bytes(&serde_json::to_vec(parent).unwrap()),
        },
        positions_sha256: f64_buffer_hash(&mesh.positions),
        triangles_sha256: u32_buffer_hash(&mesh.triangles),
        corner_normals_sha256: mesh.corner_normals.as_ref().map(|v| f64_buffer_hash(v)),
        corner_uv0_sha256: mesh.corner_uv0.as_ref().map(|v| f64_buffer_hash(v)),
        corner_colours_sha256: mesh.corner_colours.as_ref().map(|v| f64_buffer_hash(v)),
        face_materials_sha256: digest_bytes(&materials),
    }
}
fn exact_cut_lineage(
    parent: &ModelAsset,
    result: &threedp_rs::modeller::operations::CutResult,
) -> CsrLineage {
    let mut offsets = vec![0];
    let mut entries = Vec::new();
    let mut classes = Vec::new();
    for origin in &result.faces {
        match *origin {
            FaceOrigin::Unchanged { parent } => {
                entries.push(Ancestor {
                    source_mesh: 0,
                    face: parent,
                    method: 0,
                });
                classes.push(FaceClass::Unchanged);
            }
            FaceOrigin::Split { parent } => {
                entries.push(Ancestor {
                    source_mesh: 0,
                    face: parent,
                    method: 0,
                });
                classes.push(FaceClass::Split);
            }
            FaceOrigin::Generated { role, .. } => classes.push(FaceClass::Generated(match role {
                GeneratedRole::Cap => GeneratedKind::Cap,
                GeneratedRole::Wall => GeneratedKind::PlinthSide,
                GeneratedRole::Bottom => GeneratedKind::PlinthBottom,
                GeneratedRole::Adapter => GeneratedKind::Adapter,
            })),
        }
        offsets.push(entries.len() as u64);
    }
    CsrLineage {
        source_table: vec![fixture_source(parent)],
        methods: vec![LineageMethod::ExactCut],
        child_object_offsets: vec![0, result.faces.len() as u64],
        offsets,
        entries,
        classes,
        corner_traces: result
            .split_corners
            .iter()
            .map(|trace| CornerTrace {
                child_face: trace.face as u64,
                weights: trace.weights,
            })
            .collect(),
        projection: Vec::new(),
    }
}
fn domains(parent_faces: usize, child_faces: usize) -> (Vec<FaceDomain>, Vec<FaceDomain>) {
    let same = FaceDomain {
        component: 0,
        role: 7,
        region: 3,
    };
    (vec![same; parent_faces], vec![same; child_faces])
}
fn feature(
    parent: &ModelAsset,
    source: &SourceMesh,
    face: usize,
    protect: bool,
) -> ResolvedFeature {
    ResolvedFeature {
        feature_id: "f0001".into(),
        name: "analytic-face".into(),
        protect,
        status: Resolution::Resolved {
            set: FaceSet::from_faces(
                parent,
                [FaceRef {
                    object: 0,
                    mesh: 0,
                    face,
                }],
            )
            .unwrap(),
            source: CarrySource::PriorCarry {
                revision: source.revision.clone(),
                membership_sha256: digest_bytes(&(face as u64).to_le_bytes()),
            },
        },
    }
}

#[test]
fn actual_cut_split_ancestry_carries_only_exact_surviving_descendants() {
    let parent = asset(tetra(true));
    let mut cut = params(Closure::Cap);
    cut.plane.point_mm[2] = -1.9;
    let result = run(&parent.meshes[0], &IDENTITY, &cut);
    let child = asset(result.mesh.clone());
    let csr = exact_cut_lineage(&parent, &result);
    let (p, c) = domains(4, result.faces.len());
    let labels = DomainMaps {
        parent: &p,
        child: &c,
    };
    let limits = LineageLimits::default();
    let report = validate_lineage(&parent, &child, &csr, &labels, &limits).unwrap();
    assert_eq!(
        (
            report.unchanged,
            report.split,
            report.generated,
            report.removed
        ),
        (1, 6, 1, 0)
    );
    assert!(report.exact_complete);
    let expected: Vec<_> = result
        .faces
        .iter()
        .enumerate()
        .filter_map(|(face, origin)| {
            (matches!(origin, FaceOrigin::Split { parent: 1 })).then_some(FaceRef {
                object: 0,
                mesh: 0,
                face,
            })
        })
        .collect();
    assert_eq!(expected.len(), 2);
    let selected = feature(&parent, &csr.source_table[0], 1, false);
    match transfer_feature(
        &selected,
        &parent,
        &child,
        &csr,
        &labels,
        ProtectionKind::Surface,
        None,
        &limits,
    )
    .unwrap()
    {
        FeatureTransfer::Carried {
            set,
            minimum_source_face_coverage,
            projected_faces,
        } => {
            assert_eq!(set.faces(), expected);
            assert_eq!(projected_faces, 0);
            near(minimum_source_face_coverage, 1.0 - (0.1 / 4.0f64).powi(2));
        }
        FeatureTransfer::Unresolved { reason, .. } => {
            panic!("exact surviving split should carry: {reason}")
        }
    }
    let protected = feature(&parent, &csr.source_table[0], 1, true);
    assert!(matches!(
        transfer_feature(
            &protected,
            &parent,
            &child,
            &csr,
            &labels,
            ProtectionKind::Surface,
            None,
            &limits
        )
        .unwrap(),
        FeatureTransfer::Unresolved { .. }
    ));
    let mut damaged = child.clone();
    damaged.meshes[0].corner_uv0.as_mut().unwrap()[3 * expected[0].face] = [0.37, 0.23];
    assert_eq!(
        validate_lineage(&parent, &damaged, &csr, &labels, &limits)
            .unwrap_err()
            .field
            .as_deref(),
        Some("corner_traces")
    );
}

#[test]
fn deleted_protected_face_and_unchanged_opening_remain_unresolved() {
    let mut lower = tetra(false);
    for p in &mut lower.positions {
        p[2] -= 10.0;
    }
    let parent = asset(append(&tetra(false), &lower));
    let result = run(&parent.meshes[0], &IDENTITY, &params(Closure::Cap));
    let child = asset(result.mesh.clone());
    let csr = exact_cut_lineage(&parent, &result);
    let (p, c) = domains(8, result.faces.len());
    let labels = DomainMaps {
        parent: &p,
        child: &c,
    };
    let limits = LineageLimits::default();
    let report = validate_lineage(&parent, &child, &csr, &labels, &limits).unwrap();
    assert_eq!(report.removed, 4);
    let deleted = feature(&parent, &csr.source_table[0], 4, true);
    match transfer_feature(
        &deleted,
        &parent,
        &child,
        &csr,
        &labels,
        ProtectionKind::Surface,
        None,
        &limits,
    )
    .unwrap()
    {
        FeatureTransfer::Unresolved {
            minimum_source_face_coverage,
            ..
        } => near(minimum_source_face_coverage, 0.0),
        FeatureTransfer::Carried { .. } => panic!("deleted protected face cannot carry"),
    }
    let opening = feature(&parent, &csr.source_table[0], 0, true);
    assert!(
        result
            .faces
            .iter()
            .any(|origin| *origin == FaceOrigin::Unchanged { parent: 0 })
    );
    match transfer_feature(
        &opening,
        &parent,
        &child,
        &csr,
        &labels,
        ProtectionKind::Opening,
        None,
        &limits,
    )
    .unwrap()
    {
        FeatureTransfer::Unresolved {
            reason,
            minimum_source_face_coverage,
        } => {
            near(minimum_source_face_coverage, 1.0);
            assert!(reason.contains("through-region") && reason.contains("clearance"));
        }
        FeatureTransfer::Carried { .. } => panic!("exact face alone does not prove an opening"),
    }
}

#[test]
fn two_geometrically_identical_projections_never_create_confident_feature_carry() {
    let mut single = tetra(false);
    single.positions.truncate(3);
    single.triangles.truncate(1);
    single.face_materials.truncate(1);
    let parent = asset(single);
    let mut child = parent.clone();
    child.meshes[0].triangles.push([0, 1, 2]);
    child.meshes[0].face_materials.push(Some(0));
    let csr = CsrLineage {
        source_table: vec![fixture_source(&parent)],
        methods: vec![LineageMethod::Projection],
        child_object_offsets: vec![0, 2],
        offsets: vec![0, 1, 2],
        entries: vec![
            Ancestor {
                source_mesh: 0,
                face: 0,
                method: 0
            };
            2
        ],
        classes: vec![FaceClass::Projected; 2],
        corner_traces: Vec::new(),
        projection: vec![
            ProjectionEvidence {
                entry: 0,
                distance_mm: 0.0,
                normal_dot: 1.0,
                local_coverage: 1.0,
            },
            ProjectionEvidence {
                entry: 1,
                distance_mm: 0.0,
                normal_dot: 1.0,
                local_coverage: 1.0,
            },
        ],
    };
    let (p, c) = domains(1, 2);
    let labels = DomainMaps {
        parent: &p,
        child: &c,
    };
    let limits = LineageLimits::default();
    let report = validate_lineage(&parent, &child, &csr, &labels, &limits).unwrap();
    assert_eq!(report.projected, 2);
    assert!(!report.exact_complete);
    let selected = feature(&parent, &csr.source_table[0], 0, false);
    match transfer_feature(
        &selected,
        &parent,
        &child,
        &csr,
        &labels,
        ProtectionKind::Surface,
        None,
        &limits,
    )
    .unwrap()
    {
        FeatureTransfer::Unresolved { reason, .. } => assert!(reason.contains("ambiguous")),
        FeatureTransfer::Carried { .. } => panic!("duplicate projected descendants are ambiguous"),
    }
}
