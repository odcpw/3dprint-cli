//! FM09 independent analytic geometry for the measurement kernels.
//!
//! This unlinked scratch file targets the published provisional FM09 kernel
//! signatures. It has not been compiled or run; no measurement pass is claimed.
//! Oracle coordinates are fixed independently of the kernels, and a sampled
//! value never becomes a global minimum.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use threedp_rs::modeller::measure::basic::{
    DistanceOptions, DistanceTarget, LocalSectionOptions, PointRef, distance, local_section,
};
use threedp_rs::modeller::measure::stability::{StabilityOptions, SupportPlane, nominal_stability};
use threedp_rs::modeller::measure::thickness::{
    RayStatus, SampleHandle, ScreenMode, ThicknessOptions, ThicknessReport, screen_thickness,
};
use threedp_rs::modeller::measure::{MeasureLimits, Work};
use threedp_rs::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject, ModelResult};
use threedp_rs::modeller::select::{Connectivity, FaceSet};
use threedp_rs::modeller::spatial::{FaceRef, SpatialIndex, SpatialLimits};

const EPS: f64 = 1e-10;

fn near(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= EPS,
        "actual {actual:.12}, independently specified {expected:.12}"
    );
}

fn face(object: usize, mesh: usize, face: usize) -> FaceRef {
    FaceRef { object, mesh, face }
}

fn object(id: &str, mesh: usize, transform: [[f64; 4]; 4]) -> ModelObject {
    ModelObject {
        id: id.into(),
        name: id.into(),
        mesh,
        transform,
    }
}

fn mesh(id: &str, positions: Vec<[f64; 3]>, triangles: Vec<[u32; 3]>) -> Mesh {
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

fn asset(meshes: Vec<Mesh>, objects: Vec<ModelObject>) -> ModelAsset {
    // Import matrices record history only. All mesh coordinates below already
    // use canonical mm; a measure must apply each object placement exactly once.
    let mut source_to_mm_z_up = IDENTITY;
    source_to_mm_z_up[0][0] = 7.0;
    let mut normalization = IDENTITY;
    normalization[1][1] = 11.0;
    ModelAsset {
        meshes,
        objects,
        materials: vec![],
        textures: vec![],
        source_to_mm_z_up,
        normalization,
        diagnostics: vec![],
    }
}

/// Outward winding, with bottom faces 0–1, top 2–3, right +X 6–7,
/// and left -X 10–11. Coordinates and indices remain separate from every
/// measurement implementation and do not use a model importer or checker.
fn box_mesh(id: &str, lo: [f64; 3], hi: [f64; 3]) -> Mesh {
    let [x0, y0, z0] = lo;
    let [x1, y1, z1] = hi;
    mesh(
        id,
        vec![
            [x0, y0, z0],
            [x1, y0, z0],
            [x1, y1, z0],
            [x0, y1, z0],
            [x0, y0, z1],
            [x1, y0, z1],
            [x1, y1, z1],
            [x0, y1, z1],
        ],
        vec![
            [0, 2, 1],
            [0, 3, 2], // bottom -Z
            [4, 5, 6],
            [4, 6, 7], // top +Z
            [0, 1, 5],
            [0, 5, 4], // front -Y
            [1, 2, 6],
            [1, 6, 5], // right +X
            [2, 3, 7],
            [2, 7, 6], // back +Y
            [3, 0, 4],
            [3, 4, 7], // left -X
        ],
    )
}

/// A closed 0.8 mm slab, Y=[0,2], Z=[0,2]. Its two +X/-X sides
/// have constant separation 0.8 mm. No threshold is encoded here.
fn thin_slab() -> ModelAsset {
    asset(
        vec![box_mesh("slab", [0., 0., 0.], [0.8, 2., 2.])],
        vec![object("slab", 0, IDENTITY)],
    )
}

/// A closed wedge: left X=0 and right X=0.8+Z/2, 0<=Z<=2.
/// At the declared point P=(0,0.2,1), a +X ray travels 1.3 mm to the
/// opposite face. Its closest point on that oblique plane is Q=(1.04,0.2,0.48),
/// 1.1627553483... mm away. The whole wedge has an even smaller 0.8 mm
/// separation at Z=0. Thus neither local observation certifies a global min.
fn oblique_wedge() -> ModelAsset {
    let mut wedge = box_mesh("wedge", [0., 0., 0.], [0.8, 2., 2.]);
    wedge.positions[5][0] = 1.8;
    wedge.positions[6][0] = 1.8;
    asset(vec![wedge], vec![object("wedge", 0, IDENTITY)])
}

/// Two closed 1 mm slabs are separate object instances of one source mesh.
/// A's right face is X=1; B's left face is X=1.3. The 0.3 mm inter-object
/// clearance is not A's 1 mm wall thickness. Face handles include object ID.
fn separate_solids() -> ModelAsset {
    let mut shifted = IDENTITY;
    shifted[0][3] = 1.3;
    asset(
        vec![box_mesh("one-mm-solid", [0., 0., 0.], [1., 2., 2.])],
        vec![object("A", 0, IDENTITY), object("B", 0, shifted)],
    )
}

fn sheet_mesh(id: &str, x: f64) -> Mesh {
    mesh(
        id,
        vec![[x, 0., 0.], [x, 2., 0.], [x, 2., 2.], [x, 0., 2.]],
        vec![[0, 1, 2], [0, 2, 3]], // +X, but open
    )
}

/// A -X sheet at X=0, with coincident +X and -X sheets at X=2.
/// One ray has conflicting equal-distance first hits. All sheets are open; no one
/// hit can be promoted to a certified wall thickness or unique face binding.
fn tied_open_sheets() -> ModelAsset {
    let mut origin = sheet_mesh("origin", 0.);
    for triangle in &mut origin.triangles {
        triangle.swap(1, 2);
    }
    let mut reversed = sheet_mesh("reversed-target", 2.);
    for triangle in &mut reversed.triangles {
        triangle.swap(1, 2);
    }
    asset(
        vec![origin, sheet_mesh("target", 2.), reversed],
        vec![
            object("origin", 0, IDENTITY),
            object("target-a", 1, IDENTITY),
            object("target-b", 2, IDENTITY),
        ],
    )
}

/// One object with an outer 4 mm cube and an inward-wound 2 mm cavity shell.
/// They are disconnected mesh components but bound one hollow material region.
/// An X-directed hit between them is not proof of a separate physical part.
fn nested_cavity() -> ModelAsset {
    let mut outer = box_mesh("outer", [0., 0., 0.], [4., 4., 4.]);
    let mut inner = box_mesh("cavity", [1., 1., 1.], [3., 3., 3.]);
    for triangle in &mut inner.triangles {
        triangle.swap(1, 2);
        for index in triangle {
            *index += 8;
        }
    }
    outer.positions.extend(inner.positions);
    outer.triangles.extend(inner.triangles);
    outer.face_materials.extend(inner.face_materials);
    asset(vec![outer], vec![object("hollow", 0, IDENTITY)])
}

/// A reversed closed shell and a missing-top open shell. Their signed/oriented
/// volume or unchecked topology must not become certified uniform-solid mass.
fn invalid_mass_shells() -> (ModelAsset, ModelAsset) {
    let mut reversed = box_mesh("reversed", [0., 0., 0.], [2., 3., 4.]);
    for triangle in &mut reversed.triangles {
        triangle.swap(1, 2);
    }
    let mut open = box_mesh("open-top", [0., 0., 0.], [2., 3., 4.]);
    open.triangles.drain(2..4);
    open.face_materials.drain(2..4);
    (
        asset(vec![reversed], vec![object("reversed", 0, IDENTITY)]),
        asset(vec![open], vec![object("open", 0, IDENTITY)]),
    )
}

/// Local 2×3×4 box, placed by X scale 2 and translation (10,-5,0).
/// World extents [10,14]×[-5,-2]×[0,4], volume 48 mm³, uniform-solid
/// centroid (12,-3.5,2). A complete bottom contact rectangle has projected
/// COM margin 1.5 mm (the nearer Y edge). Density 0.002 g/mm³ would give
/// 0.096 g; that density must be an explicit future request input.
/// For Sol1's pending distance contract, top face 2 barycentric
/// (1/4,1/4,1/2) is world P=(13,-3.5,4). P to (13,-3.5,0) is 4 mm;
/// P to the vertical axis through (10,-5,0) is 3*sqrt(5)/2 mm;
/// P to Z=1 has signed distance +3 mm. The Z=2 world-plane section is a
/// 4×3 rectangle with perimeter 14 mm and eight triangle segments.
fn transformed_solid() -> ModelAsset {
    let transform = [
        [2., 0., 0., 10.],
        [0., 1., 0., -5.],
        [0., 0., 1., 0.],
        [0., 0., 0., 1.],
    ];
    asset(
        vec![box_mesh("local-box", [0., 0., 0.], [2., 3., 4.])],
        vec![object("world-box", 0, transform)],
    )
}

fn top_face_point() -> PointRef {
    PointRef::FaceBarycentric {
        face: face(0, 0, 2),
        barycentric: [0.25, 0.25, 0.5],
    }
}

#[test]
fn located_point_axis_and_oriented_plane_distances_are_world_mm() {
    let model = transformed_solid();
    let limits = MeasureLimits::default();
    let mut work = Work::new(&limits).unwrap();
    let point = distance(
        &model,
        &DistanceOptions {
            source: top_face_point(),
            target: DistanceTarget::Point {
                point: PointRef::World {
                    point_mm: [13., -3.5, 0.],
                },
            },
        },
        &mut work,
    )
    .unwrap();
    assert_eq!(point.frame, "world_mm");
    assert_eq!(point.source.world_mm, [13., -3.5, 4.]);
    assert_eq!(point.closest_on_target_mm, [13., -3.5, 0.]);
    near(point.distance_mm, 4.0);
    assert_eq!(point.signed_distance_mm, None);
    assert!(!point.numerically_unresolved);

    let axis = distance(
        &model,
        &DistanceOptions {
            source: top_face_point(),
            target: DistanceTarget::Axis {
                origin: PointRef::World {
                    point_mm: [10., -5., 0.],
                },
                direction: [0., 0., 2.],
            },
        },
        &mut work,
    )
    .unwrap();
    assert_eq!(axis.closest_on_target_mm, [10., -5., 4.]);
    near(axis.distance_mm, 3.0 * 5.0_f64.sqrt() / 2.0);
    assert_eq!(axis.signed_distance_mm, None);

    for (equation, signed) in [([0., 0., 2., -2.], 3.0), ([0., 0., -4., 4.], -3.0)] {
        let plane = distance(
            &model,
            &DistanceOptions {
                source: top_face_point(),
                target: DistanceTarget::Plane { equation },
            },
            &mut work,
        )
        .unwrap();
        near(plane.signed_distance_mm.unwrap(), signed);
        near(plane.distance_mm, 3.0);
        assert_eq!(plane.closest_on_target_mm, [13., -3.5, 1.]);
        assert!(!plane.numerically_unresolved);
    }
    let coincident = distance(
        &model,
        &DistanceOptions {
            source: PointRef::World {
                point_mm: [13., -3.5, 4.],
            },
            target: DistanceTarget::Point {
                point: PointRef::World {
                    point_mm: [13., -3.5, 4.],
                },
            },
        },
        &mut work,
    )
    .unwrap();
    near(coincident.distance_mm, 0.0);
    assert!(coincident.numerically_unresolved);
}

#[test]
fn invalid_barycentric_axis_plane_and_exhausted_distance_work_refuse() {
    let model = transformed_solid();
    let limits = MeasureLimits::default();
    let mut work = Work::new(&limits).unwrap();
    let invalid_source = PointRef::FaceBarycentric {
        face: face(0, 0, 2),
        barycentric: [0.2, 0.2, 0.2],
    };
    let error = distance(
        &model,
        &DistanceOptions {
            source: invalid_source,
            target: DistanceTarget::Point {
                point: top_face_point(),
            },
        },
        &mut work,
    )
    .unwrap_err();
    assert_eq!(error.code, "measure_invalid_input");
    assert_eq!(error.field.as_deref(), Some("barycentric"));

    for (target, field) in [
        (
            DistanceTarget::Axis {
                origin: PointRef::World { point_mm: [0.; 3] },
                direction: [0.; 3],
            },
            "direction",
        ),
        (DistanceTarget::Plane { equation: [0.; 4] }, "equation"),
    ] {
        let error = distance(
            &model,
            &DistanceOptions {
                source: top_face_point(),
                target,
            },
            &mut work,
        )
        .unwrap_err();
        assert_eq!(error.code, "measure_invalid_input");
        assert_eq!(error.field.as_deref(), Some(field));
    }

    let mut low = MeasureLimits::default();
    low.max_work_steps = 1;
    let mut work = Work::new(&low).unwrap();
    let error = distance(
        &model,
        &DistanceOptions {
            source: PointRef::World { point_mm: [0.; 3] },
            target: DistanceTarget::Point {
                point: PointRef::World {
                    point_mm: [1., 0., 0.],
                },
            },
        },
        &mut work,
    )
    .unwrap_err();
    assert_eq!(error.code, "measure_budget_exceeded");
    assert_eq!(error.field.as_deref(), Some("limits.max_work_steps"));

    let cancelled = Arc::new(AtomicBool::new(false));
    let mut limits = MeasureLimits::default();
    limits.cancellation = Some(cancelled.clone());
    let mut work = Work::new(&limits).unwrap();
    cancelled.store(true, Ordering::SeqCst);
    let error = distance(
        &model,
        &DistanceOptions {
            source: top_face_point(),
            target: DistanceTarget::Plane {
                equation: [0., 0., 1., -1.],
            },
        },
        &mut work,
    )
    .unwrap_err();
    assert_eq!(error.code, "measure_cancelled");
    assert_eq!(error.exit_code, 130);
}

#[test]
fn complete_local_z_section_has_eight_located_segments_and_perimeter_fourteen() {
    let model = transformed_solid();
    let index = SpatialIndex::build(&model, &SpatialLimits::default()).unwrap();
    let limits = MeasureLimits::default();
    let mut work = Work::new(&limits).unwrap();
    let options = LocalSectionOptions {
        plane: [0., 0., 2., -4.],
        center: PointRef::World {
            point_mm: [12., -3.5, 2.],
        },
        radius_mm: 3.0,
        section_options: Default::default(),
    };
    let report = local_section(&model, &index, &options, &mut work).unwrap();
    assert_eq!(report.frame, "world_mm");
    assert_eq!(report.center.world_mm, [12., -3.5, 2.]);
    assert_eq!(report.triangles_checked, 12);
    assert_eq!(report.full_plane_segments, 8);
    assert_eq!(report.segments.len(), 8);
    assert_eq!(report.outside_segments, 0);
    assert_eq!(report.unresolved_clips, 0);
    assert!(!report.local_coverage_uncertain);
    let mut faces: Vec<_> = report.segments.iter().map(|s| s.face.face).collect();
    faces.sort_unstable();
    assert_eq!(faces, (4usize..12).collect::<Vec<_>>());
    let perimeter: f64 = report.segments.iter().map(|s| s.length_mm).sum();
    near(perimeter, 14.0);
    for segment in &report.segments {
        assert!(!segment.clipped_to_radius);
        for endpoint in segment.endpoints_mm {
            near(endpoint[2], 2.0);
            assert!((10.0..=14.0).contains(&endpoint[0]));
            assert!((-5.0..=-2.0).contains(&endpoint[1]));
        }
    }
}

#[test]
fn tangent_local_disk_marks_unresolved_clip_instead_of_complete_coverage() {
    let model = transformed_solid();
    let index = SpatialIndex::build(&model, &SpatialLimits::default()).unwrap();
    let limits = MeasureLimits::default();
    let mut work = Work::new(&limits).unwrap();
    // The two horizontal rectangle sides lie 1.5 mm from the centre. A disk
    // of that radius touches them at one point and encloses no positive length.
    let report = local_section(
        &model,
        &index,
        &LocalSectionOptions {
            plane: [0., 0., 1., -2.],
            center: PointRef::World {
                point_mm: [12., -3.5, 2.],
            },
            radius_mm: 1.5,
            section_options: Default::default(),
        },
        &mut work,
    )
    .unwrap();
    assert_eq!(report.full_plane_segments, 8);
    assert!(report.unresolved_clips > 0);
    assert!(report.local_coverage_uncertain);
    assert!(
        report
            .segments
            .iter()
            .all(|segment| segment.length_mm > 0.0)
    );
}

#[test]
fn invalid_or_exhausted_local_section_never_returns_partial_segments() {
    let model = transformed_solid();
    let index = SpatialIndex::build(&model, &SpatialLimits::default()).unwrap();
    let limits = MeasureLimits::default();
    let mut work = Work::new(&limits).unwrap();
    let mut options = LocalSectionOptions {
        plane: [0., 0., 1., -2.],
        center: PointRef::World {
            point_mm: [12., -3.5, 2.],
        },
        radius_mm: 0.0,
        section_options: Default::default(),
    };
    let error = local_section(&model, &index, &options, &mut work).unwrap_err();
    assert_eq!(error.code, "measure_invalid_input");
    assert_eq!(error.field.as_deref(), Some("radius_mm"));
    options.radius_mm = 3.0;
    options.center = PointRef::World {
        point_mm: [12., -3.5, 2.1],
    };
    let error = local_section(&model, &index, &options, &mut work).unwrap_err();
    assert_eq!(error.code, "measure_invalid_input");
    assert_eq!(error.field.as_deref(), Some("center"));
    options.center = PointRef::World {
        point_mm: [12., -3.5, 2.],
    };

    let mut low = MeasureLimits::default();
    low.max_work_steps = 1;
    let mut work = Work::new(&low).unwrap();
    let error = local_section(&model, &index, &options, &mut work).unwrap_err();
    assert_eq!(error.code, "measure_budget_exceeded");
    assert_eq!(error.field.as_deref(), Some("limits.max_work_steps"));
}

fn stability_options() -> StabilityOptions {
    StabilityOptions {
        density_g_per_cm3: 2.0,
        support: SupportPlane {
            point_mm: [0., 0., 0.],
            up: [0., 0., 1.],
        },
        contact_tolerance_mm: 1e-8,
        required_margin_mm: Some(1.0),
        assume_rigid_union: false,
        check: Default::default(),
        intersections: Default::default(),
    }
}

#[test]
fn transformed_uniform_solid_has_exact_volume_com_mass_and_contact_margin() {
    let model = transformed_solid();
    let limits = MeasureLimits::default();
    let mut work = Work::new(&limits).unwrap();
    let report = nominal_stability(&model, &stability_options(), &mut work).unwrap();
    let value = serde_json::to_value(report).unwrap();
    assert_eq!(value["frame"], "world_mm");
    assert_eq!(value["status"], "nominally_stable");
    assert_eq!(value["certified_solid"], true);
    let nominal = &value["nominal"];
    near(nominal["volume_mm3"].as_f64().unwrap(), 48.0);
    near(nominal["mass_g"].as_f64().unwrap(), 0.096);
    let com = nominal["centre_of_mass_mm"].as_array().unwrap();
    for (actual, expected) in com.iter().zip([12.0, -3.5, 2.0]) {
        near(actual.as_f64().unwrap(), expected);
    }
    let contact = &value["contact"];
    assert_eq!(contact["hull_kind"], "polygon");
    near(contact["hull_area_mm2"].as_f64().unwrap(), 12.0);
    let balance = &value["balance"];
    let projected = balance["projected_com_mm"].as_array().unwrap();
    for (actual, expected) in projected.iter().zip([12.0, -3.5, 0.0]) {
        near(actual.as_f64().unwrap(), expected);
    }
    near(balance["margin_mm"].as_f64().unwrap(), 1.5);
    assert_eq!(balance["meets_required_margin"], true);
}

#[test]
fn reversed_and_open_shells_never_certify_uniform_solid_mass() {
    let (reversed, open) = invalid_mass_shells();
    for model in [&reversed, &open] {
        let limits = MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let report = nominal_stability(model, &stability_options(), &mut work).unwrap();
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(value["status"], "uncertified");
        assert_eq!(value["certified_solid"], false);
        assert!(
            value["nominal"].is_null(),
            "invalid shell has no certified mass"
        );
        assert!(
            value["balance"].is_null(),
            "invalid shell has no certified margin"
        );
        assert!(value["reasons_total"].as_u64().unwrap() > 0);
    }
}

fn explicit_screen(
    model: &ModelAsset,
    source: FaceRef,
    barycentric: [f64; 3],
    mode: ScreenMode,
    max_distance_mm: f64,
    limits: &MeasureLimits,
) -> ModelResult<ThicknessReport> {
    let index = SpatialIndex::build(model, &SpatialLimits::default())?;
    let selection = FaceSet::from_faces(model, [source])?;
    let options = ThicknessOptions {
        mode,
        max_distance_mm,
        agreement_tolerance_mm: 0.01,
        min_thickness_mm: None,
        min_clearance_mm: None,
        samples: Some(vec![SampleHandle {
            face: source,
            barycentric: Some(barycentric),
        }]),
        connectivity: Connectivity::ExactPosition,
        numeric_tolerance_mm: Some(1e-8),
        max_hits_per_ray: 16,
        max_section_checks: 2,
        max_component_queries: 4,
    };
    let mut work = Work::new(limits)?;
    screen_thickness(model, &index, &selection, &options, &mut work)
}

#[test]
fn closed_slab_reports_local_wall_with_actionable_opposite_face() {
    let model = thin_slab();
    // Left face 10 vertices [3,0,4] give P=(0,0.2,1).
    let result = explicit_screen(
        &model,
        face(0, 0, 10),
        [0.1, 0.4, 0.5],
        ScreenMode::Thickness,
        2.0,
        &MeasureLimits::default(),
    )
    .unwrap();
    assert_eq!(result.frame, "world_mm");
    assert_eq!(result.samples_requested, 1);
    assert_eq!(result.samples_measured, 1);
    assert!(!result.certified_global_minimum);
    let sample = &result.samples[0];
    assert_eq!(sample.face, face(0, 0, 10));
    for (actual, expected) in sample.point_mm.into_iter().zip([0., 0.2, 1.]) {
        near(actual, expected);
    }
    let wall = sample.thickness.as_ref().unwrap();
    assert!(matches!(&wall.status, RayStatus::SameWall));
    assert_eq!(wall.hit_face, Some(face(0, 0, 7)));
    near(wall.ray_mm.unwrap(), 0.8);
    near(wall.estimate_mm.unwrap(), 0.8);
    assert!(wall.consistent);
    near(
        result
            .thickness
            .as_ref()
            .unwrap()
            .sampled_min_consistent_mm
            .unwrap(),
        0.8,
    );
}

#[test]
fn oblique_wall_keeps_disagreeing_estimators_uncertain() {
    let model = oblique_wedge();
    let result = explicit_screen(
        &model,
        face(0, 0, 10),
        [0.1, 0.4, 0.5],
        ScreenMode::Thickness,
        3.0,
        &MeasureLimits::default(),
    )
    .unwrap();
    let wall = result.samples[0].thickness.as_ref().unwrap();
    assert_eq!(wall.hit_face, Some(face(0, 0, 7)));
    near(wall.ray_mm.unwrap(), 1.3);
    near(wall.nearest_on_hit_face_mm.unwrap(), 1.1627553482998907);
    assert!(!wall.consistent);
    assert_eq!(
        result.thickness.as_ref().unwrap().sampled_min_consistent_mm,
        None
    );
    assert!(!result.certified_global_minimum);
}

#[test]
fn inter_object_gap_is_clearance_and_not_wall_thickness() {
    let model = separate_solids();
    // Right face 6 vertices [1,2,6] give P=(1,1.25,0.6).
    let result = explicit_screen(
        &model,
        face(0, 0, 6),
        [0.375, 0.325, 0.3],
        ScreenMode::Both,
        2.0,
        &MeasureLimits::default(),
    )
    .unwrap();
    let sample = &result.samples[0];
    assert_eq!(sample.point_mm, [1., 1.25, 0.6]);
    let gap = sample.clearance.as_ref().unwrap();
    assert!(matches!(&gap.status, RayStatus::SeparatePart));
    assert_eq!(gap.hit_face, Some(face(1, 0, 10)));
    near(gap.ray_mm.unwrap(), 0.3);
    near(gap.estimate_mm.unwrap(), 0.3);
    assert!(gap.consistent);
    near(
        result
            .clearance
            .as_ref()
            .unwrap()
            .sampled_min_consistent_mm
            .unwrap(),
        0.3,
    );
    let wall = sample.thickness.as_ref().unwrap();
    // The inward probe sees A's own 1 mm wall. That positive wall does not
    // turn the outward 0.3 mm void between A and B into wall thickness.
    assert!(matches!(&wall.status, RayStatus::SameWall));
    assert_eq!(wall.hit_face, Some(face(0, 0, 10)));
    near(wall.ray_mm.unwrap(), 1.0);
    near(wall.estimate_mm.unwrap(), 1.0);
    assert!(wall.consistent);
    near(
        result
            .thickness
            .as_ref()
            .unwrap()
            .sampled_min_consistent_mm
            .unwrap(),
        1.0,
    );
    assert!(!result.certified_global_minimum);
}

#[test]
fn qualified_closed_slab_with_short_ray_reach_reports_missed_wall() {
    let model = thin_slab();
    // The outward closed slab is 0.8 mm thick at P=(0,0.2,1). A 0.4 mm
    // inward search cannot reach its opposite face, despite a known material
    // side. This is a located ray miss, never a measured minimum.
    let result = explicit_screen(
        &model,
        face(0, 0, 10),
        [0.1, 0.4, 0.5],
        ScreenMode::Thickness,
        0.4,
        &MeasureLimits::default(),
    )
    .unwrap();
    let miss = result.samples[0].thickness.as_ref().unwrap();
    assert!(matches!(&miss.status, RayStatus::Missed));
    assert_eq!(miss.ray_mm, None);
    assert_eq!(miss.hit_face, None);
    assert_eq!(miss.estimate_mm, None);
    assert!(!miss.consistent);
    assert_eq!(
        result.thickness.as_ref().unwrap().sampled_min_consistent_mm,
        None
    );
    assert!(!result.certified_global_minimum);
}

#[test]
fn open_sheet_miss_is_unqualified_and_conflicting_ties_do_not_certify() {
    let model = tied_open_sheets();
    let source = face(0, 0, 0);
    // Reversed face 0 vertices [0,2,1] give P=(0,1.25,0.6), off its diagonal.
    let barycentric = [0.375, 0.3, 0.325];
    let missed = explicit_screen(
        &model,
        source,
        barycentric,
        ScreenMode::Thickness,
        1.0,
        &MeasureLimits::default(),
    )
    .unwrap();
    let miss = missed.samples[0].thickness.as_ref().unwrap();
    // A ray with no hit does not establish an empty wall distance when its
    // open source sheet has no qualified material side.
    assert!(matches!(&miss.status, RayStatus::Unqualified));
    assert_eq!(miss.ray_mm, None);
    assert_eq!(miss.estimate_mm, None);
    assert!(!miss.consistent);
    assert_eq!(
        missed.thickness.as_ref().unwrap().sampled_min_consistent_mm,
        None
    );
    assert!(!missed.certified_global_minimum);

    let tied = explicit_screen(
        &model,
        source,
        barycentric,
        ScreenMode::Thickness,
        3.0,
        &MeasureLimits::default(),
    )
    .unwrap();
    let tie = tied.samples[0].thickness.as_ref().unwrap();
    assert!(matches!(&tie.status, RayStatus::Tied));
    assert!(!tie.consistent);
    assert_eq!(
        tied.thickness.as_ref().unwrap().sampled_min_consistent_mm,
        None
    );
    assert!(!tied.certified_global_minimum);
}

#[test]
fn reversed_whole_shell_is_not_a_consistent_self_gap_clearance() {
    let mut model = thin_slab();
    for triangle in &mut model.meshes[0].triangles {
        triangle.swap(1, 2);
    }
    // The left side now points +X into the solid. That ray crosses material,
    // even though it reaches the opposite face of the same closed component.
    let result = explicit_screen(
        &model,
        face(0, 0, 10),
        [0.1, 0.4, 0.5],
        ScreenMode::Clearance,
        2.0,
        &MeasureLimits::default(),
    )
    .unwrap();
    let gap = result.samples[0].clearance.as_ref().unwrap();
    assert!(!gap.consistent);
    assert_eq!(
        result.clearance.as_ref().unwrap().sampled_min_consistent_mm,
        None
    );
    assert!(!result.certified_global_minimum);
}

#[test]
fn nested_cavity_components_are_not_confidently_separate_parts() {
    let model = nested_cavity();
    // Outer left face P=(0,1.5,1.7) reaches the cavity shell at X=1.
    // Component disconnection alone is not physical part separation.
    let result = explicit_screen(
        &model,
        face(0, 0, 10),
        [0.375, 0.2, 0.425],
        ScreenMode::Both,
        2.0,
        &MeasureLimits::default(),
    )
    .unwrap();
    assert_eq!(result.samples[0].point_mm, [0., 1.5, 1.7]);
    if let Some(gap) = &result.samples[0].clearance {
        assert!(
            !matches!(&gap.status, RayStatus::SeparatePart) || !gap.consistent,
            "nested cavity must not be a confidently separate physical part"
        );
    }
    assert!(!result.certified_global_minimum);
}

#[test]
fn one_byte_budget_and_mid_request_cancellation_refuse() {
    let model = thin_slab();
    let source = face(0, 0, 10);
    let mut limits = MeasureLimits::default();
    limits.max_bytes = 1;
    let error = explicit_screen(
        &model,
        source,
        [0.1, 0.4, 0.5],
        ScreenMode::Thickness,
        2.0,
        &limits,
    )
    .unwrap_err();
    assert_eq!(error.code, "measure_budget_exceeded");
    assert_eq!(error.field.as_deref(), Some("limits.max_bytes"));

    let index = SpatialIndex::build(&model, &SpatialLimits::default()).unwrap();
    let selection = FaceSet::from_faces(&model, [source]).unwrap();
    let options = ThicknessOptions {
        mode: ScreenMode::Thickness,
        max_distance_mm: 2.0,
        agreement_tolerance_mm: 0.01,
        min_thickness_mm: None,
        min_clearance_mm: None,
        samples: Some(vec![SampleHandle {
            face: source,
            barycentric: Some([0.1, 0.4, 0.5]),
        }]),
        connectivity: Connectivity::ExactPosition,
        numeric_tolerance_mm: Some(1e-8),
        max_hits_per_ray: 16,
        max_section_checks: 2,
        max_component_queries: 4,
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut limits = MeasureLimits::default();
    limits.cancellation = Some(cancelled.clone());
    let mut work = Work::new(&limits).unwrap();
    cancelled.store(true, Ordering::SeqCst);
    let error = screen_thickness(&model, &index, &selection, &options, &mut work).unwrap_err();
    assert_eq!(error.code, "measure_cancelled");
    assert_eq!(error.exit_code, 130);
}

// These are fixture guards only. They do not exercise the FM09 kernel or earn
// measurement acceptance. Subsequent tests must compare the kernel's typed
// report/coverage/handles against the independently stated values above.
#[test]
fn declared_fixture_faces_and_world_placements_are_stable() {
    let slab = thin_slab();
    assert_eq!(slab.meshes[0].triangles.len(), 12);
    assert_eq!(slab.meshes[0].positions[1], [0.8, 0., 0.]);
    assert_eq!(
        face(0, 0, 6),
        FaceRef {
            object: 0,
            mesh: 0,
            face: 6
        }
    );

    let separate = separate_solids();
    assert_eq!(separate.objects.len(), 2);
    assert_eq!(separate.objects[0].mesh, separate.objects[1].mesh);
    near(separate.objects[1].transform[0][3] - 1.0, 0.3);
    assert_ne!(face(0, 0, 6), face(1, 0, 10));

    let wedge = oblique_wedge();
    assert_eq!(wedge.meshes[0].positions[1], [0.8, 0., 0.]);
    assert_eq!(wedge.meshes[0].positions[5], [1.8, 0., 2.]);
    near(1.3, 0.8 + 1.0 / 2.0);
    near(
        (1.04_f64.powi(2) + 0.52_f64.powi(2)).sqrt(),
        1.1627553482998907,
    );
}

#[test]
fn declared_mass_and_adverse_shell_fixtures_are_stable() {
    let solid = transformed_solid();
    assert_eq!(solid.meshes[0].triangles.len(), 12);
    assert_eq!(solid.objects[0].transform[0], [2., 0., 0., 10.]);
    assert_eq!(solid.objects[0].transform[1], [0., 1., 0., -5.]);
    near(2.0 * 2.0 * 3.0 * 4.0, 48.0);
    near(48.0 * 0.002, 0.096);

    let (reversed, open) = invalid_mass_shells();
    assert_eq!(reversed.meshes[0].triangles[0], [0, 1, 2]);
    assert_eq!(open.meshes[0].triangles.len(), 10);
    assert_eq!(tied_open_sheets().objects.len(), 3);
}
