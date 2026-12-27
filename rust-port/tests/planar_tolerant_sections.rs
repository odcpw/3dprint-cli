//! I5 tolerant geometry substrate: tolerant mesh admission, gap closing within
//! the 1.0 mm cap with located diagnostics, located refusal beyond it, counted
//! non-manifold edges, the Z parity lattice and ring continuity. Analytic
//! software solids only; expectations come from the shape definitions.
use std::fs;
use std::path::{Path, PathBuf};
use threedp_rs::evidence;
use threedp_rs::manufacturing::{
    Geometry, IDENTITY, ManufacturingObject, ObjectRole, ResourceBudget,
};
use threedp_rs::planar::*;

type Vertex = [f64; 3];
type Triangle = [Vertex; 3];

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs04-tolerant-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    /// Binary STL (f32 coordinates), through the production importer.
    fn object(&self, name: &str, triangles: &[Triangle]) -> ManufacturingObject {
        let path = self.0.join(format!("{name}.stl"));
        let mut bytes = vec![0_u8; 80];
        bytes.extend_from_slice(&(triangles.len() as u32).to_le_bytes());
        for t in triangles {
            bytes.extend_from_slice(&[0u8; 12]);
            for v in t {
                for value in v {
                    bytes.extend_from_slice(&(*value as f32).to_le_bytes());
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
        id: "tolerant-solid".into(),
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
fn budget() -> WorkBudget {
    WorkBudget::new(&ResourceBudget {
        memory_bytes: 256 * 1024 * 1024,
        wall_time_seconds: 60,
        max_candidates: 1,
        max_input_bytes: 16 * 1024 * 1024,
    })
    .unwrap()
}
fn slab(section: i64, index: u32) -> LayerSlab {
    let q = Quantizer::new(&AccuracyPolicy::default()).unwrap();
    LayerSlab {
        index,
        bottom: section - 1000,
        section,
        top: section + 1000,
        requested_bottom_mm: q.mm(section - 1000),
        requested_top_mm: q.mm(section + 1000),
        final_sliver: false,
        source_top_mm: None,
        top_quantization_delta_mm: 0.,
    }
}
fn slab_at(z: f64) -> LayerSlab {
    slab(
        Quantizer::new(&AccuracyPolicy::default())
            .unwrap()
            .tick(z)
            .unwrap(),
        0,
    )
}
fn area(polygons: &PolygonSet) -> f64 {
    polygons.area_mm2(&AccuracyPolicy::default()).unwrap()
}
fn quad(out: &mut Vec<Triangle>, [a, b, c, d]: [Vertex; 4]) {
    out.extend([[a, b, c], [a, c, d]]);
}

/// A 10 x 10 x 4 box whose four side walls are tessellated into 1 mm x 1 mm
/// quads (two triangles each), outward winding; caps are fans to the centre.
fn gridded_box() -> Vec<Triangle> {
    let corners = [[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
    let mut faces = vec![];
    for side in 0..4 {
        let (p, q) = (corners[side], corners[(side + 1) % 4]);
        for i in 0..10 {
            let (s, t) = (i as f64 / 10., (i + 1) as f64 / 10.);
            let a = [p[0] + (q[0] - p[0]) * s, p[1] + (q[1] - p[1]) * s];
            let b = [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t];
            for z in 0..4 {
                let (z0, z1) = (z as f64, z as f64 + 1.);
                quad(
                    &mut faces,
                    [
                        [a[0], a[1], z0],
                        [b[0], b[1], z0],
                        [b[0], b[1], z1],
                        [a[0], a[1], z1],
                    ],
                );
            }
        }
    }
    // Caps: fans from the centre over the 40 boundary vertices of each rim.
    let mut rim = vec![];
    for side in 0..4 {
        let (p, q) = (corners[side], corners[(side + 1) % 4]);
        for i in 0..10 {
            let s = i as f64 / 10.;
            rim.push([p[0] + (q[0] - p[0]) * s, p[1] + (q[1] - p[1]) * s]);
        }
    }
    for i in 0..rim.len() {
        let (a, b) = (rim[i], rim[(i + 1) % rim.len()]);
        faces.push([[5., 5., 0.], [b[0], b[1], 0.], [a[0], a[1], 0.]]);
        faces.push([[5., 5., 4.], [a[0], a[1], 4.], [b[0], b[1], 4.]]);
    }
    faces
}
/// Index of the triangle [a, b, c] of the y = 0 wall quad x in [x0, x0+1],
/// z in [z0, z0+1] (first triangle of that quad).
fn wall_triangle(x0: usize, z0: usize) -> usize {
    2 * (x0 * 4 + z0)
}

#[test]
fn one_deleted_triangle_is_closed_within_the_cap_and_reported_never_silently() {
    let w = Workspace::new();
    let mut faces = gridded_box();
    // Remove triangle [(3,0,1), (4,0,1), (4,0,2)] of quad x 3..4, z 1..2.
    let removed = faces.remove(wall_triangle(3, 1));
    assert_eq!(removed, [[3., 0., 1.], [4., 0., 1.], [4., 0., 2.]]);
    let obj = w.object("open", &faces);
    let p = AccuracyPolicy::default();
    // Strict admission refuses, counting every open edge.
    let strict = load_object(&obj, &[], &p, &mut budget()).unwrap_err();
    assert_eq!(strict.code, "boundary_edge");
    assert!(strict.message.contains("3 boundary edge(s)"), "{strict}");
    assert!(!strict.faces.is_empty());
    // Tolerant admission counts and locates, it does not refuse.
    let mut b = budget();
    let mesh = load_object_with(&obj, &[], &p, Admission::Tolerant, &mut b).unwrap();
    assert_eq!(mesh.admission.boundary_edges, 3);
    assert_eq!(mesh.admission.nonmanifold_edges, 0);
    assert!(!mesh.admission.is_closed_manifold());
    assert_eq!(mesh.admission.located.len(), 3);
    assert!(
        mesh.admission
            .located
            .iter()
            .all(|d| d.code == "boundary_edge" && d.faces.len() == 1)
    );
    // The plane z = 1.5 crosses the hole between (3.5, 0) and (4, 0): 0.5 mm.
    let slabs = [slab_at(1.5)];
    let report =
        section_mesh_with(&mesh, &slabs, &p, &SectionOptions::for_policy(&p), &mut b).unwrap();
    assert!((area(&report.layers[0].polygons) - 100.).abs() < 1e-9);
    assert_eq!(report.layers[0].polygons.regions.len(), 1);
    let gaps = report
        .repairs
        .iter()
        .filter(|r| r.kind == "gap_closed")
        .collect::<Vec<_>>();
    assert_eq!(gaps.len(), 1, "{:?}", report.repairs);
    let gap = gaps[0];
    assert!((gap.gap_mm - 0.5).abs() < 1e-9, "{gap:?}");
    assert_eq!(gap.band, Some(3));
    assert_eq!(gap.faces.len(), 2);
    assert_eq!(gap.object_id, "tolerant-solid");
    assert_eq!(gap.slab_index, 0);
    let q = Quantizer::new(&p).unwrap();
    let mut ends = gap.points.clone();
    ends.sort();
    assert_eq!(
        ends,
        vec![q.point([3.5, 0.]).unwrap(), q.point([4., 0.]).unwrap()]
    );
    // The strict contract refuses the same layer, located, with the gap.
    let refused = section_mesh(&mesh, &slabs, &p, &mut b).unwrap_err();
    assert_eq!(refused.code, "open_section");
    assert!(refused.message.contains("0.500000 mm"), "{refused}");
    assert!(!refused.faces.is_empty());
    // A plane that misses the hole needs no repair.
    let clean = section_mesh_with(
        &mesh,
        &[slab_at(2.5)],
        &p,
        &SectionOptions::for_policy(&p),
        &mut b,
    )
    .unwrap();
    assert!(clean.repairs.is_empty());
    assert!((area(&clean.layers[0].polygons) - 100.).abs() < 1e-9);
}

#[test]
fn a_gap_beyond_the_one_millimetre_cap_is_a_located_refusal_with_its_length() {
    let w = Workspace::new();
    let mut faces = gridded_box();
    // Remove both triangles of quads x 3..4 and 4..5 at z 1..2 (descending
    // indices so earlier removals do not shift later ones).
    let mut doomed = vec![
        wall_triangle(3, 1),
        wall_triangle(3, 1) + 1,
        wall_triangle(4, 1),
        wall_triangle(4, 1) + 1,
    ];
    doomed.sort_unstable_by(|a, b| b.cmp(a));
    for i in doomed {
        faces.remove(i);
    }
    let obj = w.object("wide-open", &faces);
    let p = AccuracyPolicy::default();
    let mut b = budget();
    let mesh = load_object_with(&obj, &[], &p, Admission::Tolerant, &mut b).unwrap();
    assert!(mesh.admission.boundary_edges >= 6);
    let refused = section_mesh_with(
        &mesh,
        &[slab_at(1.5)],
        &p,
        &SectionOptions::for_policy(&p),
        &mut b,
    )
    .unwrap_err();
    assert_eq!(refused.code, "open_section");
    assert!(refused.message.contains("2.000000 mm"), "{refused}");
    assert!(refused.message.contains("up to 1 mm"), "{refused}");
    assert_eq!(refused.object_id.as_deref(), Some("tolerant-solid"));
    assert!(!refused.faces.is_empty());
    // Raising the cap is an explicit, reported choice.
    let wide = SectionOptions {
        max_stitch_mm: 2.5,
        ..SectionOptions::for_policy(&p)
    };
    let report = section_mesh_with(&mesh, &[slab_at(1.5)], &p, &wide, &mut b).unwrap();
    assert!((area(&report.layers[0].polygons) - 100.).abs() < 1e-9);
    assert!(
        report
            .repairs
            .iter()
            .any(|r| r.kind == "gap_closed" && (r.gap_mm - 2.).abs() < 1e-9)
    );
}

fn cube(lo: Vertex, hi: Vertex) -> Vec<Triangle> {
    let v = [
        [lo[0], lo[1], lo[2]],
        [hi[0], lo[1], lo[2]],
        [hi[0], hi[1], lo[2]],
        [lo[0], hi[1], lo[2]],
        [lo[0], lo[1], hi[2]],
        [hi[0], lo[1], hi[2]],
        [hi[0], hi[1], hi[2]],
        [lo[0], hi[1], hi[2]],
    ];
    [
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
    ]
    .map(|f| f.map(|i| v[i]))
    .to_vec()
}

#[test]
fn a_genuinely_nonmanifold_edge_is_counted_reported_and_sectioned_by_the_fill_rule() {
    // Two unit cubes sharing only the vertical edge x = 1, y = 1.
    let w = Workspace::new();
    let mut faces = cube([0., 0., 0.], [1., 1., 1.]);
    faces.extend(cube([1., 1., 0.], [2., 2., 1.]));
    let obj = w.object("bowtie", &faces);
    let p = AccuracyPolicy::default();
    let strict = load_object(&obj, &[], &p, &mut budget()).unwrap_err();
    assert_eq!(strict.code, "nonmanifold_edge");
    assert!(
        strict.message.contains("1 non-manifold edge(s)"),
        "{strict}"
    );
    assert_eq!(strict.faces.len(), 4);
    let mut b = budget();
    let mesh = load_object_with(&obj, &[], &p, Admission::Tolerant, &mut b).unwrap();
    assert_eq!(mesh.admission.nonmanifold_edges, 1);
    assert_eq!(mesh.admission.boundary_edges, 0);
    assert_eq!(mesh.admission.nonmanifold_vertices, 2);
    let edge = mesh
        .admission
        .located
        .iter()
        .find(|d| d.code == "nonmanifold_edge")
        .unwrap();
    assert_eq!(edge.faces.len(), 4);
    // Mesh-edge chaining cannot continue through the four-face edge; exact
    // endpoint joins at (1, 1) and the fill rule give two touching squares.
    let report = section_mesh_with(
        &mesh,
        &[slab_at(0.5)],
        &p,
        &SectionOptions::for_policy(&p),
        &mut b,
    )
    .unwrap();
    let section = &report.layers[0].polygons;
    assert!((area(section) - 2.).abs() < 1e-9, "{section:?}");
    assert_eq!(section.regions.len(), 2);
    assert!(
        report
            .repairs
            .iter()
            .any(|r| r.kind == "exact_endpoint_join" && r.gap_mm == 0.)
    );
    let q = Quantizer::new(&p).unwrap();
    assert!(
        report
            .repairs
            .iter()
            .all(|r| r.points.is_empty() || r.points.contains(&q.point([1., 1.]).unwrap()))
    );
    let strict_section = section_mesh(&mesh, &[slab_at(0.5)], &p, &mut b).unwrap_err();
    assert_eq!(strict_section.code, "open_section");
}

/// Box whose side walls carry a vertex ring at z = 1.
fn box_with_mid_vertices() -> Vec<Triangle> {
    let mut faces = cube([0., 0., 0.], [4., 3., 2.]);
    // Split each side quad (triangles 4..12) at z = 1 into two quads.
    let mut sides = vec![];
    let corners = [[0., 0.], [4., 0.], [4., 3.], [0., 3.]];
    for i in 0..4 {
        let (a, b) = (corners[i], corners[(i + 1) % 4]);
        for (z0, z1) in [(0., 1.), (1., 2.)] {
            quad(
                &mut sides,
                [
                    [a[0], a[1], z0],
                    [b[0], b[1], z0],
                    [b[0], b[1], z1],
                    [a[0], a[1], z1],
                ],
            );
        }
    }
    faces.truncate(4);
    faces.extend(sides);
    faces
}

#[test]
fn plane_exactly_at_a_vertex_z_equals_planes_one_nanometre_away() {
    let w = Workspace::new();
    let obj = w.object("ringed-box", &box_with_mid_vertices());
    let p = AccuracyPolicy::default();
    let q = Quantizer::new(&p).unwrap();
    let mut b = budget();
    let mesh = load_object(&obj, &[], &p, &mut b).unwrap();
    // The lattice maps a request at the vertex level and 1e-6 mm above it to
    // the same odd plane (5 nm above the vertices) and 1e-6 mm below it to the
    // odd plane 5 nm below them; neither contains a vertex.
    let at = q.z_plane_lattice(1.).unwrap();
    assert_eq!(at, 2 * q.tick(1.).unwrap() + 1);
    assert_eq!(q.z_plane_lattice(1. + 1e-6).unwrap(), at);
    assert_eq!(q.z_plane_lattice(1. - 1e-6).unwrap(), at - 2);
    assert_ne!(
        at.rem_euclid(2),
        q.z_vertex_lattice(1.).unwrap().rem_euclid(2)
    );
    let mut sections = vec![];
    for z in [1., 1. + 1e-6, 1. - 1e-6, 0., 1e-6] {
        let lattice = q.z_plane_lattice(z).unwrap();
        let tick = Quantizer::section_tick_of_plane_lattice(lattice).unwrap();
        let s = section_mesh(&mesh, &[slab(tick, 0)], &p, &mut b)
            .unwrap()
            .remove(0);
        assert!((area(&s.polygons) - 12.).abs() < 1e-9, "z={z}");
        sections.push(s.polygons.regions);
    }
    for s in &sections[1..] {
        assert_eq!(s, &sections[0]);
    }
    // Above the top vertices nothing is sectioned (half-open rule).
    let top = section_mesh(&mesh, &[slab(q.tick(2.).unwrap(), 0)], &p, &mut b).unwrap();
    assert!(top[0].polygons.regions.is_empty());
}

#[test]
fn f32_vertex_a_fraction_of_a_nanometre_above_the_plane_no_longer_collides() {
    // Binary STL stores 4.28 as 4.2800002098..., 0.2 nm above the 4.28 mm
    // plane. Its two edges down to the base corners cross that plane within
    // 1e-7 mm of the vertex, on one 1e-5 mm tick: the pre-I5 sectioning
    // refused this as `quantization_collision` (the mic-cradle refusal at
    // Z 4.28, measurements/before-20260929.md §1). On the lattice the vertex
    // lies on the plane's even tick, below the odd plane.
    let w = Workspace::new();
    let mut faces = cube([0., 0., 0.], [2., 2., 8.56]);
    faces.retain(|t| !(t.iter().all(|v| v[1] == 0.)));
    let apex = [1., 0., 4.28];
    let corners = [[0., 0., 0.], [2., 0., 0.], [2., 0., 8.56], [0., 0., 8.56]];
    for i in 0..4 {
        faces.push([corners[i], corners[(i + 1) % 4], apex]);
    }
    let obj = w.object("f32-apex", &faces);
    assert_eq!(f64::from(4.28_f32), 4.28000020980835);
    let p = AccuracyPolicy::default();
    let mut b = budget();
    let mesh = load_object(&obj, &[], &p, &mut b).unwrap();
    let s = section_mesh(&mesh, &[slab_at(4.28)], &p, &mut b)
        .unwrap()
        .remove(0);
    assert!((area(&s.polygons) - 4.).abs() < 1e-9, "{:?}", s.polygons);
    assert_eq!(s.polygons.regions.len(), 1);
    // The apex crossing lies on the y = 0 edge and is canonicalized away as an
    // exactly collinear vertex: the section is the 2 x 2 square.
    let q = Quantizer::new(&p).unwrap();
    let mut outer = s.polygons.regions[0].outer.points.clone();
    outer.sort();
    let mut square = [[0., 0.], [2., 0.], [2., 2.], [0., 2.]].map(|v| q.point(v).unwrap());
    square.sort();
    assert_eq!(outer, square);
}

#[test]
fn ring_continuity_follows_the_connected_surface_band_between_planes() {
    // Solid 10 x 10 x 4 with an enclosed cavity 3..7 x 3..7 x 1..3.
    let w = Workspace::new();
    let mut faces = cube([0., 0., 0.], [10., 10., 4.]);
    let mut cavity = cube([3., 3., 1.], [7., 7., 3.]);
    for t in &mut cavity {
        t.swap(1, 2);
    }
    faces.extend(cavity);
    let obj = w.object("cavity", &faces);
    let p = AccuracyPolicy::default();
    let q = Quantizer::new(&p).unwrap();
    let mut b = budget();
    let mesh = load_object(&obj, &[], &p, &mut b).unwrap();
    let slabs = [0.5, 1.5, 2.5, 3.5]
        .iter()
        .enumerate()
        .map(|(i, &z)| {
            let section = q.tick(z).unwrap();
            LayerSlab {
                index: i as u32,
                bottom: q.tick(z - 0.5).unwrap(),
                section,
                top: q.tick(z + 0.5).unwrap(),
                requested_bottom_mm: z - 0.5,
                requested_top_mm: z + 0.5,
                final_sliver: false,
                source_top_mm: None,
                top_quantization_delta_mm: 0.,
            }
        })
        .collect::<Vec<_>>();
    let report =
        section_mesh_with(&mesh, &slabs, &p, &SectionOptions::for_policy(&p), &mut b).unwrap();
    let rings = report
        .layers
        .iter()
        .map(|l| l.polygons.rings().count())
        .collect::<Vec<_>>();
    assert_eq!(rings, vec![1, 2, 2, 1]);
    // Ring 0 is the outer boundary, ring 1 the cavity (region order).
    let links = report
        .continuity
        .iter()
        .map(|l| (l.slab_below, l.below, l.above))
        .collect::<Vec<_>>();
    assert_eq!(links, vec![(0, 0, 0), (1, 0, 0), (1, 1, 1), (2, 0, 0)]);
}
