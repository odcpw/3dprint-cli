//! Independent FM01/FM04 fixtures. Every coordinate is a literal or a one-line
//! affine map written here; no implementation helper produces an expectation.
//! Intended location after integration: rust-port/tests/common/ (root moves it).
#![allow(dead_code)]

pub mod bind;

use threedp_rs::modeller::mesh::{IDENTITY, Matrix4, Mesh, ModelAsset, ModelObject};

pub fn mesh(id: &str, positions: Vec<[f64; 3]>, triangles: Vec<[u32; 3]>) -> Mesh {
    let faces = triangles.len();
    Mesh {
        id: id.into(),
        positions,
        triangles,
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
        face_materials: vec![None; faces],
    }
}

pub fn asset(meshes: Vec<Mesh>, objects: Vec<(&str, usize, Matrix4)>) -> ModelAsset {
    ModelAsset {
        meshes,
        objects: objects
            .into_iter()
            .map(|(name, mesh, transform)| ModelObject {
                id: name.into(),
                name: name.into(),
                mesh,
                transform,
            })
            .collect(),
        materials: vec![],
        textures: vec![],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: vec![],
    }
}

/// diag(s) then translate t, as a row-major column-vector matrix.
pub fn scale_translate(s: [f64; 3], t: [f64; 3]) -> Matrix4 {
    [
        [s[0], 0.0, 0.0, t[0]],
        [0.0, s[1], 0.0, t[1]],
        [0.0, 0.0, s[2], t[2]],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

pub fn translate(t: [f64; 3]) -> Matrix4 {
    scale_translate([1.0; 3], t)
}

// ------------------------------------------------------------------ petal scene
//
// Mesh 0 "petal": the square [0,10]² at local z = 0, triangles
//   face 0 = (0,0)-(10,0)-(10,10)   covers y <= x, counter-clockwise from +Z
//   face 1 = (0,0)-(10,10)-(0,10)   covers y >= x
// sharing the diagonal edge (0,0)-(10,10).
// Object 0 "front-petal": translate z +5          -> square at z = 5
// Object 1 "back-petal":  identity                -> square at z = 0, fully behind object 0 from +Z
// Object 2 "mirrored":    scale (-1, 2, 1), translate x +30
//                         -> x in [20,30], y in [0,20], z = 0; det < 0, so its winding faces -Z.

pub fn petal_scene() -> ModelAsset {
    let petal = mesh(
        "petal",
        vec![
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [10.0, 10.0, 0.0],
            [0.0, 10.0, 0.0],
        ],
        vec![[0, 1, 2], [0, 2, 3]],
    );
    asset(
        vec![petal],
        vec![
            ("front-petal", 0, translate([0.0, 0.0, 5.0])),
            ("back-petal", 0, IDENTITY),
            (
                "mirrored",
                0,
                scale_translate([-1.0, 2.0, 1.0], [30.0, 0.0, 0.0]),
            ),
        ],
    )
}

/// Hand-derived visible face of `petal_scene` along -Z at world (x, y), or None.
/// Returns Err(()) exactly on the shared diagonal of a visible petal (a seam tie).
pub fn petal_truth(x: f64, y: f64) -> Result<Option<(usize, usize, f64)>, ()> {
    // (object, face, world z of the hit)
    if (0.0..=10.0).contains(&x) && (0.0..=10.0).contains(&y) {
        return if y < x {
            Ok(Some((0, 0, 5.0)))
        } else if y > x {
            Ok(Some((0, 1, 5.0)))
        } else {
            Err(())
        };
    }
    if (20.0..=30.0).contains(&x) && (0.0..=20.0).contains(&y) {
        let (lx, ly) = (30.0 - x, y / 2.0);
        return if ly < lx {
            Ok(Some((2, 0, 0.0)))
        } else if ly > lx {
            Ok(Some((2, 1, 0.0)))
        } else {
            Err(())
        };
    }
    Ok(None)
}

// ------------------------------------------------------------------ closed shells

/// Twelve triangles of the axis box [lo, hi]; outward counter-clockwise when
/// `outward`, every triangle reversed otherwise. Corner i has bit k set when
/// its k coordinate is hi. Hand-verified cross products (see handoff).
pub fn box_triangles(base: u32, outward: bool) -> Vec<[u32; 3]> {
    let t = [
        [0, 2, 3],
        [0, 3, 1], // -Z
        [4, 5, 7],
        [4, 7, 6], // +Z
        [0, 1, 5],
        [0, 5, 4], // -Y
        [2, 6, 7],
        [2, 7, 3], // +Y
        [0, 4, 6],
        [0, 6, 2], // -X
        [1, 3, 7],
        [1, 7, 5], // +X
    ];
    t.iter()
        .map(|&[a, b, c]| {
            if outward {
                [base + a, base + b, base + c]
            } else {
                [base + a, base + c, base + b]
            }
        })
        .collect()
}

pub fn box_positions(lo: [f64; 3], hi: [f64; 3]) -> Vec<[f64; 3]> {
    (0..8)
        .map(|i| {
            [
                if i & 1 == 1 { hi[0] } else { lo[0] },
                if i & 2 == 2 { hi[1] } else { lo[1] },
                if i & 4 == 4 { hi[2] } else { lo[2] },
            ]
        })
        .collect()
}

/// Outward tetrahedron (0,0,0),(10,0,0),(0,10,0),(0,0,10); volume 1000/6.
pub const TETRA_POSITIONS: [[f64; 3]; 4] = [
    [0.0, 0.0, 0.0],
    [10.0, 0.0, 0.0],
    [0.0, 10.0, 0.0],
    [0.0, 0.0, 10.0],
];
pub const TETRA_TRIANGLES: [[u32; 3]; 4] = [[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];

pub fn tetra_mesh(id: &str) -> Mesh {
    mesh(id, TETRA_POSITIONS.to_vec(), TETRA_TRIANGLES.to_vec())
}

/// One object at identity placing one mesh.
pub fn single(m: Mesh) -> ModelAsset {
    asset(vec![m], vec![("part", 0, IDENTITY)])
}

/// Expand every triangle to three independent corners (STL-style soup).
pub fn soup(m: &Mesh) -> Mesh {
    let positions: Vec<[f64; 3]> = m
        .triangles
        .iter()
        .flatten()
        .map(|&i| m.positions[i as usize])
        .collect();
    let triangles = (0..m.triangles.len() as u32)
        .map(|t| [3 * t, 3 * t + 1, 3 * t + 2])
        .collect();
    mesh(&format!("{}-soup", m.id), positions, triangles)
}
