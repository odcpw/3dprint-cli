//! Read-only review reproductions for root's later integration window.
//! NOT registered, compiled or executed by Sol2. No runtime evidence is claimed.
//! Intended as an integration-test file after root links the wave2 modules.

use threedp_rs::modeller::camera::{Camera, Projection};
use threedp_rs::modeller::check::{
    CheckName, CheckOptions, CheckStatus, ShellOrientation, check_asset,
};
use threedp_rs::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
use threedp_rs::modeller::pick::{PickOptions, PickResult, SavedSample, pick};
use threedp_rs::modeller::spatial::{FaceRef, SpatialIndex, SpatialLimits};

type Point = [f64; 3];
type Triangle = [Point; 3];

fn asset(triangles: &[Triangle]) -> ModelAsset {
    ModelAsset {
        meshes: vec![Mesh {
            id: "review-soup".into(),
            positions: triangles.iter().flatten().copied().collect(),
            triangles: (0..triangles.len())
                .map(|i| [(3 * i) as u32, (3 * i + 1) as u32, (3 * i + 2) as u32])
                .collect(),
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; triangles.len()],
        }],
        objects: vec![ModelObject {
            id: "review-object".into(),
            name: "review-object".into(),
            mesh: 0,
            transform: IDENTITY,
        }],
        materials: vec![],
        textures: vec![],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: vec![],
    }
}

fn camera() -> Camera {
    Camera {
        eye_mm: [0.0, 0.0, 10.0],
        target_mm: [0.0; 3],
        up: [0.0, 1.0, 0.0],
        projection: Projection::Orthographic { width_mm: 10.0 },
        near_mm: 1.0,
        far_mm: 30.0,
        width: 101,
        height: 101,
        clip_planes: vec![],
    }
}

fn broad(z: f64) -> Triangle {
    [[-4.0, -4.0, z], [4.0, -4.0, z], [0.0, 4.0, z]]
}

fn face(index: usize) -> FaceRef {
    FaceRef {
        object: 0,
        mesh: 0,
        face: index,
    }
}

fn sample(index: usize, depth: f64) -> SavedSample {
    SavedSample {
        face: Some(face(index)),
        depth_mm: Some(depth),
    }
}

// x+y=1 everywhere on this triangle, while the centre ray has x+y=0.
// The closed AABB still intersects that ray along its x=y=0 vertical edge.
const PARALLEL_MISS: Triangle = [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 2.0]];

#[test]
fn exactly_parallel_disjoint_plane_is_a_miss_not_numerical_ambiguity() {
    let limits = SpatialLimits::default();
    let index = SpatialIndex::build(&asset(&[PARALLEL_MISS]), &limits).unwrap();
    let hits = index
        .ray_hits([0.0, 0.0, 10.0], [0.0, 0.0, -1.0], 1.0, 30.0, 8, &limits)
        .expect("the ray and triangle have disjoint exact planes");
    assert!(hits.is_empty(), "parallel plane invented a hit: {hits:?}");
}

#[test]
fn parallel_disjoint_triangle_does_not_block_a_visible_pick() {
    let limits = SpatialLimits::default();
    let index = SpatialIndex::build(&asset(&[PARALLEL_MISS, broad(-2.0)]), &limits).unwrap();
    let frame = camera().frame().unwrap();
    let result = pick(
        &index,
        &frame,
        [50, 50],
        &sample(1, 12.0),
        &PickOptions::default(),
        &limits,
    )
    .expect("disjoint parallel face must not abort the valid visible sample");
    match result {
        PickResult::Unique { hit } => {
            assert_eq!(hit.face, face(1));
            assert_eq!(hit.position_mm, [0.0, 0.0, -2.0]);
            assert_eq!(hit.depth_mm, 12.0);
        }
        other => panic!("the visible face is well inside the pixel footprint: {other:?}"),
    }
}

#[test]
fn fully_clipped_coplanar_triangle_does_not_abort_the_visible_pick() {
    // The ray lies in x=0, intersecting this face at 2<=z<=4. Every point
    // of this triangle is strictly outside the kept half-space z<=1.
    let clipped = [[0.0, -1.0, 2.0], [0.0, 1.0, 2.0], [0.0, 0.0, 4.0]];
    let limits = SpatialLimits::default();
    let index = SpatialIndex::build(&asset(&[clipped, broad(0.0)]), &limits).unwrap();
    let mut view = camera();
    view.clip_planes.push([0.0, 0.0, -1.0, 1.0]);
    let frame = view.frame().unwrap();
    for p in clipped {
        assert!(!frame.contains(p).unwrap());
    }
    let result = pick(
        &index,
        &frame,
        [50, 50],
        &sample(1, 10.0),
        &PickOptions::default(),
        &limits,
    )
    .expect("a strictly clipped face cannot make the visible ray ambiguous");
    match result {
        PickResult::Unique { hit } => {
            assert_eq!(hit.face, face(1));
            assert_eq!(hit.position_mm, [0.0; 3]);
            assert_eq!(hit.depth_mm, 10.0);
        }
        other => panic!("only the broad interior surface survives clipping: {other:?}"),
    }
}

fn topology_only() -> CheckOptions {
    CheckOptions {
        intersections: None,
        ..CheckOptions::default()
    }
}

#[test]
fn underflow_is_not_proof_of_exact_zero_area() {
    // Inputs are exact, distinct, finite binary powers; the mathematical area
    // is 2^-1201, but orient2d's initial products underflow to zero.
    let s = 2.0_f64.powi(-600);
    let model = asset(&[[[0.0; 3], [s, 0.0, 0.0], [0.0, s, 0.0]]]);
    let report = check_asset(&model, &topology_only()).unwrap();
    let section = report.section(CheckName::DegenerateFaces).unwrap();
    assert_eq!(
        section.findings, 0,
        "nonzero exact area must not become a defect: {section:?}"
    );
    // Correct scaling may prove it proper; a numerical-domain guard may instead
    // leave it unchecked. Neither may claim that this face has zero area.
    assert_ne!(section.status, CheckStatus::Failed);
}

#[test]
fn overflowing_predicate_is_not_proof_that_a_collinear_face_is_proper() {
    let s = 2.0_f64.powi(600);
    let model = asset(&[[[0.0; 3], [s, s, 0.0], [2.0 * s, 2.0 * s, 0.0]]]);
    let report = check_asset(&model, &topology_only()).unwrap();
    let section = report.section(CheckName::DegenerateFaces).unwrap();
    // The face is collinear. Exact/scaled handling can report a defect; otherwise
    // arithmetic overflow must be inconclusive, never a completed clean section.
    assert_ne!(
        section.status,
        CheckStatus::Completed,
        "NaN != 0 is not an orientation proof: {section:?}"
    );
    assert!(
        section.findings > 0 || section.inconclusive > 0,
        "the known degeneracy cannot disappear: {section:?}"
    );
}

fn outward_tetrahedron(s: f64, origin: Point) -> [Triangle; 4] {
    let p = [
        origin,
        [origin[0] + s, origin[1], origin[2]],
        [origin[0], origin[1] + s, origin[2]],
        [origin[0], origin[1], origin[2] + s],
    ];
    [
        [p[0], p[2], p[1]],
        [p[0], p[1], p[3]],
        [p[0], p[3], p[2]],
        [p[1], p[2], p[3]],
    ]
}

#[test]
fn world_volume_underflow_cannot_reverse_an_outward_shell() {
    let mut model = asset(&outward_tetrahedron(2.0_f64.powi(-170), [0.0; 3]));
    for axis in 0..3 {
        model.objects[0].transform[axis][axis] = 2.0_f64.powi(-190);
    }
    // Local volume = 2^-510/6, det = 2^-570: both positive and representable.
    // Their product 2^-1080/6 underflows, but this positive scale cannot invert it.
    let report = check_asset(&model, &topology_only()).unwrap();
    let section = report.section(CheckName::ShellOrientation).unwrap();
    assert_eq!(
        section.findings, 0,
        "underflow must not invent inverted_shell: {section:?}"
    );
    assert_eq!(report.shells.len(), 1);
    assert_eq!(report.shells[0].orientation, ShellOrientation::Outward);
}

#[test]
fn control_world_transform_and_provenance_match_the_camera_pick_contract() {
    let mut model = asset(&[broad(0.0)]);
    model.objects[0].transform[2][3] = 3.0;
    // These matrices describe transformations already applied before this API.
    model.source_to_mm_z_up[0][0] = 1000.0;
    model.normalization[2][2] = 17.0;
    let limits = SpatialLimits::default();
    let index = SpatialIndex::build(&model, &limits).unwrap();
    assert_eq!(index.triangle(face(0)).unwrap().positions, broad(3.0));
    let result = pick(
        &index,
        &camera().frame().unwrap(),
        [50, 50],
        &sample(0, 7.0),
        &PickOptions::default(),
        &limits,
    )
    .unwrap();
    match result {
        PickResult::Unique { hit } => {
            assert_eq!(hit.face, face(0));
            assert_eq!(hit.position_mm, [0.0, 0.0, 3.0]);
            assert_eq!(hit.depth_mm, 7.0);
        }
        other => panic!("unexpected control result: {other:?}"),
    }
}

// For root's bounded time/cancellation investigation only; no test calls this.
// Two shells already exercise the unchecked AABB-rejection branch; N copies
// give N*(N-1) rejected enclosure candidates and zero containment visits.
// Do not infer a measured runtime from this unexecuted generator.
#[allow(dead_code)]
fn disjoint_shell_review_geometry(count: usize) -> ModelAsset {
    assert!(count <= 10_000, "review geometry must stay small");
    let triangles: Vec<Triangle> = (0..count)
        .flat_map(|i| outward_tetrahedron(1.0, [3.0 * i as f64, 0.0, 0.0]))
        .collect();
    asset(&triangles)
}
