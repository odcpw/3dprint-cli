//! Native FS04 geometry checks. Analytic meshes are software fixtures, not prints.
use std::{fs, path::PathBuf};
use threedp_rs::{evidence, manufacturing::*, planar::*};

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fs04-sections-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn stl(&self, name: &str, triangles: &[[[f64; 3]; 3]]) -> ManufacturingObject {
        let mut text = "solid analytic\n".to_string();
        for t in triangles {
            text.push_str("facet normal 0 0 0\nouter loop\n");
            for v in t {
                text.push_str(&format!("vertex {} {} {}\n", v[0], v[1], v[2]));
            }
            text.push_str("endloop\nendfacet\n");
        }
        text.push_str("endsolid analytic\n");
        let path = self.0.join(format!("{name}.stl"));
        fs::write(&path, text).unwrap();
        object(evidence::artifact(&path).unwrap())
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn resources() -> ResourceBudget {
    ResourceBudget {
        memory_bytes: 512 * 1024 * 1024,
        max_input_bytes: 64 * 1024 * 1024,
        wall_time_seconds: 60,
        max_candidates: 1,
    }
}
fn budget() -> WorkBudget {
    WorkBudget::new(&resources()).unwrap()
}
fn object(artifact: evidence::Artifact) -> ManufacturingObject {
    ManufacturingObject {
        id: "model".into(),
        instance_id: "model-1".into(),
        role: ObjectRole::FinishedModel,
        geometry: Geometry {
            artifact,
            units: "mm".into(),
            source_to_part: IDENTITY,
            part_to_plate: IDENTITY,
        },
        material_id: "pla".into(),
        pin_contacts: vec![],
    }
}
fn cube(lo: [f64; 3], hi: [f64; 3]) -> Vec<[[f64; 3]; 3]> {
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
fn one_plane(z: f64, p: &AccuracyPolicy) -> Vec<LayerSlab> {
    let q = Quantizer::new(p).unwrap();
    let t = q.tick(z).unwrap();
    vec![LayerSlab {
        index: 0,
        bottom: t - 1,
        section: t,
        top: t + 1,
        requested_bottom_mm: q.mm(t - 1),
        requested_top_mm: q.mm(t + 1),
        final_sliver: false,
        source_top_mm: None,
        top_quantization_delta_mm: 0.,
    }]
}
fn at(obj: &ManufacturingObject, z: f64) -> LayerSection {
    let p = AccuracyPolicy::default();
    let mut b = budget();
    let m = load_object(obj, &[], &p, &mut b).unwrap();
    section_mesh(&m, &one_plane(z, &p), &p, &mut b)
        .unwrap()
        .remove(0)
}
fn square(x: f64, y: f64, w: f64, p: &AccuracyPolicy, b: &mut WorkBudget) -> PolygonSet {
    let q = Quantizer::new(p).unwrap();
    PolygonSet::from_rings(
        vec![Ring {
            points: [[x, y], [x + w, y], [x + w, y + w], [x, y + w]]
                .map(|v| q.point(v).unwrap())
                .to_vec(),
        }],
        p,
        b,
    )
    .unwrap()
}

#[test]
fn box_area_half_open_caps_transform_and_attribution() {
    let f = Files::new();
    let mut obj = f.stl("box", &cube([0., 0., 0.], [10., 5., 2.]));
    obj.geometry.source_to_part[0][0] = 2.;
    obj.geometry.part_to_plate[0][3] = 3.;
    let p = AccuracyPolicy::default();
    let mut b = budget();
    let feature = Feature {
        id: "front".into(),
        object_id: "model".into(),
        description: "front faces".into(),
        lineage: vec![],
        mapping: FeatureMapping::Direct {
            geometry: obj.geometry.clone(),
            selector: Selector::Faces {
                indices: vec![4, 5],
            },
        },
    };
    let mesh = load_object(&obj, &[feature], &p, &mut b).unwrap();
    assert_eq!(mesh.bounds_mm, [[3., 0., 0.], [23., 5., 2.]]);
    let middle = section_mesh(&mesh, &one_plane(1., &p), &p, &mut b).unwrap();
    assert!((middle[0].polygons.area_mm2(&p).unwrap() - 100.).abs() < 1e-8);
    assert_eq!(middle[0].polygons.regions.len(), 1);
    assert_eq!(middle[0].polygons.regions[0].outer.points.len(), 4);
    assert!(middle[0].segments.iter().any(|e| {
        e.features
            .iter()
            .any(|f| f.feature_id == "front" && f.relation == "exact_source_face")
    }));
    assert_eq!(
        middle[0].object.geometry.artifact.sha256,
        obj.geometry.artifact.sha256
    );
    assert!(
        (section_mesh(&mesh, &one_plane(0., &p), &p, &mut b).unwrap()[0]
            .polygons
            .area_mm2(&p)
            .unwrap()
            - 100.)
            .abs()
            < 1e-8
    );
    assert!(
        section_mesh(&mesh, &one_plane(2., &p), &p, &mut b).unwrap()[0]
            .polygons
            .regions
            .is_empty()
    );
}

#[test]
fn nested_cavity_orientation_and_containment() {
    let f = Files::new();
    let mut triangles = cube([0., 0., 0.], [10., 10., 4.]);
    let mut cavity = cube([3., 3., 1.], [7., 7., 3.]);
    for t in &mut cavity {
        t.swap(1, 2);
    }
    triangles.extend(cavity);
    let section = at(&f.stl("cavity", &triangles), 2.);
    let p = AccuracyPolicy::default();
    let q = Quantizer::new(&p).unwrap();
    assert_eq!(section.polygons.regions.len(), 1);
    assert_eq!(section.polygons.regions[0].holes.len(), 1);
    assert!((section.polygons.area_mm2(&p).unwrap() - 84.).abs() < 1e-8);
    assert!(!section.polygons.contains_point(q.point([5., 5.]).unwrap()));
    assert!(section.polygons.contains_point(q.point([1., 1.]).unwrap()));
    // Reversing the entire outer skin must not be repaired into positive volume.
    let mut reversed = cube([0., 0., 0.], [1., 1., 1.]);
    for t in &mut reversed {
        t.swap(1, 2);
    }
    let obj = f.stl("inside-out", &reversed);
    let mut b = budget();
    let m = load_object(&obj, &[], &p, &mut b).unwrap();
    assert_eq!(
        section_mesh(&m, &one_plane(0.5, &p), &p, &mut b)
            .unwrap_err()
            .code,
        "contour_orientation"
    );
}

#[test]
fn cylinder_area_and_boundary_deviation_are_analytic() {
    let f = Files::new();
    let n = 96;
    let radius = 8.;
    let mut tris = Vec::new();
    for i in 0..n {
        let a = i as f64 * std::f64::consts::TAU / n as f64;
        let c = (i + 1) as f64 * std::f64::consts::TAU / n as f64;
        let p = [radius * a.cos(), radius * a.sin(), 0.];
        let q = [radius * c.cos(), radius * c.sin(), 0.];
        let (pt, qt) = ([p[0], p[1], 2.], [q[0], q[1], 2.]);
        tris.extend([
            [p, q, qt],
            [p, qt, pt],
            [[0., 0., 0.], q, p],
            [[0., 0., 2.], pt, qt],
        ]);
    }
    // Close periodic endpoints exactly, as a triangulated source must do.
    for t in &mut tris {
        for v in t {
            if v[1].abs() < 1e-12 {
                v[1] = 0.;
            }
        }
    }
    let section = at(&f.stl("cylinder", &tris), 0.73);
    let p = AccuracyPolicy::default();
    let expected = n as f64 * radius * radius * (std::f64::consts::TAU / n as f64).sin() / 2.;
    assert!((section.polygons.area_mm2(&p).unwrap() - expected).abs() < 0.002);
    let q = Quantizer::new(&p).unwrap();
    let points = &section.polygons.regions[0].outer.points;
    let bound = radius * (1. - (std::f64::consts::PI / n as f64).cos()) + 2. * p.quantum_mm;
    for (a, b) in points.iter().zip(points.iter().cycle().skip(1)) {
        let midpoint = [q.mm(a.x + b.x) / 2., q.mm(a.y + b.y) / 2.];
        assert!((radius - midpoint[0].hypot(midpoint[1])).abs() <= bound);
    }
}

#[test]
fn permutation_cyclic_winding_and_equivalent_tessellation_keep_geometry() {
    let f = Files::new();
    let base = cube([0., 0., 0.], [3., 4., 2.]);
    let expected = at(&f.stl("original", &base), 0.71).polygons;
    let mut permutation = base.clone();
    permutation.reverse();
    for t in &mut permutation {
        t.rotate_left(1);
    }
    assert_eq!(
        at(&f.stl("permuted", &permutation), 0.71).polygons,
        expected
    );
    let mut divided = Vec::new();
    for t in base {
        let centre = std::array::from_fn(|i| (t[0][i] + t[1][i] + t[2][i]) / 3.);
        divided.extend([
            [t[0], t[1], centre],
            [t[1], t[2], centre],
            [t[2], t[0], centre],
        ]);
    }
    assert_eq!(
        at(&f.stl("retessellated", &divided), 0.71).polygons,
        expected
    );
}

#[test]
fn duplicate_open_reversed_degenerate_and_intersecting_sources_are_located() {
    let f = Files::new();
    let original = cube([0., 0., 0.], [2., 2., 2.]);
    let p = AccuracyPolicy::default();
    let mut cases = Vec::new();
    let mut t = original.clone();
    t.push(t[0]);
    cases.push(("duplicate_face", t));
    let mut t = original.clone();
    t.pop();
    cases.push(("boundary_edge", t));
    let mut t = original.clone();
    t[0].swap(1, 2);
    cases.push(("inconsistent_orientation", t));
    let mut t = original.clone();
    t[0][1] = t[0][0];
    cases.push(("degenerate_triangle", t));
    let mut t = original;
    t.extend(cube([1., 1., 1.], [3., 3., 3.]));
    cases.push(("self_intersection", t));
    for (expected, triangles) in cases {
        let obj = f.stl(expected, &triangles);
        let err = load_object(&obj, &[], &p, &mut budget()).unwrap_err();
        assert_eq!(err.code, expected, "{err:?}");
        assert!(!err.faces.is_empty());
        assert_eq!(err.object_id.as_deref(), Some("model"));
    }
}

#[test]
fn fixed_slabs_keep_positive_slivers_and_record_binary_stl_top_quantization() {
    let p = AccuracyPolicy::default();
    let mut b = budget();
    let req = FixedSlabs {
        origin_z_mm: 0.,
        height_mm: 0.2,
        count: 54,
    };
    let top = f64::from(10.8_f32);
    for count in [54, 55] {
        let slabs = fixed_slabs(
            &FixedSlabs {
                count,
                ..req.clone()
            },
            top,
            &p,
            &mut b,
        )
        .unwrap();
        assert_eq!(slabs.len(), 54);
        let last = slabs.last().unwrap();
        assert_eq!(last.top, 1_080_000);
        assert_eq!(last.source_top_mm, Some(top));
        assert!(last.top_quantization_delta_mm < 0.);
        assert!(last.top_quantization_delta_mm.abs() < p.quantum_mm / 2.);
        assert!(!last.final_sliver);
        assert_eq!(
            slabs.iter().map(|s| s.top - s.bottom).sum::<i64>(),
            last.top
        );
    }
    let slabs = fixed_slabs(
        &FixedSlabs {
            count: 6,
            ..req.clone()
        },
        1.07,
        &p,
        &mut b,
    )
    .unwrap();
    assert_eq!(slabs.len(), 6);
    assert!(slabs[5].final_sliver);
    assert_eq!(slabs[5].top - slabs[5].bottom, 7000);
    assert_eq!(
        fixed_slabs(&req, 11., &p, &mut b).unwrap_err().code,
        "slab_extent"
    );
    assert_eq!(
        fixed_slabs(&req, 0.00001, &p, &mut b).unwrap_err().code,
        "unresolvable_slab"
    );
}

#[cfg(threedp_private_regressions)]
include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/planar-sections-regressions.rs"));

#[test]
fn polygon_boolean_offset_holes_touch_sliver_and_loss_diagnostics() {
    let p = AccuracyPolicy::default();
    let mut b = budget();
    let a = square(0., 0., 10., &p, &mut b);
    let inner = square(3., 3., 4., &p, &mut b);
    let ring = a
        .boolean(&inner, BooleanOp::Difference, &p, &mut b)
        .unwrap();
    assert_eq!(ring.output_holes, 1);
    assert!((ring.polygons.area_mm2(&p).unwrap() - 84.).abs() < 1e-8);
    let inset = ring
        .polygons
        .offset(-1., OffsetJoin::Miter { limit: 2. }, &p, &mut b)
        .unwrap();
    // Independently analytic: outer 8x8, enlarged hole 6x6.
    assert!((inset.polygons.area_mm2(&p).unwrap() - 28.).abs() < 1e-8);
    let corner = square(10., 10., 2., &p, &mut b);
    let union = a.boolean(&corner, BooleanOp::Union, &p, &mut b).unwrap();
    assert_eq!(union.output_components, 2);
    assert!((union.polygons.area_mm2(&p).unwrap() - 104.).abs() < 1e-8);
    let narrow = square(0., 0., 0.00003, &p, &mut b);
    assert!(narrow.area_mm2(&p).unwrap() > 0.);
    let vanished = narrow
        .offset(-0.00002, OffsetJoin::Square, &p, &mut b)
        .unwrap();
    assert!(vanished.polygons.regions.is_empty());
    assert_eq!(vanished.vanished_input_components, vec![0]);
}

#[test]
fn propagated_error_range_and_ties_even_fail_closed() {
    let p = AccuracyPolicy {
        quantum_mm: 0.5,
        max_coordinate_ticks: 100,
        max_boundary_error_mm: 1.,
    };
    let q = Quantizer::new(&p).unwrap();
    assert_eq!(
        [
            q.tick(0.25).unwrap(),
            q.tick(0.75).unwrap(),
            q.tick(-0.25).unwrap(),
            q.tick(-0.75).unwrap()
        ],
        [0, 2, 0, -2]
    );
    for n in [f64::NAN, f64::INFINITY, 51.] {
        assert!(q.tick(n).is_err());
    }
    let mut b = budget();
    let shape = square(45., 0., 4., &p, &mut b);
    assert_eq!(
        shape
            .offset(2., OffsetJoin::Miter { limit: 2. }, &p, &mut b)
            .unwrap_err()
            .code,
        "coordinate_range"
    );
    let strict = AccuracyPolicy {
        max_boundary_error_mm: 1e-5,
        ..AccuracyPolicy::default()
    };
    let a = square(0., 0., 1., &strict, &mut b);
    let c = square(0.5, 0., 1., &strict, &mut b);
    assert_eq!(
        a.boolean(&c, BooleanOp::Union, &strict, &mut b)
            .unwrap_err()
            .code,
        "numeric_uncertainty"
    );
    assert_eq!(
        a.offset(0.1, OffsetJoin::Square, &strict, &mut b)
            .unwrap_err()
            .code,
        "numeric_uncertainty"
    );
}

#[test]
fn changed_source_unknown_units_unresolved_mapping_and_cancellation_refuse() {
    let f = Files::new();
    let mut obj = f.stl("bound", &cube([0., 0., 0.], [1., 1., 1.]));
    let p = AccuracyPolicy::default();
    fs::write(&obj.geometry.artifact.path, b"changed").unwrap();
    assert_eq!(
        load_object(&obj, &[], &p, &mut budget()).unwrap_err().code,
        "source_changed"
    );
    obj = f.stl("units", &cube([0., 0., 0.], [1., 1., 1.]));
    obj.geometry.units = "inch".into();
    assert_eq!(
        load_object(&obj, &[], &p, &mut budget()).unwrap_err().code,
        "unit_mismatch"
    );
    obj.geometry.units = "mm".into();
    let feature = Feature {
        id: "protected".into(),
        object_id: "model".into(),
        description: "required feature".into(),
        lineage: vec![],
        mapping: FeatureMapping::UnresolvedRemesh {
            previous_geometry: obj.geometry.artifact.clone(),
            reason: "remeshed".into(),
        },
    };
    assert_eq!(
        load_object(&obj, &[feature], &p, &mut budget())
            .unwrap_err()
            .code,
        "unresolved_feature"
    );
    let mut cancelled = budget();
    cancelled.cancel();
    assert_eq!(
        load_object(&obj, &[], &p, &mut cancelled).unwrap_err().code,
        "cancelled"
    );
}

#[test]
fn bounded_degenerate_mutations_never_create_printable_regions() {
    let f = Files::new();
    let p = AccuracyPolicy::default();
    let mut seed = 73u64;
    for i in 0..64 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let mut t = cube([0., 0., 0.], [1., 1., 1.]);
        let face = (seed as usize) % t.len();
        t[face][(i + 1) % 3] = t[face][i % 3];
        let obj = f.stl(&format!("degenerate-{i}"), &t);
        let mut b = WorkBudget::with_work_limit(&resources(), 10_000).unwrap();
        let err = load_object(&obj, &[], &p, &mut b).unwrap_err();
        assert_eq!(err.code, "degenerate_triangle");
        assert!(err.faces.contains(&(face as u64)));
    }
}

#[test]
fn implementation_identity_is_the_crate_version_plus_the_compiled_polygon_backend() {
    // No source text of this crate is hashed: two builds of one crate version,
    // one dependency lock and one toolchain give the same section identity,
    // so retained sections and their hashes are comparable across builds.
    let identity = implementation_identity();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(
        identity
            .sources_sha256
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["crate", "vendor/clipper2-rust"]
    );
    assert_eq!(
        identity.sources_sha256["crate"],
        evidence::implementation_identity("planar")
    );
    assert_eq!(
        identity.cargo_manifest_sha256,
        evidence::digest(&root.join("Cargo.toml")).unwrap()
    );
    assert_eq!(
        identity.cargo_lock_sha256,
        evidence::digest(&root.join("Cargo.lock")).unwrap()
    );
    // The build script hashes the vendored backend's sorted relative paths and
    // source bytes, including newly added modules, manifest and preserved license.
    let backend = root.join("vendor/clipper2-rust");
    fn files(path: &std::path::Path, result: &mut Vec<PathBuf>) {
        if path.is_file() {
            result.push(path.to_path_buf());
            return;
        }
        for entry in std::fs::read_dir(path).unwrap() {
            files(&entry.unwrap().path(), result);
        }
    }
    let mut sources = Vec::new();
    files(&backend.join("src"), &mut sources);
    sources.extend([backend.join("Cargo.toml"), backend.join("LICENSE")]);
    sources.sort();
    let mut bytes = Vec::new();
    for path in sources {
        bytes.extend_from_slice(
            path.strip_prefix(&backend)
                .unwrap()
                .to_string_lossy()
                .as_bytes(),
        );
        bytes.push(0);
        bytes.extend_from_slice(&std::fs::read(path).unwrap());
        bytes.push(0);
    }
    assert_eq!(
        identity.sources_sha256["vendor/clipper2-rust"],
        evidence::digest_bytes(&bytes)
    );
}

#[test]
fn repeated_polygon_operations_accumulate_error_and_cannot_relabel_ticks() {
    let policy = AccuracyPolicy {
        max_boundary_error_mm: 0.00003,
        ..AccuracyPolicy::default()
    };
    let mut b = budget();
    let a = square(0., 0., 1., &policy, &mut b);
    let other = square(0.5, 0., 1., &policy, &mut b);
    let first = a
        .boolean(&other, BooleanOp::Union, &policy, &mut b)
        .unwrap();
    assert_eq!(
        first.polygons.boundary_error_bound_mm,
        first.boundary_error_bound_mm
    );
    assert_eq!(
        first
            .polygons
            .boolean(&other, BooleanOp::Difference, &policy, &mut b)
            .unwrap_err()
            .code,
        "numeric_uncertainty"
    );
    let changed = AccuracyPolicy {
        quantum_mm: 0.00002,
        ..policy
    };
    assert_eq!(a.area_mm2(&changed).unwrap_err().code, "numeric_policy");
}

#[test]
fn existing_frozen_request_sections_preserve_protected_opening_and_identity() {
    fn copy_tree(source: &std::path::Path, target: &std::path::Path) {
        fs::create_dir_all(target).unwrap();
        for item in fs::read_dir(source).unwrap() {
            let item = item.unwrap();
            let path = item.path();
            if path.is_dir() {
                copy_tree(&path, &target.join(item.file_name()));
            } else {
                fs::copy(&path, target.join(item.file_name())).unwrap();
            }
        }
    }
    let files = Files::new();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example");
    copy_tree(&source, &files.0);
    let request: PlanRequest =
        serde_json::from_slice(&fs::read(files.0.join("request.json")).unwrap()).unwrap();
    let frozen = threedp_rs::manufacturing::freeze(&files.0, request).unwrap();
    let policy = AccuracyPolicy::default();
    let sections = section_plan(&frozen, &policy, &mut budget()).unwrap();
    assert!(sections.layer_policy.is_none());
    assert!(sections.layer_status.starts_with("geometry_only"));
    assert_eq!(sections.request_sha256, frozen.request_sha256());
    assert_eq!(sections.candidate_sha256, frozen.candidate_sha256());
    assert_eq!(sections.slabs.len(), 10);
    assert_eq!(sections.objects.len(), 1);
    for layer in &sections.objects[0] {
        assert_eq!(layer.polygons.regions.len(), 1);
        assert_eq!(layer.polygons.regions[0].holes.len(), 1);
        assert!((layer.polygons.area_mm2(&policy).unwrap() - 84.).abs() < 1e-8);
        assert!(layer.inherited_features.iter().any(|f| f.id == "opening"));
        assert_eq!(layer.implementation, sections.implementation);
    }
}

#[test]
fn retained_plain_3mf_keeps_model_pin_roles_and_rejects_unknown_modifiers() {
    use std::io::{Read, Write};
    let original =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/fslicer/planar/fixtures/designed-pins.3mf");
    let artifact = evidence::artifact(&original).unwrap();
    let model = object(artifact.clone());
    let mut pin = object(artifact);
    pin.id = "designed_pins".into();
    pin.instance_id = "pin-1".into();
    pin.role = ObjectRole::SacrificialPin;
    let p = AccuracyPolicy::default();
    let mut b = budget();
    let m = load_object(&model, &[], &p, &mut b).unwrap();
    let s = load_object(&pin, &[], &p, &mut b).unwrap();
    assert_eq!(m.bounds_mm, [[100., 100., 0.], [116., 108., 8.04]]);
    assert_eq!(s.bounds_mm, [[112., 102., 0.], [114., 106., 5.8]]);
    let low = section_mesh(&s, &one_plane(5.7, &p), &p, &mut b).unwrap();
    assert_eq!(low[0].object.role, ObjectRole::SacrificialPin);
    assert!((low[0].polygons.area_mm2(&p).unwrap() - 8.).abs() < 1e-8);
    assert!(
        section_mesh(&s, &one_plane(6.2, &p), &p, &mut b).unwrap()[0]
            .polygons
            .regions
            .is_empty()
    );
    assert!(
        (section_mesh(&m, &one_plane(6.2, &p), &p, &mut b).unwrap()[0]
            .polygons
            .area_mm2(&p)
            .unwrap()
            - 128.)
            .abs()
            < 1e-8
    );
    let files = Files::new();
    let path = files.0.join("modifier.3mf");
    let mut old = zip::ZipArchive::new(fs::File::open(original).unwrap()).unwrap();
    let mut new = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    for i in 0..old.len() {
        let mut member = old.by_index(i).unwrap();
        let mut bytes = Vec::new();
        member.read_to_end(&mut bytes).unwrap();
        if member.name() == "3D/3dmodel.model" {
            bytes = String::from_utf8(bytes)
                .unwrap()
                .replace("<object ", "<object modifier=\"negative_volume\" ")
                .into_bytes();
        }
        new.start_file(member.name(), zip::write::SimpleFileOptions::default())
            .unwrap();
        new.write_all(&bytes).unwrap();
    }
    new.finish().unwrap();
    let unsupported = object(evidence::artifact(&path).unwrap());
    assert_eq!(
        load_object(&unsupported, &[], &p, &mut budget())
            .unwrap_err()
            .code,
        "unsupported_3mf"
    );
}

fn layer_references() -> ProfileLayerPolicy {
    ProfileLayerPolicy {
        first_height: LayerValueRef {
            profile: LayerProfile::Process,
            pointer: "/initial_layer_print_height".into(),
        },
        regular_height: LayerValueRef {
            profile: LayerProfile::Process,
            pointer: "/layer_height".into(),
        },
        minimum_height: LayerValueRef {
            profile: LayerProfile::Machine,
            pointer: "/min_layer_height/0".into(),
        },
        maximum_height: LayerValueRef {
            profile: LayerProfile::Machine,
            pointer: "/max_layer_height/0".into(),
        },
        snap_within_accuracy: true,
        thin_final_layer: ThinFinalLayer::MergePrevious,
    }
}
fn qidi_layer_policy(b: &mut WorkBudget) -> ResolvedLayerPolicy {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let machine = ProfileIdentity {
        id: "qidi-q2-0.4".into(),
        profile: evidence::artifact(&root.join("profiles/qidi-q2/machine-q2-0.4.json")).unwrap(),
    };
    let process = ProfileIdentity {
        id: "qidi-0.16-optimal".into(),
        profile: evidence::artifact(&root.join("profiles/qidi-q2/process-0.16-optimal.json"))
            .unwrap(),
    };
    assert_eq!(
        machine.profile.sha256,
        "ca0a7633d4c8a606e94f769751996d9c0e788ab4945124ba15a77bfec77f8f37"
    );
    assert_eq!(
        process.profile.sha256,
        "6eb86dbfe027b1bfbb78f2227ad308748ced6850fcf3fb6f1fd69ab67a5fe7db"
    );
    resolve_layer_policy(&machine, &process, &layer_references(), b).unwrap()
}

#[test]
fn profile_end_policy_snaps_records_remainders_and_refuses_forged_or_thin_layers() {
    let accuracy = AccuracyPolicy::default();
    let mut b = budget();
    let policy = qidi_layer_policy(&mut b);
    let request = FixedSlabs {
        origin_z_mm: 0.,
        height_mm: 0.16,
        count: 100,
    };
    for top in [5.00001, 5.00002, 4.99998] {
        let schedule = profiled_slabs(&request, top, &policy, &accuracy, &mut b).unwrap();
        assert_eq!(schedule.final_action, FinalLayerAction::SnappedToBoundary);
        assert_eq!(schedule.slabs.last().unwrap().top, 500_000);
        assert!((schedule.final_top_delta_mm - (5. - top)).abs() < 1e-12);
        assert_eq!(schedule.slabs.last().unwrap().source_top_mm, Some(top));
    }
    let meaningful = profiled_slabs(&request, 5.12, &policy, &accuracy, &mut b).unwrap();
    assert_eq!(meaningful.final_action, FinalLayerAction::RetainedRemainder);
    let last = meaningful.slabs.last().unwrap();
    assert_eq!(last.top - last.bottom, 12_000);
    assert!(last.final_sliver);
    let mut refuse_refs = policy.references.clone();
    refuse_refs.thin_final_layer = ThinFinalLayer::Refuse;
    let refuse =
        resolve_layer_policy(&policy.machine, &policy.process, &refuse_refs, &mut b).unwrap();
    assert_eq!(
        profiled_slabs(&request, 5.02, &refuse, &accuracy, &mut b)
            .unwrap_err()
            .code,
        "thin_final_layer"
    );
    assert_eq!(
        profiled_slabs(&request, 0.02, &policy, &accuracy, &mut b)
            .unwrap_err()
            .code,
        "thin_final_layer"
    );
    let mut forged = policy.clone();
    forged.first_height_mm = 0.24;
    assert_eq!(
        profiled_slabs(&request, 1., &forged, &accuracy, &mut b)
            .unwrap_err()
            .code,
        "layer_profile_changed"
    );
    let mut missing = policy.references.clone();
    missing.minimum_height.pointer = "/not_captured".into();
    assert_eq!(
        resolve_layer_policy(&policy.machine, &policy.process, &missing, &mut b)
            .unwrap_err()
            .code,
        "layer_profile"
    );
}

#[test]
fn exactly_collapsing_neck_and_slot_return_geometry_and_located_loss() {
    let p = AccuracyPolicy::default();
    let q = Quantizer::new(&p).unwrap();
    let mut b = budget();
    // Two 4x4 lobes joined by an exactly 2 mm-wide neck. A 1 mm inward
    // square/miter offset leaves two 2x2 lobes, not a zero-width wall bridge.
    let points = [
        [0., 0.],
        [4., 0.],
        [4., 1.],
        [6., 1.],
        [6., 0.],
        [10., 0.],
        [10., 4.],
        [6., 4.],
        [6., 3.],
        [4., 3.],
        [4., 4.],
        [0., 4.],
    ];
    let connected = PolygonSet::from_rings(
        vec![Ring {
            points: points.map(|v| q.point(v).unwrap()).to_vec(),
        }],
        &p,
        &mut b,
    )
    .unwrap();
    let eroded = connected
        .offset(-1., OffsetJoin::Miter { limit: 2. }, &p, &mut b)
        .unwrap();
    assert_eq!(eroded.output_components, 2);
    assert_eq!(eroded.split_input_components, vec![0]);
    assert!((eroded.polygons.area_mm2(&p).unwrap() - 8.).abs() < 1e-8);
    assert!(!eroded.polygons.contains_point(q.point([5., 2.]).unwrap()));
    // Outward offset of a 2 mm-wide rectangular slot exactly consumes its
    // empty domain. The changed topology must be visible to the wall consumer.
    let outer = square(0., 0., 10., &p, &mut b);
    let slot = PolygonSet::from_rings(
        vec![Ring {
            points: [[4., 2.], [6., 2.], [6., 8.], [4., 8.]]
                .map(|v| q.point(v).unwrap())
                .to_vec(),
        }],
        &p,
        &mut b,
    )
    .unwrap();
    let with_slot = outer
        .boolean(&slot, BooleanOp::Difference, &p, &mut b)
        .unwrap()
        .polygons;
    let expanded = with_slot
        .offset(1., OffsetJoin::Miter { limit: 2. }, &p, &mut b)
        .unwrap();
    assert_eq!(expanded.input_holes, 1);
    assert_eq!(expanded.output_holes, 0);
    assert_eq!(expanded.filled_input_holes, vec![(0, 0)]);
    assert!((expanded.polygons.area_mm2(&p).unwrap() - 144.).abs() < 1e-8);
}

#[test]
fn frozen_plan_resolves_actual_profile_layers_and_rejects_a_changed_profile() {
    fn copy_tree(source: &std::path::Path, target: &std::path::Path) {
        fs::create_dir_all(target).unwrap();
        for item in fs::read_dir(source).unwrap() {
            let item = item.unwrap();
            let path = item.path();
            if path.is_dir() {
                copy_tree(&path, &target.join(item.file_name()));
            } else {
                fs::copy(&path, target.join(item.file_name())).unwrap();
            }
        }
    }
    let files = Files::new();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example");
    copy_tree(&source, &files.0);
    let real = qidi_layer_policy(&mut budget());
    // Retain exact real profile bytes in this test workspace, so its changed-byte
    // adverse case cannot modify the repository's production profiles.
    let machine_path = files.0.join("machine-qidi.json");
    let process_path = files.0.join("process-qidi.json");
    fs::copy(&real.machine.profile.path, &machine_path).unwrap();
    fs::copy(&real.process.profile.path, &process_path).unwrap();
    let mut request: PlanRequest =
        serde_json::from_slice(&fs::read(files.0.join("request.json")).unwrap()).unwrap();
    request.machine = ProfileIdentity {
        id: real.machine.id,
        profile: evidence::artifact(&machine_path).unwrap(),
    };
    request.process = ProfileIdentity {
        id: real.process.id,
        profile: evidence::artifact(&process_path).unwrap(),
    };
    request.slabs.count = 20;
    request.layer_policy = Some(layer_references());
    let frozen = threedp_rs::manufacturing::freeze(&files.0, request).unwrap();
    let accuracy = AccuracyPolicy::default();
    let sections = section_plan(&frozen, &accuracy, &mut budget()).unwrap();
    assert!(sections.layer_status.starts_with("profile_resolved"));
    assert_eq!(sections.layer_policy.as_ref().unwrap().first_height_mm, 0.2);
    assert_eq!(sections.slabs[0].top - sections.slabs[0].bottom, 20_000);
    assert_eq!(sections.slabs[1].top - sections.slabs[1].bottom, 16_000);
    assert_eq!(
        sections.final_layer_action,
        Some(FinalLayerAction::MergedPrevious)
    );
    assert_eq!(sections.slabs.last().unwrap().top, 200_000);
    assert!(
        sections.objects[0]
            .iter()
            .all(|s| (s.polygons.area_mm2(&accuracy).unwrap() - 84.).abs() < 1e-8)
    );
    fs::write(process_path, b"{}").unwrap();
    assert_eq!(
        section_plan(&frozen, &accuracy, &mut budget())
            .unwrap_err()
            .code,
        "request_changed"
    );
}

#[test]
fn thin_remainder_cannot_merge_above_actual_profile_maximum() {
    let files = Files::new();
    let machine = files.0.join("machine.json");
    let process = files.0.join("process.json");
    fs::write(
        &machine,
        r#"{"min_layer_height":["0.08"],"max_layer_height":["0.28"]}"#,
    )
    .unwrap();
    fs::write(
        &process,
        r#"{"initial_layer_print_height":"0.20","layer_height":"0.26"}"#,
    )
    .unwrap();
    let machine = ProfileIdentity {
        id: "software-machine-fixture".into(),
        profile: evidence::artifact(&machine).unwrap(),
    };
    let process = ProfileIdentity {
        id: "software-process-fixture".into(),
        profile: evidence::artifact(&process).unwrap(),
    };
    let mut b = budget();
    let resolved = resolve_layer_policy(&machine, &process, &layer_references(), &mut b).unwrap();
    let request = FixedSlabs {
        origin_z_mm: 0.,
        height_mm: 0.26,
        count: 10,
    };
    let error = profiled_slabs(
        &request,
        0.50,
        &resolved,
        &AccuracyPolicy::default(),
        &mut b,
    )
    .unwrap_err();
    assert_eq!(error.code, "thin_final_layer");
    assert!(error.message.contains("maximum"));
}

#[test]
fn explicit_orientation_candidate_preserves_geometry_and_refuses_shell_ambiguity() {
    let f = Files::new();
    let p = AccuracyPolicy::default();
    let mut inward = cube([0., 0., 0.], [10., 10., 4.]);
    for t in &mut inward {
        t.swap(1, 2);
    }
    let source = f.stl("explicit-inward-source", &inward);
    let before = fs::read(&source.geometry.artifact.path).unwrap();
    let candidate = prepare_inward_convex_shell_candidate(&source, &p, &mut budget()).unwrap();
    assert_eq!(candidate.record.per_triangle_vertex_permutation, [0, 2, 1]);
    assert_eq!(candidate.record.maximum_vertex_displacement_mm, 0.);
    assert_eq!(candidate.record.triangle_count, 12);
    assert_ne!(
        candidate.record.output_sha256,
        source.geometry.artifact.sha256
    );
    verify_orientation_candidate(&candidate.record, &candidate.stl, &mut budget()).unwrap();
    let output = f.0.join("explicit-outward-candidate.stl");
    fs::write(&output, &candidate.stl).unwrap();
    let repaired = object(evidence::artifact(&output).unwrap());
    let loaded = load_object(&repaired, &[], &p, &mut budget()).unwrap();
    for (old, new) in inward.iter().zip(loaded.triangles()) {
        assert_eq!(new.map(|i| loaded.vertices()[i]), [old[0], old[2], old[1]]);
    }
    let sections = section_mesh(&loaded, &one_plane(2., &p), &p, &mut budget()).unwrap();
    assert!((sections[0].polygons.area_mm2(&p).unwrap() - 100.).abs() < 1e-10);
    assert_eq!(fs::read(&source.geometry.artifact.path).unwrap(), before);
    let original = load_object(&source, &[], &p, &mut budget()).unwrap();
    assert_eq!(
        section_mesh(&original, &one_plane(2., &p), &p, &mut budget())
            .unwrap_err()
            .code,
        "contour_orientation"
    );
    assert_eq!(
        prepare_inward_convex_shell_candidate(&repaired, &p, &mut budget())
            .unwrap_err()
            .code,
        "orientation_candidate_scope"
    );
    let mut changed = candidate.stl.clone();
    changed.push(b' ');
    let mut forged = candidate.record.clone();
    forged.output_sha256 = evidence::digest_bytes(&changed);
    forged.output_bytes = changed.len() as u64;
    assert_eq!(
        verify_orientation_candidate(&forged, &changed, &mut budget())
            .unwrap_err()
            .code,
        "orientation_candidate_changed"
    );
    let mut multiple = inward.clone();
    multiple.extend(cube([3., 3., 1.], [7., 7., 3.]));
    let nested = f.stl("nested-no-volume-flip", &multiple);
    assert_eq!(
        prepare_inward_convex_shell_candidate(&nested, &p, &mut budget())
            .unwrap_err()
            .code,
        "orientation_candidate_scope"
    );
}
