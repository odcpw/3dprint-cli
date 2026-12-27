//! Independent FM01 render-buffer tests. Compiled only with `--features model-render`;
//! then an actual offscreen device is REQUIRED (Renderer::new failure fails the test).
//! Expected IDs/depths come from common::petal_truth (hand-derived), not from a CPU
//! path in the renderer. Scratch; root integrates.
#![cfg(feature = "model-render")]
#[path = "modeller_common/mod.rs"]
mod common;

use common::bind::render::{View, render};
use common::{petal_scene, petal_truth};
use threedp_rs::modeller::camera::{Camera, Projection};

fn top_down(centre: [f64; 2], size_mm: f64, px: u32) -> Camera {
    Camera {
        eye_mm: [centre[0], centre[1], 20.0],
        target_mm: [centre[0], centre[1], 0.0],
        up: [0.0, 1.0, 0.0],
        projection: Projection::Orthographic { width_mm: size_mm },
        near_mm: 1.0,
        far_mm: 100.0,
        width: px,
        height: px,
        clip_planes: vec![],
    }
}

fn pixel(v: &View, col: u32, row: u32) -> (Option<(usize, usize, usize)>, Option<f32>) {
    let i = (row * v.width + col) as usize;
    (v.ids[i], v.depth[i])
}

/// Compare every pixel of a 1 px/mm top-down view whose top-left corner is (x0, y1).
fn assert_matches_truth(v: &View, x0: f64, y1: f64) -> [usize; 4] {
    assert!(!v.backend.is_empty(), "the backend must be named");
    assert_eq!(v.ids.len(), (v.width * v.height) as usize);
    assert_eq!(v.depth.len(), v.ids.len());
    // [front petal, back petal, mirrored, background]
    let mut tally = [0usize; 4];
    for row in 0..v.height {
        for col in 0..v.width {
            let (x, y) = (x0 + col as f64 + 0.5, y1 - (row as f64 + 0.5));
            let (id, depth) = pixel(v, col, row);
            match petal_truth(x, y) {
                Ok(Some((object, face, z))) => {
                    assert_eq!(
                        id,
                        Some((object, 0, face)),
                        "pixel ({col},{row}) at ({x},{y})"
                    );
                    let d = depth
                        .unwrap_or_else(|| panic!("pixel ({col},{row}) has an ID but no depth"));
                    assert!(
                        (d as f64 - (20.0 - z)).abs() < 1e-3,
                        "pixel ({col},{row}) depth {d}"
                    );
                }
                // Shared diagonal: either side is acceptable, never the occluded petal.
                Err(()) => {
                    assert!(
                        matches!(id, Some((0, 0, 0)) | Some((0, 0, 1))),
                        "seam pixel ({col},{row}) -> {id:?}"
                    );
                    assert!((depth.expect("seam depth") as f64 - 15.0).abs() < 1e-3);
                }
                Ok(None) => {
                    assert_eq!(id, None, "background pixel ({col},{row})");
                    assert_eq!(
                        depth, None,
                        "background pixel ({col},{row}) must carry explicit no-depth"
                    );
                }
            }
            match id {
                Some((0, ..)) => tally[0] += 1,
                Some((1, ..)) => tally[1] += 1,
                Some((2, ..)) => tally[2] += 1,
                _ => tally[3] += 1,
            }
        }
    }
    tally
}

#[test]
fn petal_view_ids_and_depth_match_the_hand_derived_visible_faces() {
    let v = render(&petal_scene(), &top_down([5.0, 5.0], 10.0, 10));
    assert_eq!((v.width, v.height), (10, 10));
    assert_eq!(
        assert_matches_truth(&v, 0.0, 10.0),
        [100, 0, 0, 0],
        "the back petal is fully occluded"
    );
}

#[test]
fn wide_view_renders_the_mirrored_instance_and_explicit_background() {
    // x in [-5,35], y in [-10,30]. The mirrored instance faces -Z: backface culling would lose it.
    let v = render(&petal_scene(), &top_down([15.0, 10.0], 40.0, 40));
    assert_eq!(assert_matches_truth(&v, -5.0, 30.0), [100, 0, 200, 1300]);
}

#[test]
fn clip_plane_removes_the_front_petal_and_reveals_the_back_one() {
    let camera = Camera {
        clip_planes: vec![[0.0, 0.0, -1.0, 4.0]],
        ..top_down([5.0, 5.0], 10.0, 10)
    };
    let v = render(&petal_scene(), &camera);
    for row in 0..10 {
        for col in 0..10 {
            let (id, depth) = pixel(&v, col, row);
            assert!(
                matches!(id, Some((1, 0, _))),
                "pixel ({col},{row}) -> {id:?}"
            );
            assert!((depth.expect("depth") as f64 - 20.0).abs() < 1e-3);
        }
    }
}

#[test]
fn repeated_render_of_one_camera_is_identical_in_ids_and_depth() {
    let camera = top_down([15.0, 10.0], 40.0, 40);
    let (a, b) = (
        render(&petal_scene(), &camera),
        render(&petal_scene(), &camera),
    );
    assert_eq!(a.ids, b.ids);
    assert_eq!(a.depth, b.depth);
}
