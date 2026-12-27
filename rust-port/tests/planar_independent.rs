//! Independent FS04 geometry checks. Analytic software solids are constructed
//! below; captured development inputs remain in private regression tests.
//! Expectations come from shape
//! definitions, not from another invocation of the sectioning implementation.
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use threedp_rs::evidence;
use threedp_rs::manufacturing::{
    Feature, FeatureMapping, FixedSlabs, Geometry, IDENTITY, ManufacturingObject, ObjectRole,
    ResourceBudget, Selector,
};
use threedp_rs::planar::*;

type Vertex = [f64; 3];
type Triangle = [Vertex; 3];

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs04-independent-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn object(&self, triangles: &[Triangle]) -> ManufacturingObject {
        // A real binary STL goes through the production hash-bound importer.
        // The zero attribute count and computed normals are standard STL data.
        let path = self.0.join("analytic.stl");
        let mut bytes = vec![0_u8; 80];
        bytes.extend_from_slice(&(triangles.len() as u32).to_le_bytes());
        for [a, b, c] in triangles {
            let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let n = [
                u[1] * v[2] - u[2] * v[1],
                u[2] * v[0] - u[0] * v[2],
                u[0] * v[1] - u[1] * v[0],
            ];
            let norm = n.iter().map(|x| x * x).sum::<f64>().sqrt();
            for xyz in [n.map(|x| x / norm), *a, *b, *c] {
                for value in xyz {
                    bytes.extend_from_slice(&(value as f32).to_le_bytes());
                }
            }
            bytes.extend_from_slice(&0_u16.to_le_bytes());
        }
        fs::write(&path, bytes).unwrap();
        object_at(&path)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn object_at(path: &Path) -> ManufacturingObject {
    ManufacturingObject {
        id: "independent-solid".into(),
        instance_id: "instance-1".into(),
        role: ObjectRole::FinishedModel,
        geometry: Geometry {
            artifact: evidence::artifact(path).unwrap(),
            units: "mm".into(),
            source_to_part: IDENTITY,
            part_to_plate: IDENTITY,
        },
        material_id: "analytic-material".into(),
        pin_contacts: vec![],
    }
}

fn resources() -> ResourceBudget {
    ResourceBudget {
        memory_bytes: 64 * 1024 * 1024,
        wall_time_seconds: 30,
        max_candidates: 1,
        max_input_bytes: 1024 * 1024,
    }
}

fn budget() -> WorkBudget {
    WorkBudget::new(&resources()).unwrap()
}

fn slab_at(z: f64) -> LayerSlab {
    let q = Quantizer::new(&AccuracyPolicy::default()).unwrap();
    LayerSlab {
        index: 0,
        bottom: q.tick(z - 0.125).unwrap(),
        section: q.tick(z).unwrap(),
        top: q.tick(z + 0.125).unwrap(),
        requested_bottom_mm: z - 0.125,
        requested_top_mm: z + 0.125,
        final_sliver: false,
        source_top_mm: None,
        top_quantization_delta_mm: 0.0,
    }
}

fn attributed_at(object: &ManufacturingObject, features: &[Feature], z: f64) -> LayerSection {
    let policy = AccuracyPolicy::default();
    let mut work = budget();
    let mesh = load_object(object, features, &policy, &mut work).unwrap();
    let slab = slab_at(z);
    let mut result = section_mesh(&mesh, std::slice::from_ref(&slab), &policy, &mut work).unwrap();
    assert_eq!(result.len(), 1);
    let section = result.remove(0);
    assert_eq!(&section.object, object);
    assert_eq!(section.slab, slab);
    assert!(section.numerical_error_bound_mm.is_finite());
    assert!(section.numerical_error_bound_mm >= 0.);
    assert!(section.numerical_error_bound_mm <= policy.max_boundary_error_mm);
    assert!(
        section.source_tessellation_error_mm.is_none(),
        "STL cannot invent a source error guarantee"
    );
    section
}

fn section_at(object: &ManufacturingObject, z: f64) -> PolygonSet {
    attributed_at(object, &[], z).polygons
}

fn quad(out: &mut Vec<Triangle>, vertices: [Vertex; 4], alternate: bool) {
    let [a, b, c, d] = vertices;
    if alternate {
        out.extend([[a, b, d], [b, c, d]]);
    } else {
        out.extend([[a, b, c], [a, c, d]]);
    }
}

fn cuboid(lo: Vertex, hi: Vertex, alternate: bool) -> Vec<Triangle> {
    let [x, y, z] = lo;
    let [u, v, w] = hi;
    let p = [
        [x, y, z],
        [u, y, z],
        [u, v, z],
        [x, v, z],
        [x, y, w],
        [u, y, w],
        [u, v, w],
        [x, v, w],
    ];
    let mut faces = vec![];
    for indices in [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [1, 2, 6, 5],
        [2, 3, 7, 6],
        [3, 0, 4, 7],
    ] {
        quad(&mut faces, indices.map(|i| p[i]), alternate);
    }
    faces
}

fn square_tube(alternate: bool) -> Vec<Triangle> {
    // A single connected boundary, outer 10 x 10, through opening 4 x 4,
    // height 4. Inner wall winding points into the empty through opening.
    let outer = [[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
    let inner = [[3., 3.], [7., 3.], [7., 7.], [3., 7.]];
    let lift = |p: [f64; 2], z| [p[0], p[1], z];
    let mut faces = vec![];
    for i in 0..4 {
        let j = (i + 1) % 4;
        let (a, b, c, d) = (
            lift(outer[i], 0.),
            lift(outer[j], 0.),
            lift(outer[j], 4.),
            lift(outer[i], 4.),
        );
        let (e, f, g, h) = (
            lift(inner[i], 0.),
            lift(inner[j], 0.),
            lift(inner[j], 4.),
            lift(inner[i], 4.),
        );
        for vertices in [[a, b, c, d], [f, e, h, g], [d, c, g, h], [b, a, e, f]] {
            quad(&mut faces, vertices, alternate);
        }
    }
    faces
}

fn octahedron() -> Vec<Triangle> {
    let equator = [[2., 0., 0.], [0., 2., 0.], [-2., 0., 0.], [0., -2., 0.]];
    let mut faces = vec![];
    for i in 0..4 {
        let j = (i + 1) % 4;
        faces.push([equator[i], equator[j], [0., 0., 2.]]);
        faces.push([equator[j], equator[i], [0., 0., -2.]]);
    }
    faces
}

fn signed_area2(ring: &Ring) -> i128 {
    // Independent measurement of the returned integer geometry. Test fixtures
    // stay far below i128 overflow; do not use production area as its own oracle.
    let mut sum = 0;
    for i in 0..ring.points.len() {
        let a = ring.points[i];
        let b = ring.points[(i + 1) % ring.points.len()];
        sum += i128::from(a.x) * i128::from(b.y) - i128::from(a.y) * i128::from(b.x);
    }
    sum
}

fn assert_area(polygons: &PolygonSet, expected: f64, tolerance: f64) {
    let policy = AccuracyPolicy::default();
    let mut area2 = 0;
    for region in &polygons.regions {
        assert!(signed_area2(&region.outer) > 0, "outer winding: {region:?}");
        area2 += signed_area2(&region.outer);
        for hole in &region.holes {
            assert!(signed_area2(hole) < 0, "cavity winding: {hole:?}");
            area2 += signed_area2(hole);
        }
    }
    let measured = area2 as f64 * policy.quantum_mm.powi(2) / 2.;
    assert!(
        (measured - expected).abs() <= tolerance,
        "independent area {measured}, expected {expected} +/- {tolerance}; {polygons:?}"
    );
    let reported = polygons.area_mm2(&policy).unwrap();
    assert!(
        (reported - measured).abs() < 1e-9,
        "reported {reported}, measured {measured}"
    );
}

fn has_material(polygons: &PolygonSet, xy: [f64; 2]) -> bool {
    let q = Quantizer::new(&AccuracyPolicy::default()).unwrap();
    polygons.contains_point(q.point(xy).unwrap())
}

fn boundary_samples(ring: &Ring) -> Vec<[f64; 2]> {
    // Endpoints and segment midpoints catch chord shortcuts that a vertex-only
    // radius check would miss. For a circular chord the maximum radial deficit
    // is attained at its midpoint.
    let q = AccuracyPolicy::default().quantum_mm;
    let mut samples = vec![];
    for i in 0..ring.points.len() {
        let a = ring.points[i];
        let b = ring.points[(i + 1) % ring.points.len()];
        samples.push([a.x as f64 * q, a.y as f64 * q]);
        samples.push([(a.x + b.x) as f64 * q / 2., (a.y + b.y) as f64 * q / 2.]);
    }
    samples
}

fn rectangle_ticks(lo: [i64; 2], hi: [i64; 2]) -> Ring {
    Ring {
        points: vec![
            Point { x: lo[0], y: lo[1] },
            Point { x: hi[0], y: lo[1] },
            Point { x: hi[0], y: hi[1] },
            Point { x: lo[0], y: hi[1] },
        ],
    }
}

fn rectangle(lo: [f64; 2], hi: [f64; 2]) -> Ring {
    let q = Quantizer::new(&AccuracyPolicy::default()).unwrap();
    rectangle_ticks(
        lo.map(|x| q.tick(x).unwrap()),
        hi.map(|x| q.tick(x).unwrap()),
    )
}

fn polygons(rings: Vec<Ring>) -> PolygonSet {
    PolygonSet::from_rings(rings, &AccuracyPolicy::default(), &mut budget()).unwrap()
}

#[test]
fn through_hole_preserves_cavity_winding_across_alternate_triangulations() {
    let workspace = Workspace::new();
    let mut previous = None;
    for alternate in [false, true] {
        let mut faces = square_tube(alternate);
        for permute in [false, true] {
            if permute {
                faces.reverse(); // Reorder faces, without changing their winding.
            }
            let object = workspace.object(&faces);
            let section = section_at(&object, 1.25);
            assert_area(&section, 84., 1e-9);
            assert_eq!(section.regions.len(), 1);
            assert_eq!(section.regions[0].holes.len(), 1);
            assert!(has_material(&section, [1., 5.]));
            assert!(!has_material(&section, [5., 5.]));
            assert!(!has_material(&section, [-1., 5.]));
            if let Some(expected) = &previous {
                assert_eq!(
                    &section, expected,
                    "equivalent planar boundaries must canonicalize identically"
                );
            }
            previous = Some(section);
        }
    }
}

#[test]
fn inward_nested_shell_is_an_enclosed_void_not_a_filled_object() {
    let workspace = Workspace::new();
    let mut faces = cuboid([0., 0., 0.], [10., 10., 10.], false);
    let mut cavity = cuboid([3., 3., 3.], [7., 7., 7.], true);
    for face in &mut cavity {
        face.swap(1, 2); // Outward from material points into the enclosed void.
    }
    faces.extend(cavity);
    let object = workspace.object(&faces);
    let below = section_at(&object, 1.);
    assert_area(&below, 100., 1e-9);
    assert!(has_material(&below, [5., 5.]));
    let middle = section_at(&object, 5.);
    assert_area(&middle, 84., 1e-9);
    assert_eq!(middle.regions.len(), 1);
    assert_eq!(middle.regions[0].holes.len(), 1);
    assert!(!has_material(&middle, [5., 5.]));
}

#[test]
fn plane_through_octahedron_vertices_and_edges_has_the_analytic_diamond() {
    let workspace = Workspace::new();
    let object = workspace.object(&octahedron());
    for (z, expected_area, half_diagonal) in [(-1., 2., 1.), (0., 8., 2.), (1., 2., 1.)] {
        let section = section_at(&object, z);
        assert_area(&section, expected_area, 1e-9);
        assert_eq!(section.regions.len(), 1);
        assert!(section.regions[0].holes.is_empty());
        assert!(has_material(&section, [0., 0.]));
        assert!(!has_material(
            &section,
            [half_diagonal * 0.75, half_diagonal * 0.75]
        ));
        let q = AccuracyPolicy::default().quantum_mm;
        for point in &section.regions[0].outer.points {
            assert!(
                ((point.x.abs() + point.y.abs()) as f64 * q - half_diagonal).abs() < 1e-9,
                "diamond boundary at z={z}: {point:?}"
            );
        }
    }
}

#[test]
fn explicit_reflection_preserves_solid_orientation_and_hole_after_transform_composition() {
    let workspace = Workspace::new();
    let mut object = workspace.object(&square_tube(false));
    // Source x reflection + anisotropic scaling, then plate translation.
    // The transformed outer rectangle is [10,30] x [5,35]; the hole is
    // [16,24] x [14,26], so material area is 600 - 96 = 504.
    object.geometry.source_to_part[0][0] = -2.;
    object.geometry.source_to_part[1][1] = 3.;
    object.geometry.part_to_plate[0][3] = 30.;
    object.geometry.part_to_plate[1][3] = 5.;
    let section = section_at(&object, 2.);
    assert_area(&section, 504., 1e-9);
    assert_eq!(section.regions.len(), 1);
    assert_eq!(section.regions[0].holes.len(), 1);
    assert!(has_material(&section, [12., 20.]));
    assert!(!has_material(&section, [20., 20.]));
    assert!(!has_material(&section, [9., 20.]));
}

#[test]
fn canonical_contours_keep_exact_source_face_feature_attribution() {
    let workspace = Workspace::new();
    let object = workspace.object(&cuboid([0., 0., 0.], [4., 4., 4.], false));
    let feature = Feature {
        id: "front-wall".into(),
        object_id: object.id.clone(),
        description: "The two source triangles on y=0".into(),
        lineage: vec!["analytic-cuboid-front".into()],
        mapping: FeatureMapping::Direct {
            geometry: object.geometry.clone(),
            selector: Selector::Faces {
                indices: vec![4, 5],
            },
        },
    };
    let section = attributed_at(&object, std::slice::from_ref(&feature), 2.);
    assert_area(&section.polygons, 16., 1e-9);
    assert_eq!(section.inherited_features, vec![feature]);
    assert_eq!(section.polygons.regions[0].outer.points.len(), 4);
    assert_eq!(
        section.segments.len(),
        8,
        "source subdivisions survive contour canonicalization"
    );
    let mut attributed_faces = vec![];
    for segment in &section.segments {
        assert!(segment.face_index < 12);
        let front = [4, 5].contains(&segment.face_index);
        assert_eq!(segment.features.len(), usize::from(front), "{segment:?}");
        if front {
            assert_eq!(segment.start.y, 0);
            assert_eq!(segment.end.y, 0);
            assert_eq!(segment.features[0].feature_id, "front-wall");
            assert_eq!(segment.features[0].relation, "exact_source_face");
            attributed_faces.push(segment.face_index);
        }
    }
    attributed_faces.sort_unstable();
    assert_eq!(attributed_faces, vec![4, 5]);
}

#[test]
fn fixed_slabs_retain_resolvable_final_remainder_and_refuse_unresolvable_one() {
    let policy = AccuracyPolicy::default();
    let request = FixedSlabs {
        origin_z_mm: 0.,
        height_mm: 0.3,
        count: 4,
    };
    let slabs = fixed_slabs(&request, 1., &policy, &mut budget()).unwrap();
    let ticks: Vec<_> = slabs.iter().map(|s| (s.bottom, s.section, s.top)).collect();
    assert_eq!(
        ticks,
        vec![
            (0, 15_000, 30_000),
            (30_000, 45_000, 60_000),
            (60_000, 75_000, 90_000),
            (90_000, 95_000, 100_000)
        ]
    );
    assert!(slabs[..3].iter().all(|s| !s.final_sliver));
    assert!(slabs[3].final_sliver);
    assert_eq!(slabs[3].requested_top_mm, 1.);
    let workspace = Workspace::new();
    let object = workspace.object(&cuboid([0., 0., 0.], [2., 3., 1.], false));
    let mut work = budget();
    let mesh = load_object(&object, &[], &policy, &mut work).unwrap();
    let sections = section_mesh(&mesh, &slabs, &policy, &mut work).unwrap();
    assert_eq!(sections.len(), 4);
    for (index, section) in sections.iter().enumerate() {
        assert_eq!(section.slab, slabs[index]);
        assert_area(&section.polygons, 6., 1e-9);
    }
    let too_small = fixed_slabs(&request, 0.90001, &policy, &mut budget()).unwrap_err();
    assert_eq!(
        too_small.code, "unresolvable_slab",
        "a positive sliver must not disappear"
    );
}

#[test]
fn open_side_and_duplicate_face_remain_located_import_refusals() {
    let workspace = Workspace::new();
    let closed = cuboid([0., 0., 0.], [4., 4., 4.], false);
    // Omit both triangles from the y-min wall, which crosses the section plane.
    let mut open = closed.clone();
    open.drain(4..6);
    let mut duplicated = closed.clone();
    duplicated.push(closed[4]);
    for (name, code, faces) in [
        ("open wall", "boundary_edge", open),
        ("duplicate face", "duplicate_face", duplicated),
    ] {
        let object = workspace.object(&faces);
        let error =
            load_object(&object, &[], &AccuracyPolicy::default(), &mut budget()).expect_err(name);
        assert_eq!(
            error.object_id.as_deref(),
            Some(object.id.as_str()),
            "{name}: {error:?}"
        );
        assert!(
            !error.faces.is_empty(),
            "{name} must locate source faces: {error:?}"
        );
        assert!(!error.message.is_empty());
        assert_eq!(
            error.code, code,
            "the planted geometry must cause refusal: {error:?}"
        );
    }
}

#[cfg(threedp_private_regressions)]
include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/planar_independent-regressions.rs"));

#[test]
fn rectangle_boolean_areas_and_difference_hole_are_exact() {
    let policy = AccuracyPolicy::default();
    let a = polygons(vec![rectangle([0., 0.], [4., 4.])]);
    let b = polygons(vec![rectangle([2., 0.], [6., 4.])]);
    for (op, expected) in [
        (BooleanOp::Union, 24.),
        (BooleanOp::Intersection, 8.),
        (BooleanOp::Difference, 8.),
    ] {
        let result = a.boolean(&b, op, &policy, &mut budget()).unwrap();
        assert_area(&result.polygons, expected, 1e-9);
        assert_eq!(result.polygons.regions.len(), 1);
        assert!(result.polygons.regions[0].holes.is_empty());
        assert!(result.boundary_error_bound_mm <= policy.max_boundary_error_mm);
    }
    let outer = polygons(vec![rectangle([0., 0.], [10., 10.])]);
    let inner = polygons(vec![rectangle([3., 3.], [7., 7.])]);
    let cut = outer
        .boolean(&inner, BooleanOp::Difference, &policy, &mut budget())
        .unwrap();
    assert_area(&cut.polygons, 84., 1e-9);
    assert_eq!(cut.polygons.regions.len(), 1);
    assert_eq!(cut.polygons.regions[0].holes.len(), 1);
    assert_eq!(cut.output_holes, 1);
    assert!(has_material(&cut.polygons, [1., 5.]));
    assert!(!has_material(&cut.polygons, [5., 5.]));
    let restored = cut
        .polygons
        .boolean(&inner, BooleanOp::Union, &policy, &mut budget())
        .unwrap();
    assert_area(&restored.polygons, 100., 1e-9);
    assert!(restored.polygons.regions[0].holes.is_empty());
}

#[test]
fn boolean_component_reports_keep_distant_cavities_and_nested_island_ownership() {
    let policy = AccuracyPolicy::default();
    let mut near_hole = rectangle([2., 2.], [8., 8.]);
    near_hole.points.reverse();
    let mut far_hole = rectangle([22., 2.], [28., 8.]);
    far_hole.points.reverse();
    let source = polygons(vec![
        rectangle([0., 0.], [10., 10.]),
        near_hole,
        rectangle([4., 4.], [6., 6.]),
        rectangle([20., 0.], [30., 10.]),
        far_hole,
    ]);
    assert_eq!(source.regions.len(), 3);
    assert_area(&source, 132., 1e-9);
    let fill = polygons(vec![rectangle([2., 2.], [8., 8.])]);
    let joined = source
        .boolean(&fill, BooleanOp::Union, &policy, &mut budget())
        .unwrap();
    assert_area(&joined.polygons, 164., 1e-9);
    assert_eq!(joined.filled_input_holes, [(0, 0)]);
    assert!(joined.vanished_input_components.is_empty());
    assert!(joined.split_input_components.is_empty());
    assert_eq!(joined.output_components, 2);
    assert!(has_material(&joined.polygons, [3., 3.]));
    assert!(!has_material(&joined.polygons, [23., 3.]));

    let erase = polygons(vec![rectangle([-1., -1.], [11., 11.])]);
    let cut = source
        .boolean(&erase, BooleanOp::Difference, &policy, &mut budget())
        .unwrap();
    assert_area(&cut.polygons, 64., 1e-9);
    assert_eq!(cut.vanished_input_components, [0, 1]);
    assert!(cut.filled_input_holes.is_empty());
    assert!(cut.split_input_components.is_empty());
    assert_eq!(cut.output_holes, 1);
    assert!(!has_material(&cut.polygons, [5., 5.]));
    assert!(!has_material(&cut.polygons, [25., 5.]));

    let strip = polygons(vec![rectangle([4., -1.], [6., 11.])]);
    let split = source
        .boolean(&strip, BooleanOp::Difference, &policy, &mut budget())
        .unwrap();
    assert_area(&split.polygons, 120., 1e-9);
    assert_eq!(split.vanished_input_components, [1]);
    assert_eq!(split.split_input_components, [0]);
    assert!(split.filled_input_holes.is_empty());
}

#[test]
fn miter_offset_moves_outer_and_cavity_in_opposite_material_directions() {
    let policy = AccuracyPolicy::default();
    let mut hole = rectangle([3., 3.], [7., 7.]);
    hole.points.reverse();
    let ring = polygons(vec![rectangle([0., 0.], [10., 10.]), hole]);
    for (delta, expected) in [(1., 140.), (-1., 28.)] {
        // +1: 12^2 - 2^2. -1: 8^2 - 6^2. Square-corner miter geometry.
        let result = ring
            .offset(
                delta,
                OffsetJoin::Miter { limit: 2. },
                &policy,
                &mut budget(),
            )
            .unwrap();
        assert_area(&result.polygons, expected, 1e-9);
        assert_eq!(result.polygons.regions.len(), 1);
        assert_eq!(result.polygons.regions[0].holes.len(), 1);
        assert!(!has_material(&result.polygons, [5., 5.]));
        assert!(result.vanished_input_components.is_empty());
        assert!(result.boundary_error_bound_mm <= policy.max_boundary_error_mm);
    }
    let small = polygons(vec![rectangle([0., 0.], [1., 1.])]);
    let collapsed = small
        .offset(
            -0.6,
            OffsetJoin::Miter { limit: 2. },
            &policy,
            &mut budget(),
        )
        .unwrap();
    assert!(collapsed.polygons.regions.is_empty());
    assert_eq!(
        collapsed.vanished_input_components,
        vec![0],
        "collapse must remain visible"
    );
}

#[test]
fn touching_rectangles_do_not_invent_material_or_lose_components() {
    let policy = AccuracyPolicy::default();
    let a = polygons(vec![rectangle([0., 0.], [2., 2.])]);
    let adjacent = polygons(vec![rectangle([2., 0.], [4., 2.])]);
    let edge_union = a
        .boolean(&adjacent, BooleanOp::Union, &policy, &mut budget())
        .unwrap();
    assert_area(&edge_union.polygons, 8., 1e-9);
    assert_eq!(edge_union.polygons.regions.len(), 1);
    let touching = polygons(vec![rectangle([2., 2.], [4., 4.])]);
    let point_union = a
        .boolean(&touching, BooleanOp::Union, &policy, &mut budget())
        .unwrap();
    assert_area(&point_union.polygons, 8., 1e-9);
    assert_eq!(
        point_union.polygons.regions.len(),
        2,
        "point contact does not connect positive-area interiors"
    );
    assert!(!has_material(&point_union.polygons, [1., 3.]));
    assert!(!has_material(&point_union.polygons, [3., 1.]));
    let common = a
        .boolean(&touching, BooleanOp::Intersection, &policy, &mut budget())
        .unwrap();
    assert!(common.polygons.regions.is_empty());
}

#[test]
fn resolved_two_tick_sliver_survives_boolean_intersection() {
    let policy = AccuracyPolicy::default();
    // A 2-tick x 200,000-tick strip has exactly 800,000 double-area ticks.
    let a = polygons(vec![rectangle_ticks([0, 0], [200_000, 200_000])]);
    let b = polygons(vec![rectangle_ticks([199_998, 0], [400_000, 200_000])]);
    let result = a
        .boolean(&b, BooleanOp::Intersection, &policy, &mut budget())
        .unwrap();
    assert_eq!(result.polygons.regions.len(), 1);
    assert_eq!(signed_area2(&result.polygons.regions[0].outer), 800_000);
    assert_area(&result.polygons, 4e-5, 1e-14);
}

#[test]
fn range_overflow_and_cancellation_refuse_without_coarsening() {
    let policy = AccuracyPolicy::default();
    let limit = policy.max_coordinate_ticks;
    let invalid = PolygonSet::from_rings(
        vec![rectangle_ticks([limit - 10, 0], [limit + 1, 10])],
        &policy,
        &mut budget(),
    )
    .unwrap_err();
    assert_eq!(invalid.code, "coordinate_range");
    let near_limit = polygons(vec![rectangle_ticks([limit - 100, 0], [limit - 1, 100])]);
    let expansion = near_limit
        .offset(
            0.01,
            OffsetJoin::Miter { limit: 2. },
            &policy,
            &mut budget(),
        )
        .unwrap_err();
    assert_eq!(expansion.code, "coordinate_range");
    let ordinary = polygons(vec![rectangle([0., 0.], [2., 2.])]);
    let mut cancelled = budget();
    cancelled.cancel();
    let stopped = ordinary
        .offset(
            0.1,
            OffsetJoin::Miter { limit: 2. },
            &policy,
            &mut cancelled,
        )
        .unwrap_err();
    assert_eq!(stopped.code, "cancelled");
}

#[test]
fn inscribed_chords_are_nested_even_when_every_vertex_is_on_the_other_boundary() {
    let ring = |xy: &[(i64, i64)]| Ring {
        points: xy.iter().map(|&(x, y)| Point { x, y }).collect(),
    };
    // Both rings are CCW. Every triangle vertex is an existing hexagon vertex,
    // but each chord interior lies strictly inside the hexagon. Treating this
    // as two independent material components would double-count their overlap.
    let outer = ring(&[(0, 0), (4, 0), (6, 3), (4, 6), (0, 6), (-2, 3)]);
    let inner = ring(&[(0, 0), (6, 3), (0, 6)]);
    for rings in [
        vec![outer.clone(), inner.clone()],
        vec![inner.clone(), outer.clone()],
    ] {
        assert_eq!(
            PolygonSet::from_rings(rings, &AccuracyPolicy::default(), &mut budget())
                .unwrap_err()
                .code,
            "contour_orientation"
        );
    }
    // An explicitly clockwise hole still touches its outer boundary, which
    // the strict source contract refuses. It must not become an isolated root.
    let mut hole = inner;
    hole.points.reverse();
    assert_eq!(
        PolygonSet::from_rings(vec![outer, hole], &AccuracyPolicy::default(), &mut budget())
            .unwrap_err()
            .code,
        "touching_contours"
    );
}

#[test]
fn shared_vertices_do_not_hide_overlapping_component_interiors() {
    let ring = |xy: &[(i64, i64)]| Ring {
        points: xy.iter().map(|&(x, y)| Point { x, y }).collect(),
    };
    // Both rings have positive orientation. Their only boundary contacts are
    // vertices (0,0) and (4,0); neither box contains the other. Nevertheless,
    // one boundary arc is inside and the other outside its counterpart.
    let a = ring(&[(0, 0), (2, -2), (4, 0), (2, 2)]);
    let b = ring(&[(0, 0), (2, -1), (4, 0), (2, 3)]);
    for rings in [vec![a.clone(), b.clone()], vec![b, a]] {
        assert_eq!(
            PolygonSet::from_rings(rings, &AccuracyPolicy::default(), &mut budget())
                .unwrap_err()
                .code,
            "touching_contours"
        );
    }
    // A genuine exterior corner tangency still gives two independent regions.
    let a = ring(&[(0, 0), (2, 0), (2, 2), (0, 2)]);
    let b = ring(&[(2, 2), (4, 2), (4, 4), (2, 4)]);
    let result =
        PolygonSet::from_rings(vec![a, b], &AccuracyPolicy::default(), &mut budget()).unwrap();
    assert_eq!(result.regions.len(), 2);
    assert!(result.regions.iter().all(|r| r.holes.is_empty()));
}
