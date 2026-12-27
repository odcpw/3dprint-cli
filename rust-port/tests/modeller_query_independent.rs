//! Independent FM01 query tests: spatial ray hits, camera projection, CPU picks and
//! soup sections against hand-derived analytical expectations (common::petal_scene).
//! APIs: wave2-api.md, wave2-sol2-api.md, wave2-sol3-api.md. Scratch; root integrates.
#[path = "modeller_common/mod.rs"]
mod common;

use common::{asset, petal_scene, petal_truth, scale_translate, translate};
use serde_json::Value;
use std::sync::{Arc, atomic::AtomicBool};
use threedp_rs::modeller::camera::{Camera, CameraFrame, Projection};
use threedp_rs::modeller::mesh::ModelResult;
use threedp_rs::modeller::pick::{PickOptions, PickResult, SavedSample, pick};
use threedp_rs::modeller::section::{SectionOptions, section};
use threedp_rs::modeller::spatial::{FaceRef, RayHit, SpatialIndex, SpatialLimits};

const DOWN: [f64; 3] = [0.0, 0.0, -1.0];

fn face(object: usize, face: usize) -> FaceRef {
    FaceRef {
        object,
        mesh: 0,
        face,
    }
}

fn index() -> SpatialIndex {
    SpatialIndex::build(&petal_scene(), &SpatialLimits::default()).expect("petal scene indexes")
}

fn hits(
    index: &SpatialIndex,
    x: f64,
    y: f64,
    near: f64,
    far: f64,
    max: usize,
) -> ModelResult<Vec<RayHit>> {
    index.ray_hits(
        [x, y, 20.0],
        DOWN,
        near,
        far,
        max,
        &SpatialLimits::default(),
    )
}

fn close3(a: [f64; 3], b: [f64; 3], tol: f64) {
    assert!((0..3).all(|k| (a[k] - b[k]).abs() <= tol), "{a:?} != {b:?}");
}

fn err_code<T: std::fmt::Debug>(r: ModelResult<T>) -> String {
    r.expect_err("expected a typed refusal").code
}

/// Top-down orthographic view of [0,10]² (the petals): 1 px = 1 mm, depth 20 at z = 0.
fn petal_camera() -> Camera {
    Camera {
        eye_mm: [5.0, 5.0, 20.0],
        target_mm: [5.0, 5.0, 0.0],
        up: [0.0, 1.0, 0.0],
        projection: Projection::Orthographic { width_mm: 10.0 },
        near_mm: 1.0,
        far_mm: 100.0,
        width: 10,
        height: 10,
        clip_planes: vec![],
    }
}

/// Wider top-down view of x in [-5,35], y in [-10,30]: 1 px = 1 mm.
fn wide_camera() -> Camera {
    Camera {
        eye_mm: [15.0, 10.0, 20.0],
        target_mm: [15.0, 10.0, 0.0],
        width: 40,
        height: 40,
        projection: Projection::Orthographic { width_mm: 40.0 },
        ..petal_camera()
    }
}

/// World (x, y) at the centre of pixel (col, row) for a 1 px/mm top-down camera whose
/// image covers [x0, x0+w] × [y1-h, y1]: rows grow downward from the top edge y1.
fn pixel_centre(col: u32, row: u32, x0: f64, y1: f64) -> (f64, f64) {
    (x0 + col as f64 + 0.5, y1 - (row as f64 + 0.5))
}

// ================================================================= spatial

#[test]
fn world_triangles_apply_each_instance_transform_once() {
    let index = index();
    let tris = index.triangles();
    assert_eq!(tris.len(), 6);
    let mirrored = tris
        .iter()
        .find(|t| t.face == face(2, 0))
        .expect("object 2 face 0");
    // local (0,0,0),(10,0,0),(10,10,0) under x -> 30 - x, y -> 2y.
    assert_eq!(
        mirrored.positions,
        [[30.0, 0.0, 0.0], [20.0, 0.0, 0.0], [20.0, 20.0, 0.0]]
    );
    let front = tris
        .iter()
        .find(|t| t.face == face(0, 1))
        .expect("object 0 face 1");
    assert_eq!(
        front.positions,
        [[0.0, 0.0, 5.0], [10.0, 10.0, 5.0], [0.0, 10.0, 5.0]]
    );
    assert_eq!(index.bounds(), Some([[0.0, 0.0, 0.0], [30.0, 20.0, 5.0]]));
}

#[test]
fn ray_hits_are_nearest_first_with_located_barycentrics() {
    let index = index();
    let h = hits(&index, 7.5, 2.5, 0.0, 100.0, 8).unwrap();
    assert_eq!(h.len(), 2, "{h:?}");
    assert_eq!((h[0].face, h[1].face), (face(0, 0), face(1, 0)));
    assert!((h[0].distance_mm - 15.0).abs() < 1e-9 && (h[1].distance_mm - 20.0).abs() < 1e-9);
    close3(h[0].position_mm, [7.5, 2.5, 5.0], 1e-9);
    // (7.5,2.5) = 0.25·(0,0) + 0.5·(10,0) + 0.25·(10,10).
    close3(h[0].barycentric, [0.25, 0.5, 0.25], 1e-9);
    for hit in &h {
        let tri = index
            .triangles()
            .iter()
            .find(|t| t.face == hit.face)
            .unwrap();
        let rebuilt = [0, 1, 2].map(|k| {
            (0..3)
                .map(|c| hit.barycentric[c] * tri.positions[c][k])
                .sum::<f64>()
        });
        close3(rebuilt, hit.position_mm, 1e-9);
    }
}

#[test]
fn mirrored_nonuniform_instance_is_hit_from_its_back_side() {
    let h = hits(&index(), 25.0, 15.0, 0.0, 100.0, 8).unwrap();
    assert_eq!(h.len(), 1, "{h:?}");
    // local (5, 7.5) lies in face 1 = (0,0),(10,10),(0,10): weights 0.25, 0.5, 0.25.
    assert_eq!(h[0].face, face(2, 1));
    assert!((h[0].distance_mm - 20.0).abs() < 1e-9);
    close3(h[0].barycentric, [0.25, 0.5, 0.25], 1e-9);
    close3(h[0].position_mm, [25.0, 15.0, 0.0], 1e-9);
}

#[test]
fn shared_seam_returns_every_tied_face_and_never_a_truncated_unique_hit() {
    let index = index();
    let h = hits(&index, 5.0, 5.0, 0.0, 100.0, 8).unwrap();
    let at = |d: f64| {
        let mut f: Vec<FaceRef> = h
            .iter()
            .filter(|x| (x.distance_mm - d).abs() < 1e-9)
            .map(|x| x.face)
            .collect();
        f.sort();
        f
    };
    assert_eq!(at(15.0), vec![face(0, 0), face(0, 1)], "{h:?}");
    assert_eq!(at(20.0), vec![face(1, 0), face(1, 1)], "{h:?}");
    assert!(h.windows(2).all(|w| w[0].distance_mm <= w[1].distance_mm));
    // Two tied nearest faces cannot be squeezed into max_hits = 1.
    assert!(hits(&index, 5.0, 5.0, 0.0, 100.0, 1).is_err());
}

#[test]
fn near_far_interval_selects_occluded_petal_and_misses_are_empty() {
    let index = index();
    let behind = hits(&index, 7.5, 2.5, 16.0, 100.0, 8).unwrap();
    assert_eq!(
        behind.iter().map(|h| h.face).collect::<Vec<_>>(),
        vec![face(1, 0)]
    );
    let front = hits(&index, 7.5, 2.5, 0.0, 17.0, 8).unwrap();
    assert_eq!(
        front.iter().map(|h| h.face).collect::<Vec<_>>(),
        vec![face(0, 0)]
    );
    assert!(hits(&index, 15.0, 5.0, 0.0, 100.0, 8).unwrap().is_empty());
}

#[test]
fn invalid_rays_and_exhausted_spatial_budgets_are_refused() {
    let index = index();
    let limits = SpatialLimits::default();
    assert!(
        index
            .ray_hits([7.5, 2.5, 20.0], [0.0, 0.0, -2.0], 0.0, 100.0, 8, &limits)
            .is_err()
    );
    assert!(
        index
            .ray_hits([f64::NAN, 2.5, 20.0], DOWN, 0.0, 100.0, 8, &limits)
            .is_err()
    );
    assert!(
        index
            .ray_hits([7.5, 2.5, 20.0], DOWN, 50.0, 10.0, 8, &limits)
            .is_err()
    );

    let small = SpatialLimits {
        max_triangles: 5,
        ..SpatialLimits::default()
    };
    assert_eq!(
        err_code(SpatialIndex::build(&petal_scene(), &small)),
        "spatial_budget_exceeded"
    );
    let cancelled = SpatialLimits {
        cancellation: Some(Arc::new(AtomicBool::new(true))),
        ..SpatialLimits::default()
    };
    assert_eq!(
        err_code(SpatialIndex::build(&petal_scene(), &cancelled)),
        "spatial_cancelled"
    );
    let starved = SpatialLimits {
        max_candidate_tests: 1,
        ..SpatialLimits::default()
    };
    assert!(
        index
            .ray_hits([7.5, 2.5, 20.0], DOWN, 0.0, 100.0, 8, &starved)
            .is_err()
    );
}

// ================================================================= camera

fn frame(c: &Camera) -> CameraFrame {
    c.frame().expect("valid camera")
}

#[test]
fn orthographic_frame_projects_pixel_centres_top_left_with_forward_depth() {
    let f = frame(&petal_camera());
    close3(f.forward, DOWN, 1e-12);
    close3(f.right, [1.0, 0.0, 0.0], 1e-12);
    close3(f.up, [0.0, 1.0, 0.0], 1e-12);
    // Pixel (7,7) centre is continuous (7.5,7.5): x = 7.5, y = 10 - 7.5 = 2.5.
    close3(f.project([7.5, 2.5, 5.0]).unwrap(), [7.5, 7.5, 15.0], 1e-9);
    close3(f.project([0.0, 10.0, 0.0]).unwrap(), [0.0, 0.0, 20.0], 1e-9);
    let (origin, direction) = f.ray([7.5, 7.5]).unwrap();
    close3(direction, DOWN, 1e-12);
    assert!((origin[0] - 7.5).abs() < 1e-9 && (origin[1] - 2.5).abs() < 1e-9);

    // Non-square image: 20 × 10 px over 10 mm width -> 0.5 mm pixels, 5 mm tall.
    let wide = Camera {
        width: 20,
        height: 10,
        ..petal_camera()
    };
    close3(
        frame(&wide).project([0.25, 7.25, 0.0]).unwrap(),
        [0.5, 0.5, 20.0],
        1e-9,
    );
}

#[test]
fn perspective_frame_matches_pinhole_arithmetic_and_refuses_points_behind_the_eye() {
    let c = Camera {
        eye_mm: [0.0, 0.0, 10.0],
        target_mm: [0.0, 0.0, 0.0],
        projection: Projection::Perspective {
            vertical_fov_degrees: 90.0,
        },
        width: 100,
        height: 100,
        ..petal_camera()
    };
    let f = frame(&c);
    // 90° vertical FOV: half height equals depth; 50 px per half height.
    close3(
        f.project([0.0, 0.0, 0.0]).unwrap(),
        [50.0, 50.0, 10.0],
        1e-9,
    );
    close3(
        f.project([5.0, 0.0, 0.0]).unwrap(),
        [75.0, 50.0, 10.0],
        1e-9,
    );
    close3(
        f.project([0.0, 5.0, 0.0]).unwrap(),
        [50.0, 25.0, 10.0],
        1e-9,
    );
    close3(f.project([2.0, 0.0, 5.0]).unwrap(), [70.0, 50.0, 5.0], 1e-9);
    assert!(f.project([0.0, 0.0, 20.0]).is_err());
    assert!(f.project([0.0, 0.0, 10.0]).is_err());

    // [0,1] depth: the only projective map sending near 1 -> 0 and far 100 -> 1.
    let m = f.world_to_clip();
    let ndc = |p: [f64; 3]| {
        let c: Vec<f64> = (0..4)
            .map(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
            .collect();
        [c[0] / c[3], c[1] / c[3], c[2] / c[3]]
    };
    close3(
        ndc([5.0, 0.0, 0.0]),
        [0.5, 0.0, 100.0 * 9.0 / (10.0 * 99.0)],
        1e-9,
    );
    assert!(ndc([0.0, 0.0, 9.0])[2].abs() < 1e-9);
    assert!((ndc([0.0, 0.0, -90.0])[2] - 1.0).abs() < 1e-9);
}

#[test]
fn orthographic_clip_matrix_agrees_with_pixels_and_linear_depth() {
    let f = frame(&petal_camera());
    let m = f.world_to_clip();
    let ndc = |p: [f64; 3]| {
        let c: Vec<f64> = (0..4)
            .map(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
            .collect();
        [c[0] / c[3], c[1] / c[3], c[2] / c[3]]
    };
    // pixel = ((ndc_x + 1)/2·w, (1 - ndc_y)/2·h): (7.5, 7.5) <-> (0.5, -0.5).
    close3(ndc([7.5, 2.5, 5.0]), [0.5, -0.5, 14.0 / 99.0], 1e-9);
    assert!(ndc([5.0, 5.0, 19.0])[2].abs() < 1e-12);
    assert!((ndc([5.0, 5.0, -80.0])[2] - 1.0).abs() < 1e-12);
}

#[test]
fn contains_applies_frustum_and_declared_clip_planes() {
    let keep_x_ge_6 = Camera {
        clip_planes: vec![[1.0, 0.0, 0.0, -6.0]],
        ..petal_camera()
    };
    let f = frame(&keep_x_ge_6);
    assert!(f.contains([7.5, 2.5, 5.0]).unwrap());
    assert!(!f.contains([5.0, 5.0, 5.0]).unwrap());
    let plain = frame(&petal_camera());
    assert!(
        !plain.contains([15.0, 5.0, 5.0]).unwrap(),
        "outside the image"
    );
    assert!(!plain.contains([5.0, 5.0, -90.0]).unwrap(), "beyond far");
    assert!(
        !plain.contains([5.0, 5.0, 19.5]).unwrap(),
        "nearer than near"
    );
}

#[test]
fn camera_relative_f32_positions_stay_accurate_far_from_the_origin() {
    let far = Camera {
        eye_mm: [1.0e6 + 5.0, 5.0, 20.0],
        target_mm: [1.0e6 + 5.0, 5.0, 0.0],
        ..petal_camera()
    };
    let f = frame(&far);
    let p = [1.0e6 + 7.25, 2.5, 5.0];
    let (rel, error) = f.relative_f32(p).unwrap();
    let back = [0, 1, 2].map(|k| rel[k] as f64 + f.origin_mm[k]);
    close3(back, p, 1e-3);
    assert!(error >= 0.0 && error < 1e-3, "{error}");
}

#[test]
fn invalid_cameras_are_refused() {
    let base = petal_camera();
    let bad = [
        Camera {
            up: [0.0, 0.0, 1.0],
            ..base.clone()
        },
        Camera {
            target_mm: base.eye_mm,
            ..base.clone()
        },
        Camera {
            projection: Projection::Orthographic { width_mm: 0.0 },
            ..base.clone()
        },
        Camera {
            projection: Projection::Perspective {
                vertical_fov_degrees: 0.0,
            },
            ..base.clone()
        },
        Camera {
            projection: Projection::Perspective {
                vertical_fov_degrees: 180.0,
            },
            ..base.clone()
        },
        Camera {
            projection: Projection::Perspective {
                vertical_fov_degrees: 60.0,
            },
            near_mm: 0.0,
            ..base.clone()
        },
        Camera {
            near_mm: 50.0,
            far_mm: 50.0,
            ..base.clone()
        },
        Camera {
            width: 0,
            ..base.clone()
        },
        Camera {
            eye_mm: [f64::NAN, 5.0, 20.0],
            ..base.clone()
        },
        Camera {
            up: [f64::INFINITY, 1.0, 0.0],
            ..base.clone()
        },
        Camera {
            clip_planes: vec![[f64::NAN, 0.0, 0.0, 1.0]],
            ..base.clone()
        },
        Camera {
            clip_planes: vec![[0.0, 0.0, 0.0, 1.0]],
            ..base.clone()
        },
    ];
    for (i, c) in bad.iter().enumerate() {
        assert!(c.frame().is_err(), "camera {i} was accepted: {c:?}");
    }
}

#[test]
fn fit_orthographic_frames_bounds_with_declared_direction_and_up() {
    let bounds = [[0.0, 0.0, 0.0], [10.0, 20.0, 5.0]];
    let c = Camera::fit_orthographic(bounds, DOWN, [0.0, 1.0, 0.0], 50, 100, 0.0).expect("fit");
    let f = frame(&c);
    close3(f.forward, DOWN, 1e-12);
    let mut span = [f64::MAX, f64::MIN, f64::MAX, f64::MIN];
    for i in 0..8 {
        let p = [0, 1, 2].map(|k| {
            if i >> k & 1 == 1 {
                bounds[1][k]
            } else {
                bounds[0][k]
            }
        });
        let q = f.project(p).unwrap();
        assert!(f.contains(p).unwrap(), "corner {p:?} not visible");
        assert!(
            (0.0..=50.0).contains(&q[0]) && (0.0..=100.0).contains(&q[1]),
            "{q:?}"
        );
        span = [
            span[0].min(q[0]),
            span[1].max(q[0]),
            span[2].min(q[1]),
            span[3].max(q[1]),
        ];
    }
    // A 10 × 20 mm footprint in a 1:2 image fills it; allow a loose non-degenerate fit.
    assert!(
        span[1] - span[0] > 25.0 && span[3] - span[2] > 50.0,
        "{span:?}"
    );
    assert!(
        Camera::fit_orthographic(bounds, [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 50, 100, 0.0).is_err()
    );
    assert!(Camera::fit_orthographic(bounds, DOWN, DOWN, 50, 100, 0.0).is_err());
}

// ================================================================= CPU camera+spatial truth

#[test]
fn every_petal_pixel_matches_the_hand_derived_visible_face() {
    let index = index();
    let f = frame(&petal_camera());
    let mut seams = 0;
    for row in 0..10 {
        for col in 0..10 {
            let (x, y) = pixel_centre(col, row, 0.0, 10.0);
            let (origin, direction) = f.ray([col as f64 + 0.5, row as f64 + 0.5]).unwrap();
            let h = index
                .ray_hits(origin, direction, 0.0, 200.0, 8, &SpatialLimits::default())
                .unwrap();
            let nearest: Vec<FaceRef> = h
                .iter()
                .filter(|x| (x.distance_mm - h[0].distance_mm).abs() < 1e-9)
                .map(|x| x.face)
                .collect();
            match petal_truth(x, y) {
                Ok(Some((object, fc, z))) => {
                    assert_eq!(nearest, vec![face(object, fc)], "pixel ({col},{row})");
                    close3(h[0].position_mm, [x, y, z], 1e-9);
                }
                Err(()) => {
                    seams += 1;
                    assert_eq!(nearest.len(), 2, "seam pixel ({col},{row}) must tie: {h:?}");
                }
                Ok(None) => unreachable!("the petal view is fully covered"),
            }
        }
    }
    assert_eq!(seams, 10, "pixels with col + row = 9 lie on the diagonal");
}

// ================================================================= picks

fn saved(f: Option<FaceRef>, depth_mm: Option<f64>) -> SavedSample {
    SavedSample { face: f, depth_mm }
}

fn do_pick(c: &Camera, pixel: [u32; 2], s: &SavedSample) -> ModelResult<PickResult> {
    let asset = petal_scene();
    let index = SpatialIndex::build(&asset, &SpatialLimits::default()).unwrap();
    pick(
        &index,
        &frame(c),
        pixel,
        s,
        &PickOptions::default(),
        &SpatialLimits::default(),
    )
}

/// Every FaceRef mentioned anywhere in a serialized result.
fn faces_in(v: &Value, out: &mut Vec<(u64, u64, u64)>) {
    match v {
        Value::Object(m) => {
            if let (Some(o), Some(me), Some(f)) = (m.get("object"), m.get("mesh"), m.get("face")) {
                if let (Some(o), Some(me), Some(f)) = (o.as_u64(), me.as_u64(), f.as_u64()) {
                    out.push((o, me, f));
                }
            }
            m.values().for_each(|x| faces_in(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| faces_in(x, out)),
        _ => {}
    }
}

fn unique_face(r: &PickResult) -> (u64, u64, u64) {
    assert!(
        matches!(r, PickResult::Unique { .. }),
        "expected a unique pick, got {r:?}"
    );
    let mut f = Vec::new();
    faces_in(&serde_json::to_value(r).unwrap(), &mut f);
    f.dedup();
    assert_eq!(f.len(), 1, "unique pick names one face: {r:?}");
    f[0]
}

#[test]
fn matching_saved_id_and_depth_yield_the_unique_visible_face() {
    // Pixel (7,7): world (7.5, 2.5), front petal face 0 at depth 15.
    let r = do_pick(
        &petal_camera(),
        [7, 7],
        &saved(Some(face(0, 0)), Some(15.0)),
    )
    .unwrap();
    assert_eq!(unique_face(&r), (0, 0, 0));
    // Wide view pixel (30,24): world (25.5, 5.5) -> mirrored local (4.5, 2.75), face 0, depth 20.
    let r = do_pick(
        &wide_camera(),
        [30, 24],
        &saved(Some(face(2, 0)), Some(20.0)),
    )
    .unwrap();
    assert_eq!(unique_face(&r), (2, 0, 0));
    // Wide view pixel (20,4): world (15.5, 25.5) is background.
    let r = do_pick(&wide_camera(), [20, 4], &saved(None, None)).unwrap();
    assert!(matches!(r, PickResult::Background { .. }), "{r:?}");
}

#[test]
fn occluded_stale_or_mismatched_saved_samples_are_refused() {
    let c = petal_camera();
    // The occluded back petal behind pixel (7,7).
    assert!(do_pick(&c, [7, 7], &saved(Some(face(1, 0)), Some(20.0))).is_err());
    // Right face, depth 1 mm wrong (e.g. a buffer from another camera).
    assert!(do_pick(&c, [7, 7], &saved(Some(face(0, 0)), Some(16.0))).is_err());
    // Neighbouring face across the diagonal with the right depth.
    assert!(do_pick(&c, [7, 7], &saved(Some(face(0, 1)), Some(15.0))).is_err());
    // A background sample where geometry is visible, and a face where there is none.
    assert!(do_pick(&wide_camera(), [7, 22], &saved(None, None)).is_err());
    assert!(
        do_pick(
            &wide_camera(),
            [20, 4],
            &saved(Some(face(0, 0)), Some(15.0))
        )
        .is_err()
    );
    // Half a sample: an ID without depth cannot be verified.
    assert!(do_pick(&c, [7, 7], &saved(Some(face(0, 0)), None)).is_err());
}

#[test]
fn seam_pixels_are_ambiguous_even_when_the_saved_id_names_one_side() {
    // Pixel (4,5): world (4.5, 4.5) on the shared diagonal of the front petal.
    for f in [face(0, 0), face(0, 1)] {
        let r = do_pick(&petal_camera(), [4, 5], &saved(Some(f), Some(15.0)));
        assert!(
            !matches!(r, Ok(PickResult::Unique { .. })),
            "seam pick was confident: {r:?}"
        );
    }
}

#[test]
fn camera_clip_planes_reveal_the_petal_behind_and_invalidate_the_clipped_one() {
    // Keep z <= 4: removes the front petal (z = 5), keeps the back petal (z = 0).
    let c = Camera {
        clip_planes: vec![[0.0, 0.0, -1.0, 4.0]],
        ..petal_camera()
    };
    let r = do_pick(&c, [7, 7], &saved(Some(face(1, 0)), Some(20.0))).unwrap();
    assert_eq!(unique_face(&r), (1, 0, 0));
    assert!(do_pick(&c, [7, 7], &saved(Some(face(0, 0)), Some(15.0))).is_err());
}

// ================================================================= sections

#[test]
fn soup_section_locates_segments_per_face_and_labels_coplanar_input() {
    let index = index();
    // Plane x = 5 cuts both petals across their diagonal; object 2 (x >= 20) is untouched.
    let cut = serde_json::to_value(
        section(&index, [1.0, 0.0, 0.0, -5.0], &SectionOptions::default()).unwrap(),
    )
    .unwrap();
    let mut f = Vec::new();
    faces_in(&cut, &mut f);
    f.sort();
    f.dedup();
    assert_eq!(f, vec![(0, 0, 0), (0, 0, 1), (1, 0, 0), (1, 0, 1)], "{cut}");
    let text = cut.to_string();
    assert!(
        !text.contains("\"closed\":true"),
        "a soup section cannot claim closed loops"
    );

    // The plane z = 5 contains the front petal: coplanar input must be reported, not sliced.
    let flat = serde_json::to_value(
        section(&index, [0.0, 0.0, 1.0, -5.0], &SectionOptions::default()).unwrap(),
    )
    .unwrap();
    assert!(
        flat.to_string().to_lowercase().contains("coplanar"),
        "{flat}"
    );

    // Unnormalized planes are normalized: 2x - 10 = 0 is the same plane.
    let scaled = serde_json::to_value(
        section(&index, [2.0, 0.0, 0.0, -10.0], &SectionOptions::default()).unwrap(),
    )
    .unwrap();
    let mut g = Vec::new();
    faces_in(&scaled, &mut g);
    g.sort();
    g.dedup();
    assert_eq!(g, f);
    assert!(section(&index, [0.0, 0.0, 0.0, 1.0], &SectionOptions::default()).is_err());
    assert!(
        section(
            &index,
            [f64::NAN, 0.0, 0.0, 1.0],
            &SectionOptions::default()
        )
        .is_err()
    );
}

#[test]
fn instanced_translation_moves_hits_without_moving_stored_geometry() {
    let a = asset(
        vec![common::tetra_mesh("t")],
        vec![
            ("a", 0, translate([0.0, 0.0, 0.0])),
            ("b", 0, scale_translate([2.0, 2.0, 2.0], [100.0, 0.0, 0.0])),
        ],
    );
    let before = a.clone();
    let index = SpatialIndex::build(&a, &SpatialLimits::default()).unwrap();
    // Down through (101, 1): object b's base face z = 0 and its slanted face x+y+z = 20 (world, scaled).
    let h = index
        .ray_hits(
            [101.0, 1.0, 50.0],
            DOWN,
            0.0,
            100.0,
            8,
            &SpatialLimits::default(),
        )
        .unwrap();
    let d: Vec<f64> = h.iter().map(|x| x.distance_mm).collect();
    // Slanted face: (x-100) + y + z = 20 -> z = 18 -> distance 32; base z = 0 -> 50.
    assert_eq!(
        h.iter().map(|x| x.face.object).collect::<Vec<_>>(),
        vec![1, 1],
        "{h:?}"
    );
    assert!(
        (d[0] - 32.0).abs() < 1e-9 && (d[1] - 50.0).abs() < 1e-9,
        "{d:?}"
    );
    assert_eq!(a, before);
}
