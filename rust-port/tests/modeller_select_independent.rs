//! Independent analytic FM02 selection fixtures. Opt-in scratch source: root copies/registers
//! only after the select module/API is integrated. No CLI, GPU, persistence or generated goldens.
//! The expected memberships and measurements below come from stated coordinates and elementary
//! triangle/rectangle geometry, not from another selector or topology helper.
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::AtomicBool},
};

use serde_json::json;
use threedp_rs::modeller::mesh::{Diagnostic, IDENTITY, Material, Mesh, ModelAsset, ModelObject};
use threedp_rs::modeller::select::{
    Connectivity, CornerRule, FaceSet, Frame, Query, SelectOptions, Selection, report, select,
    select_bound,
};
use threedp_rs::modeller::spatial::FaceRef;

fn f(object: usize, mesh: usize, face: usize) -> FaceRef {
    FaceRef { object, mesh, face }
}

fn mesh(
    id: &str,
    positions: Vec<[f64; 3]>,
    triangles: Vec<[u32; 3]>,
    materials: Vec<Option<u32>>,
) -> Mesh {
    assert_eq!(triangles.len(), materials.len());
    Mesh {
        id: id.into(),
        positions,
        triangles,
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
        face_materials: materials,
    }
}

fn asset(meshes: Vec<Mesh>, objects: Vec<ModelObject>, material_count: usize) -> ModelAsset {
    let materials = (0..material_count)
        .map(|i| Material {
            name: format!("material-{i}"),
            definition: json!({}),
        })
        .collect();
    // Provenance is deliberately nonidentity. It is descriptive and MUST NOT be applied
    // again to these already-canonical mesh positions or object transforms.
    let mut source_to_mm_z_up = IDENTITY;
    source_to_mm_z_up[1][1] = 333.0;
    let mut normalization = IDENTITY;
    normalization[0][0] = 77.0;
    ModelAsset {
        meshes,
        objects,
        materials,
        textures: vec![],
        source_to_mm_z_up,
        normalization,
        diagnostics: Vec::<Diagnostic>::new(),
    }
}

fn object(id: &str, mesh: usize, transform: [[f64; 4]; 4]) -> ModelObject {
    ModelObject {
        id: id.into(),
        name: id.into(),
        mesh,
        transform,
    }
}

/// Four triangles tile [0,2]×[0,1]. Adjacent triangles share indices and all face +Z.
/// Every face has area 1/2; the selected whole strip has six boundary edges, length 6.
fn strip_asset() -> ModelAsset {
    let strip = mesh(
        "strip",
        vec![
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [1., 1., 0.],
            [2., 0., 0.],
            [2., 1., 0.],
        ],
        vec![[0, 1, 2], [1, 3, 2], [1, 4, 3], [4, 5, 3]],
        vec![Some(0), Some(1), None, Some(0)],
    );
    let mut second = IDENTITY;
    second[0][0] = 2.0;
    second[1][1] = 3.0;
    second[0][3] = 10.0;
    second[1][3] = 20.0;
    asset(
        vec![strip],
        vec![
            object("origin", 0, IDENTITY),
            object("scaled-instance", 0, second),
        ],
        2,
    )
}

fn selected(asset: &ModelAsset, query: Query) -> Selection {
    select(asset, &query, &SelectOptions::default()).expect("small analytic selection")
}

fn faces(actual: &Selection, expected: &[FaceRef]) {
    assert_eq!(
        actual.set.faces(),
        expected,
        "selection must contain these exact source faces"
    );
    assert_eq!(actual.report.faces, expected.len() as u64);
    assert_eq!(
        actual.report.membership_sha256,
        actual.set.membership_sha256()
    );
    assert_eq!(actual.report.schema, "3dp/model-selection-result/1");
}

fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() <= 1e-9, "{actual} != {expected}");
}

#[test]
fn instanced_world_geometry_local_frame_and_reported_metrics() {
    let model = strip_asset();
    let all = selected(&model, Query::All);
    faces(
        &all,
        &[
            f(0, 0, 0),
            f(0, 0, 1),
            f(0, 0, 2),
            f(0, 0, 3),
            f(1, 0, 0),
            f(1, 0, 1),
            f(1, 0, 2),
            f(1, 0, 3),
        ],
    );
    // Unit rectangle area 2, perimeter 6; scaled copy area 12, perimeter 14.
    near(all.report.area_mm2, 14.0);
    assert_eq!(all.report.bounds_mm, Some([[0., 0., 0.], [14., 23., 0.]]));
    assert_eq!(all.report.objects, 2);
    assert_eq!(all.report.components, Some(2)); // instances never connect
    assert_eq!(all.report.boundary_edges, Some(12));
    near(all.report.boundary_length_mm.unwrap(), 20.0);
    assert_eq!(all.report.per_object.len(), 2);
    assert_eq!(
        (
            all.report.per_object[0].object,
            all.report.per_object[0].mesh,
            all.report.per_object[0].faces
        ),
        (0, 0, 4)
    );
    assert_eq!(
        (
            all.report.per_object[1].object,
            all.report.per_object[1].mesh,
            all.report.per_object[1].faces
        ),
        (1, 0, 4)
    );
    near(all.report.per_object[0].area_mm2, 2.0);
    near(all.report.per_object[1].area_mm2, 12.0);

    // Centroids of the first two local faces are (1/3,1/3) and (2/3,2/3).
    // The next two lie beyond local X=1; the scaled instance's first two lie
    // inside world X=[10,12.1], Y=[20,23]. No provenance matrix is reapplied.
    let local = selected(
        &model,
        Query::Bounds {
            frame: Frame::ObjectLocal { object: 1 },
            lo_mm: [0., 0., -1.],
            hi_mm: [1., 1., 1.],
            rule: CornerRule::Centroid,
        },
    );
    let world = selected(
        &model,
        Query::Bounds {
            frame: Frame::World,
            lo_mm: [9.9, 20.1, -1.],
            hi_mm: [12.1, 23.1, 1.],
            rule: CornerRule::Centroid,
        },
    );
    let expected = [f(1, 0, 0), f(1, 0, 1)];
    faces(&local, &expected);
    faces(&world, &expected);
    near(world.report.area_mm2, 6.0);
    assert_eq!(
        world.report.bounds_mm,
        Some([[10., 20., 0.], [12., 23., 0.]])
    );
    let right = selected(
        &model,
        Query::HalfSpace {
            frame: Frame::World,
            normal: [4., 0., 0.],
            offset_mm: 12.0,
            rule: CornerRule::Centroid,
        },
    );
    faces(&right, &[f(1, 0, 2), f(1, 0, 3)]);
}

#[test]
fn materials_boolean_sets_pages_and_sorted_exact_face_identity() {
    let model = strip_asset();
    let coloured = selected(
        &model,
        Query::Materials {
            materials: vec![1],
            unassigned: true,
        },
    );
    faces(&coloured, &[f(0, 0, 1), f(0, 0, 2), f(1, 0, 1), f(1, 0, 2)]);
    let one = Query::Materials {
        materials: vec![1],
        unassigned: false,
    };
    let second = Query::Objects { objects: vec![1] };
    let algebra = selected(
        &model,
        Query::Difference {
            base: Box::new(Query::Union {
                of: vec![second.clone(), one.clone()],
            }),
            minus: Box::new(Query::Intersection {
                of: vec![second, one],
            }),
        },
    );
    // (all instance-1 faces ∪ two material-1 faces) − instance-1/material-1.
    faces(&algebra, &[f(0, 0, 1), f(1, 0, 0), f(1, 0, 2), f(1, 0, 3)]);
    assert_eq!(algebra.set.page(0, 2), &[f(0, 0, 1), f(1, 0, 0)]);
    assert_eq!(algebra.set.page(2, 2), &[f(1, 0, 2), f(1, 0, 3)]);
    assert!(algebra.set.page(99, 3).is_empty());
    assert!(algebra.set.contains(f(1, 0, 2)));
    assert!(!algebra.set.contains(f(1, 0, 1)));

    let direct = FaceSet::from_faces(&model, [f(1, 0, 3), f(0, 0, 1), f(1, 0, 3)]).unwrap();
    assert_eq!(direct.faces(), &[f(0, 0, 1), f(1, 0, 3)]);
    assert_eq!(direct.union(&algebra.set).unwrap(), algebra.set);
    assert_eq!(direct.intersection(&algebra.set).unwrap(), direct);
}

#[test]
fn caller_bound_membership_and_direct_report_retain_exact_provenance() {
    let model = strip_asset();
    let pair = FaceSet::from_faces(&model, [f(0, 0, 1), f(0, 0, 0)]).unwrap();
    let mut bindings = BTreeMap::new();
    bindings.insert("visible patch".to_string(), pair.clone());
    let bound = Query::Bound {
        name: "visible patch".into(),
    };
    let selected = select_bound(&model, &bound, &bindings, &SelectOptions::default()).unwrap();
    faces(&selected, &[f(0, 0, 0), f(0, 0, 1)]);
    near(selected.report.area_mm2, 1.0);
    assert_eq!(
        selected.report.bounds_mm,
        Some([[0., 0., 0.], [1., 1., 0.]])
    );
    assert_eq!(selected.report.components, Some(1));
    assert_eq!(selected.report.boundary_edges, Some(4));
    near(selected.report.boundary_length_mm.unwrap(), 4.0);

    let direct = report(
        &model,
        &pair,
        &json!({"saved_view":"front", "polygon":"declared"}),
        &SelectOptions::default(),
    )
    .unwrap();
    assert_eq!(direct.membership_sha256, pair.membership_sha256());
    near(direct.area_mm2, 1.0);
    assert_eq!(direct.bounds_mm, Some([[0., 0., 0.], [1., 1., 0.]]));

    // Same bound name with different membership must change BOTH result and query provenance.
    bindings.insert(
        "visible patch".into(),
        FaceSet::from_faces(&model, [f(0, 0, 2)]).unwrap(),
    );
    let changed = select_bound(&model, &bound, &bindings, &SelectOptions::default()).unwrap();
    faces(&changed, &[f(0, 0, 2)]);
    assert_ne!(selected.report.query_sha256, changed.report.query_sha256);
    let missing = select(&model, &bound, &SelectOptions::default()).unwrap_err();
    assert_eq!(
        (missing.code.as_str(), missing.field.as_deref()),
        ("selection_invalid", Some("bound.name"))
    );

    // A bound set still names the old mesh after an object's mesh reference changes.
    let mut replaced = model.clone();
    replaced.meshes.push(replaced.meshes[0].clone());
    replaced.objects[0].mesh = 1;
    bindings.insert("visible patch".into(), pair);
    let stale = select_bound(&replaced, &bound, &bindings, &SelectOptions::default()).unwrap_err();
    assert_eq!(
        (stale.code.as_str(), stale.field.as_deref()),
        ("selection_invalid", Some("faces.mesh"))
    );
}

/// An unwelded STL-like square: triangles 0/1 share edge COORDINATES, not indices.
/// Face 2 is a nearby parallel petal only 0.1 mm away. Face 3 touches one vertex
/// of face 1 but has no common edge. A second instance is translated in world Z.
fn soup_asset() -> ModelAsset {
    let soup = mesh(
        "unwelded-petals",
        vec![
            [0., 0., 0.],
            [2., 0., 0.],
            [0., 2., 0.],
            [2., 0., 0.],
            [2., 2., 0.],
            [0., 2., 0.],
            [0.1, 0.1, 0.1],
            [2.1, 0.1, 0.1],
            [0.1, 2.1, 0.1],
            [2., 2., 0.],
            [3., 2., 0.],
            [2., 3., 0.],
        ],
        vec![[0, 1, 2], [3, 4, 5], [6, 7, 8], [9, 10, 11]],
        vec![None; 4],
    );
    let mut far = IDENTITY;
    far[2][3] = 40.0;
    asset(
        vec![soup],
        vec![object("near", 0, IDENTITY), object("instance", 0, far)],
        0,
    )
}

#[test]
fn indexed_soup_stays_isolated_but_exact_shared_edge_connects_only_two_faces() {
    let model = soup_asset();
    let seed = vec![f(0, 0, 0)];
    let indexed = selected(
        &model,
        Query::Components {
            seeds: seed.clone(),
            connectivity: Connectivity::Indexed,
        },
    );
    faces(&indexed, &[f(0, 0, 0)]);
    let exact = selected(
        &model,
        Query::Components {
            seeds: seed.clone(),
            connectivity: Connectivity::ExactPosition,
        },
    );
    faces(&exact, &[f(0, 0, 0), f(0, 0, 1)]);
    near(exact.report.area_mm2, 4.0); // two 2 mm² right triangles
    assert_eq!(exact.report.bounds_mm, Some([[0., 0., 0.], [2., 2., 0.]]));
    assert_eq!(exact.report.components, Some(1));
    assert_eq!(exact.report.boundary_edges, Some(4));
    near(exact.report.boundary_length_mm.unwrap(), 8.0);
    // Nearby petal, vertex-only contact and second mesh instance are absent.
    for absent in [f(0, 0, 2), f(0, 0, 3), f(1, 0, 0), f(1, 0, 1)] {
        assert!(!exact.set.contains(absent));
    }
    let grown = selected(
        &model,
        Query::Grow {
            seeds: seed,
            connectivity: Connectivity::ExactPosition,
            max_distance_mm: 100.0,
            max_normal_turn_degrees: None,
            exclude: None,
            within: None,
            require_single_component: true,
        },
    );
    faces(&grown, &[f(0, 0, 0), f(0, 0, 1)]);
    let err = select(
        &model,
        &Query::Grow {
            seeds: vec![f(0, 0, 0), f(0, 0, 2)],
            connectivity: Connectivity::ExactPosition,
            max_distance_mm: 100.0,
            max_normal_turn_degrees: None,
            exclude: None,
            within: None,
            require_single_component: true,
        },
        &SelectOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, "selection_ambiguous_seeds");
    assert_eq!(err.exit_code, 2);
}

fn hinged_asset() -> ModelAsset {
    // Face 0: +Z. Face 1: +Y. They share indexed edge AB, with a 90° fold.
    let hinge = mesh(
        "hinge",
        vec![[0., 0., 0.], [2., 0., 0.], [0., 2., 0.], [0., 0., 2.]],
        vec![[0, 1, 2], [1, 0, 3]],
        vec![None; 2],
    );
    asset(vec![hinge], vec![object("hinge", 0, IDENTITY)], 0)
}

fn grow_hinge(
    distance: f64,
    angle: Option<f64>,
    exclude: Option<Query>,
    within: Option<Query>,
) -> Query {
    Query::Grow {
        seeds: vec![f(0, 0, 0)],
        connectivity: Connectivity::Indexed,
        max_distance_mm: distance,
        max_normal_turn_degrees: angle,
        exclude: exclude.map(Box::new),
        within: within.map(Box::new),
        require_single_component: true,
    }
}

#[test]
fn growth_uses_seeded_mm_distance_normal_barrier_and_explicit_exclusion() {
    let model = hinged_asset();
    // Each centroid is sqrt(5)/3 mm from the shared edge midpoint; Dijkstra's
    // one crossing has exact cost 2*sqrt(5)/3 = 1.490711984... mm.
    let all = selected(&model, grow_hinge(1.6, None, None, None));
    faces(&all, &[f(0, 0, 0), f(0, 0, 1)]);
    assert_eq!(all.report.growth.len(), 1);
    near(all.report.growth[0].farthest_mm, 2.0 * 5.0_f64.sqrt() / 3.0);
    assert_eq!(all.report.growth[0].reached, 2);
    assert_eq!(all.report.growth[0].connectivity, Connectivity::Indexed);
    assert!(all.report.growth[0].method.contains("Dijkstra"));

    let short = selected(&model, grow_hinge(1.4, None, None, None));
    faces(&short, &[f(0, 0, 0)]);
    assert!(short.report.growth[0].blocked_distance_crossings > 0);
    let angle = selected(&model, grow_hinge(10.0, Some(45.0), None, None));
    faces(&angle, &[f(0, 0, 0)]);
    assert!(angle.report.growth[0].blocked_normal_crossings > 0);
    let denied = selected(
        &model,
        grow_hinge(
            10.0,
            None,
            Some(Query::Faces {
                faces: vec![f(0, 0, 1)],
            }),
            None,
        ),
    );
    faces(&denied, &[f(0, 0, 0)]);
    assert!(denied.report.growth[0].blocked_exclusion_crossings > 0);
    let confined = selected(
        &model,
        grow_hinge(
            10.0,
            None,
            None,
            Some(Query::Faces {
                faces: vec![f(0, 0, 0)],
            }),
        ),
    );
    faces(&confined, &[f(0, 0, 0)]);
    assert!(confined.report.growth[0].blocked_within_crossings > 0);
    let invalid = select(
        &model,
        &grow_hinge(
            10.0,
            None,
            Some(Query::Faces {
                faces: vec![f(0, 0, 0)],
            }),
            None,
        ),
        &SelectOptions::default(),
    )
    .unwrap_err();
    assert_eq!(invalid.code, "selection_invalid_seed");
}

#[test]
fn vertex_only_nonmanifold_and_reflected_normals_are_explicit_barriers() {
    // Three uses of AB are non-manifold; no pair may be selected through AB.
    let mesh = mesh(
        "three-on-one-edge",
        vec![
            [0., 0., 0.],
            [2., 0., 0.],
            [0., 2., 0.],
            [0., -2., 0.],
            [1., 0., 2.],
        ],
        vec![[0, 1, 2], [1, 0, 3], [0, 1, 4]],
        vec![None; 3],
    );
    let model = asset(vec![mesh], vec![object("one", 0, IDENTITY)], 0);
    for policy in [Connectivity::Indexed, Connectivity::ExactPosition] {
        let result = selected(
            &model,
            Query::Components {
                seeds: vec![f(0, 0, 0)],
                connectivity: policy,
            },
        );
        faces(&result, &[f(0, 0, 0)]);
        let grown = selected(
            &model,
            Query::Grow {
                seeds: vec![f(0, 0, 0)],
                connectivity: policy,
                max_distance_mm: 10.0,
                max_normal_turn_degrees: None,
                exclude: None,
                within: None,
                require_single_component: true,
            },
        );
        faces(&grown, &[f(0, 0, 0)]);
        assert!(grown.report.growth[0].blocked_nonmanifold_crossings > 0);
    }

    let mut strips = strip_asset();
    let mut mirror = IDENTITY;
    mirror[0][0] = -1.0;
    mirror[0][3] = 30.0;
    strips.objects.push(object("reflected", 0, mirror));
    // Every stored strip face has +Z winding. Reflection reverses the raw
    // transformed cross to -Z, but sign(det)=-1 preserves its source side +Z.
    let world_up = selected(
        &strips,
        Query::NormalCone {
            frame: Frame::World,
            direction: [0., 0., 1.],
            max_angle_degrees: 5.0,
        },
    );
    faces(
        &world_up,
        &[
            f(0, 0, 0),
            f(0, 0, 1),
            f(0, 0, 2),
            f(0, 0, 3),
            f(1, 0, 0),
            f(1, 0, 1),
            f(1, 0, 2),
            f(1, 0, 3),
            f(2, 0, 0),
            f(2, 0, 1),
            f(2, 0, 2),
            f(2, 0, 3),
        ],
    );
    let world_down = selected(
        &strips,
        Query::NormalCone {
            frame: Frame::World,
            direction: [0., 0., -1.],
            max_angle_degrees: 5.0,
        },
    );
    faces(&world_down, &[]);
    let local_up = selected(
        &strips,
        Query::NormalCone {
            frame: Frame::ObjectLocal { object: 2 },
            direction: [0., 0., 1.],
            max_angle_degrees: 5.0,
        },
    );
    faces(&local_up, &[f(2, 0, 0), f(2, 0, 1), f(2, 0, 2), f(2, 0, 3)]);
}

#[test]
fn replaced_mesh_and_budget_or_cancel_never_return_partial_membership() {
    let original = strip_asset();
    let old = f(0, 0, 0);
    let mut changed = original.clone();
    let mut replacement = changed.meshes[0].clone();
    replacement.id = "replacement-with-same-face-count".into();
    changed.meshes.push(replacement);
    changed.objects[0].mesh = 1;
    let stale = select(
        &changed,
        &Query::Faces { faces: vec![old] },
        &SelectOptions::default(),
    )
    .unwrap_err();
    assert_eq!(
        (stale.code.as_str(), stale.field.as_deref(), stale.exit_code),
        ("selection_invalid", Some("faces.mesh"), 2)
    );
    faces(
        &selected(
            &changed,
            Query::Faces {
                faces: vec![f(0, 1, 0)],
            },
        ),
        &[f(0, 1, 0)],
    );
    // API question for root: changing only mesh.id at the same mesh index cannot be
    // detected by FaceRef; revision hash binding must be enforced by the caller.

    let mut small = SelectOptions::default();
    small.limits.max_faces = 3; // actual placed faces: 8
    let e = select(&original, &Query::All, &small).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.field.as_deref(), e.exit_code),
        ("selection_budget_exceeded", Some("max_faces"), 2)
    );
    let mut steps = SelectOptions::default();
    steps.limits.max_work_steps = 1;
    let e = select(&original, &Query::All, &steps).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.field.as_deref()),
        ("selection_budget_exceeded", Some("max_work_steps"))
    );
    let mut cancelled = SelectOptions::default();
    cancelled.limits.cancellation = Some(Arc::new(AtomicBool::new(true)));
    let e = select(&original, &Query::All, &cancelled).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.field.as_deref(), e.exit_code),
        ("selection_cancelled", Some("cancellation"), 130)
    );

    // A budget exhausted ONLY while deriving optional topology metrics is reported
    // explicitly rather than turning a valid, complete face set into an empty one.
    let mut no_metrics = SelectOptions::default();
    no_metrics.limits.max_bytes = 0;
    let zero_budget = select(
        &original,
        &Query::Faces {
            faces: vec![f(0, 0, 0)],
        },
        &no_metrics,
    )
    .unwrap_err();
    assert_eq!(
        (zero_budget.code.as_str(), zero_budget.field.as_deref()),
        ("selection_budget_exceeded", Some("max_bytes"))
    );
    // Membership is now correctly charged before allocation. This separate limit
    // admits the one 24-byte face reference but not a 4-face adjacency graph.
    no_metrics.limits.max_bytes = 128;
    let one = select(
        &original,
        &Query::Faces {
            faces: vec![f(0, 0, 0)],
        },
        &no_metrics,
    )
    .unwrap();
    faces(&one, &[f(0, 0, 0)]);
    near(one.report.area_mm2, 0.5);
    assert!(one.report.metrics_unchecked.is_some());
    assert_eq!(one.report.components, None);
    assert_eq!(one.report.boundary_edges, None);
}
