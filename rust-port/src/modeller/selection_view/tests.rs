use super::*;
use crate::modeller::camera::Projection;
use crate::modeller::mesh::{IDENTITY, Mesh, ModelObject};

fn polygon_work<'a>(limits: &'a ViewPolygonLimits) -> Work<'a> {
    Work {
        start: Instant::now(),
        limits,
        steps: 0,
    }
}

#[test]
fn pixel_centres_are_strict_and_boundary_is_located() {
    let limits = ViewPolygonLimits::default();
    let polygon = [[0., 0.], [4., 0.], [4., 4.], [0., 4.]];
    polygon_valid(&polygon, 8, 8, &mut polygon_work(&limits)).unwrap();
    assert_eq!(
        classify([0.5, 0.5], &polygon, &mut polygon_work(&limits))
            .unwrap()
            .0,
        true
    );
    assert_eq!(
        classify([4.5, 0.5], &polygon, &mut polygon_work(&limits))
            .unwrap()
            .0,
        false
    );
    let exact = [[0.5, 0.5], [4., 0.5], [4., 4.], [0.5, 4.]];
    let (inside, boundary, _) = classify([0.5, 1.5], &exact, &mut polygon_work(&limits)).unwrap();
    assert!(!inside && boundary);
    assert!(
        classify([1.5, 1.5], &exact, &mut polygon_work(&limits))
            .unwrap()
            .0
    );
}

#[test]
fn invalid_polygons_and_bounded_work_refuse() {
    let limits = ViewPolygonLimits::default();
    for polygon in [
        vec![[0., 0.], [3., 3.], [0., 3.], [3., 0.]],
        vec![[0., 0.], [3., 0.], [1., 0.], [0., 3.]],
        vec![[0., 0.], [f64::NAN, 0.], [0., 3.], [3., 3.]],
        vec![[0., 0.], [3., 0.], [3., 9.], [0., 3.]],
    ] {
        assert_eq!(
            polygon_valid(&polygon, 8, 8, &mut polygon_work(&limits))
                .unwrap_err()
                .code,
            "selection_view_invalid"
        );
    }
    let mut tiny = limits.clone();
    tiny.max_work_steps = 2;
    let square = [[0., 0.], [4., 0.], [4., 4.], [0., 4.]];
    assert_eq!(
        polygon_valid(&square, 8, 8, &mut polygon_work(&tiny))
            .unwrap_err()
            .field
            .as_deref(),
        Some("max_work_steps")
    );
    let cancelled = Arc::new(AtomicBool::new(true));
    tiny.cancellation = Some(cancelled);
    assert_eq!(
        polygon_work(&tiny).check().unwrap_err().code,
        "selection_view_cancelled"
    );
}

#[test]
fn index_node_limit_is_an_independent_request_budget() {
    let defaults = ViewPolygonLimits::default();
    assert_eq!(defaults.spatial.max_node_visits, 1_000_000);
    assert_eq!(
        defaults.max_index_node_visits,
        SpatialLimits::default().max_node_visits
    );
    let limits: ViewPolygonLimits = serde_json::from_value(serde_json::json!({
        "max_index_node_visits": 9,
        "spatial": {"max_node_visits": 1}
    }))
    .unwrap();
    assert_eq!(limits.max_index_node_visits, 9);
    assert_eq!(limits.spatial.max_node_visits, 1);
}

#[cfg(feature = "model-render")]
mod saved_observation {
    use super::*;
    use crate::modeller::observation::ObservationWriter;
    use crate::modeller::render::{BackendInfo, RenderMode, RenderTimings, RenderedView};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let root = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-selection-tests"));
            fs::create_dir_all(&root).unwrap();
            let path = root.join(format!("view-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                fs::remove_dir_all(&self.0).unwrap();
            }
        }
    }

    fn model() -> ModelBinding {
        ModelBinding {
            document_id: "selection-fixture".into(),
            revision: "r0001".into(),
            revision_sha256: "a".repeat(64),
        }
    }
    fn camera() -> Camera {
        Camera {
            eye_mm: [0., 0., 10.],
            target_mm: [0., 0., 0.],
            up: [0., 1., 0.],
            projection: Projection::Orthographic { width_mm: 8. },
            near_mm: 1.,
            far_mm: 20.,
            width: 8,
            height: 8,
            clip_planes: vec![],
        }
    }
    fn front_rear() -> ModelAsset {
        let mut rear = IDENTITY;
        rear[2][3] = -1.;
        ModelAsset {
            meshes: vec![Mesh {
                id: "source".into(),
                positions: vec![[-3., -3., 0.], [3., -3., 0.], [0., 3., 0.]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
            objects: vec![
                ModelObject {
                    id: "front".into(),
                    name: "front".into(),
                    mesh: 0,
                    transform: IDENTITY,
                },
                ModelObject {
                    id: "rear".into(),
                    name: "rear".into(),
                    mesh: 0,
                    transform: rear,
                },
            ],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    fn face(object: usize, face: usize) -> FaceRef {
        FaceRef {
            object,
            mesh: 0,
            face,
        }
    }
    fn fixture_view(face_table: Vec<FaceRef>, ids: Vec<u32>, depths: Vec<f32>) -> RenderedView {
        let rgba = ids
            .iter()
            .flat_map(|&id| {
                if id == 0 {
                    [0, 0, 0, 0]
                } else {
                    [220, 220, 220, 255]
                }
            })
            .collect();
        let normals_world = ids
            .iter()
            .map(|&id| if id == 0 { [0.; 3] } else { [0., 0., 1.] })
            .collect();
        RenderedView {
            width: 8,
            height: 8,
            rgba,
            face_ids: ids,
            face_table: Arc::from(face_table),
            depth_mm: depths,
            normals_world,
            camera: camera(),
            mode: RenderMode::Neutral,
            world_to_clip: IDENTITY,
            camera_origin_mm: [0., 0., 10.],
            camera_forward: [0., 0., -1.],
            geometry_origin_mm: [0.; 3],
            position_error_estimate_mm: 0.,
            backend: BackendInfo {
                name: "synthetic test source".into(),
                backend: "test".into(),
                device_type: "test".into(),
                driver: "test".into(),
                driver_info: "test".into(),
                wgpu_version: "test".into(),
            },
            timings: RenderTimings::default(),
            approximations: vec![],
        }
    }
    fn publish(root: &Path, view: &RenderedView) -> ViewPolygonRequest {
        let destination = root.join("observation");
        let mut writer = ObservationWriter::new(
            &destination,
            model(),
            "b".repeat(64),
            ObservationLimits::default(),
        )
        .unwrap();
        writer.add_view("front", view).unwrap();
        let result = writer.finish().unwrap();
        ViewPolygonRequest {
            schema: SCHEMA.into(),
            observation: destination,
            manifest_sha256: result["manifest_sha256"].as_str().unwrap().into(),
            model: model(),
            view: "front".into(),
            image: PresentedImage {
                path: PathBuf::from(result["views"][0]["image"].as_str().unwrap()),
                width: 8,
                height: 8,
                pixel_origin: "top_left".into(),
                image_to_render: IDENTITY_IMAGE,
            },
            polygon: vec![[0., 0.], [8., 0.], [8., 8.], [0., 8.]],
            mode: ViewPolygonMode::PixelIds,
        }
    }
    const IDENTITY_IMAGE: [[f64; 3]; 3] = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
    fn front_ids() -> (Vec<u32>, Vec<f32>) {
        let mut ids = vec![0; 64];
        let mut depths = vec![0.; 64];
        // Independent world-coordinate half-plane truth for the source triangle.
        for y in 0..8 {
            for x in 0..8 {
                let world_x = x as f64 - 3.5;
                let world_y = 3.5 - y as f64;
                if world_y >= -3. && world_y <= 3. - 2. * world_x.abs() {
                    ids[y * 8 + x] = 1;
                    depths[y * 8 + x] = 10.;
                }
            }
        }
        (ids, depths)
    }

    #[test]
    fn verified_saved_view_selects_front_instance_only_and_binds_exact_png() {
        let scratch = Scratch::new();
        let asset = front_rear();
        let (ids, depths) = front_ids();
        let view = fixture_view(vec![face(0, 0), face(1, 0)], ids.clone(), depths);
        let mut request = publish(&scratch.0, &view);
        let result =
            select_visible_polygon(&asset, &model(), &request, &ViewPolygonLimits::default())
                .unwrap();
        assert_eq!(result.set.faces(), &[face(0, 0)]);
        assert_eq!(
            result.provenance.foreground_pixels,
            ids.iter().filter(|&&id| id == 1).count() as u64
        );
        assert_eq!(result.provenance.polygon_inside_pixels, 64);
        assert_eq!(result.provenance.selected_faces, 1);
        assert_eq!(result.provenance.representative_faces_unchecked, 0);
        assert_eq!(
            result.provenance.image_sha256,
            serde_json::from_slice::<serde_json::Value>(
                &fs::read(request.observation.join("observation.json")).unwrap()
            )
            .unwrap()["views"][0]["colour"]["sha256"]
                .as_str()
                .unwrap()
        );
        request.image.width = 7;
        assert!(
            select_visible_polygon(&asset, &model(), &request, &ViewPolygonLimits::default())
                .is_err()
        );
        request.image.width = 8;
        request.image.image_to_render[0][2] = 1.;
        assert!(
            select_visible_polygon(&asset, &model(), &request, &ViewPolygonLimits::default())
                .is_err()
        );
    }

    #[test]
    fn stale_missing_and_corrupt_bound_artifacts_refuse() {
        let scratch = Scratch::new();
        let asset = front_rear();
        let (ids, depths) = front_ids();
        let request = publish(
            &scratch.0,
            &fixture_view(vec![face(0, 0), face(1, 0)], ids, depths),
        );
        let mut later = model();
        later.revision = "r0002".into();
        assert_eq!(
            select_visible_polygon(&asset, &later, &request, &ViewPolygonLimits::default())
                .unwrap_err()
                .code,
            "selection_view_stale"
        );
        let mut changed = request.clone();
        changed.manifest_sha256 = "c".repeat(64);
        assert!(
            select_visible_polygon(&asset, &model(), &changed, &ViewPolygonLimits::default())
                .is_err()
        );
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(request.observation.join("observation.json")).unwrap(),
        )
        .unwrap();
        let id_path = request
            .observation
            .join(manifest["views"][0]["face_ids"]["path"].as_str().unwrap());
        let original = fs::read(&id_path).unwrap();
        fs::write(&id_path, &original[..original.len() - 1]).unwrap();
        assert!(
            select_visible_polygon(&asset, &model(), &request, &ViewPolygonLimits::default())
                .is_err()
        );
        fs::remove_file(&id_path).unwrap();
        assert!(
            select_visible_polygon(&asset, &model(), &request, &ViewPolygonLimits::default())
                .is_err()
        );
    }

    #[test]
    fn seam_is_ambiguous_and_mask_like_visibility_mismatch_refuses() {
        let scratch = Scratch::new();
        let mut asset = front_rear();
        asset.objects.truncate(1);
        asset.meshes[0].positions =
            vec![[0.5, -3., 0.], [0.5, 3., 0.], [-3., 0., 0.], [3., 0., 0.]];
        asset.meshes[0].triangles = vec![[0, 1, 2], [1, 0, 3]];
        asset.meshes[0].face_materials = vec![None, None];
        let mut ids = vec![0; 64];
        let mut depths = vec![0.; 64];
        ids[3 * 8 + 4] = 1;
        depths[3 * 8 + 4] = 10.;
        let request = publish(
            &scratch.0,
            &fixture_view(vec![face(0, 0), face(0, 1)], ids, depths),
        );
        let mut polygon = request.clone();
        polygon.polygon = vec![[4., 3.], [5., 3.], [5., 4.], [4., 4.]];
        let selected =
            select_visible_polygon(&asset, &model(), &polygon, &ViewPolygonLimits::default())
                .unwrap();
        assert_eq!(selected.set.faces(), &[face(0, 0)]);
        assert_eq!(selected.provenance.ambiguous_representatives, 1);
        assert!(matches!(
            selected.provenance.representative_picks[0],
            RepresentativePick::Ambiguous { .. }
        ));

        let mask_scratch = Scratch::new();
        let front = front_rear();
        let mut ids = vec![0; 64];
        let mut depths = vec![0.; 64];
        ids[3 * 8 + 4] = 2;
        depths[3 * 8 + 4] = 11.;
        let mut masked_view = fixture_view(vec![face(0, 0), face(1, 0)], ids, depths);
        masked_view.mode = RenderMode::SourceColour;
        let mut masked = publish(&mask_scratch.0, &masked_view);
        masked.polygon = vec![[4., 3.], [5., 3.], [5., 4.], [4., 4.]];
        let err = select_visible_polygon(&front, &model(), &masked, &ViewPolygonLimits::default())
            .unwrap_err();
        assert_eq!(err.code, "selection_view_visibility_mismatch");
        assert!(err.hint.contains("neutral saved view"));
    }

    #[test]
    fn centroid_mode_recovers_exact_small_continuous_patch_without_rear_faces() {
        let scratch = Scratch::new();
        let mut asset = front_rear();
        // Eight connected tiny triangles lie between every integer pixel centre.
        // A neutral 8x8 ID image therefore has no foreground pixel for them.
        let mut positions = Vec::new();
        let mut triangles = Vec::new();
        for row in 0..2 {
            for column in 0..2 {
                let x = -0.4 + 0.4 * column as f64;
                let y = -0.4 + 0.4 * row as f64;
                let base = positions.len() as u32;
                positions.extend([
                    [x, y, 0.],
                    [x + 0.4, y, 0.],
                    [x + 0.4, y + 0.4, 0.],
                    [x, y + 0.4, 0.],
                ]);
                triangles.extend([[base, base + 1, base + 2], [base, base + 2, base + 3]]);
            }
        }
        asset.meshes[0].positions = positions;
        asset.meshes[0].triangles = triangles;
        asset.meshes[0].face_materials = vec![None; 8];
        let table: Vec<_> = (0..2)
            .flat_map(|object| (0..8).map(move |face_index| face(object, face_index)))
            .collect();
        let mut request = publish(&scratch.0, &fixture_view(table, vec![0; 64], vec![0.; 64]));
        request.polygon = vec![[3.5, 3.5], [4.5, 3.5], [4.5, 4.5], [3.5, 4.5]];
        let sampled =
            select_visible_polygon(&asset, &model(), &request, &ViewPolygonLimits::default())
                .unwrap();
        assert!(sampled.set.is_empty());
        request.mode = ViewPolygonMode::CentroidVisible;
        let continuous =
            select_visible_polygon(&asset, &model(), &request, &ViewPolygonLimits::default())
                .unwrap();
        let truth: Vec<_> = (0..8).map(|i| face(0, i)).collect();
        assert_eq!(continuous.set.faces(), truth.as_slice());
        assert_eq!(continuous.provenance.centroid_tested_faces, 16);
        assert_eq!(continuous.provenance.centroid_occluded_faces, 8);
        assert_eq!(continuous.provenance.centroid_tied_faces, 0);
        assert_eq!(
            continuous.provenance.centroid_visibility_coverage,
            "all_centroids_resolved"
        );
        assert_eq!(continuous.provenance.cpu_checked_faces, 8);
        assert_eq!(continuous.provenance.representative_faces_unchecked, 0);
        assert_eq!(continuous.provenance.centroid_examples.len(), 8);
    }

    #[test]
    fn centroid_near_depth_ties_and_source_colour_refuse_confident_membership() {
        let scratch = Scratch::new();
        let mut asset = front_rear();
        asset.objects[1].transform[2][3] = -0.000_000_5;
        let mut request = publish(
            &scratch.0,
            &fixture_view(vec![face(0, 0), face(1, 0)], vec![0; 64], vec![0.; 64]),
        );
        request.mode = ViewPolygonMode::CentroidVisible;
        let result =
            select_visible_polygon(&asset, &model(), &request, &ViewPolygonLimits::default())
                .unwrap();
        assert!(result.set.is_empty());
        assert_eq!(result.provenance.centroid_tied_faces, 2);
        assert_eq!(
            result.provenance.centroid_visibility_coverage,
            "partial_unresolved_centroids"
        );
        assert!(
            result
                .provenance
                .diagnostics
                .iter()
                .any(|d| d.kind == "centroid_nearest_tie")
        );
        let mut tight = ViewPolygonLimits::default();
        tight.max_centroid_candidate_tests = 0;
        assert!(select_visible_polygon(&asset, &model(), &request, &tight).is_err());

        let colour_scratch = Scratch::new();
        let mut colour = fixture_view(vec![face(0, 0), face(1, 0)], vec![0; 64], vec![0.; 64]);
        colour.mode = RenderMode::SourceColour;
        let mut coloured = publish(&colour_scratch.0, &colour);
        coloured.mode = ViewPolygonMode::CentroidVisible;
        let err =
            select_visible_polygon(&asset, &model(), &coloured, &ViewPolygonLimits::default())
                .unwrap_err();
        assert_eq!(err.code, "selection_view_appearance_unsupported");
        assert!(err.hint.contains("neutral saved view"));
    }

    #[test]
    fn unused_saved_face_table_entry_still_must_match_current_asset() {
        let scratch = Scratch::new();
        let (ids, depths) = front_ids();
        let request = publish(
            &scratch.0,
            &fixture_view(
                vec![
                    face(0, 0),
                    FaceRef {
                        object: 99,
                        mesh: 0,
                        face: 0,
                    },
                ],
                ids,
                depths,
            ),
        );
        let err = select_visible_polygon(
            &front_rear(),
            &model(),
            &request,
            &ViewPolygonLimits::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, "selection_view_stale");
        assert_eq!(err.field.as_deref(), Some("face_table"));
    }

    #[test]
    fn index_build_and_per_ray_node_limits_remain_separate_in_both_modes() {
        let scratch = Scratch::new();
        let asset = front_rear();
        let (ids, depths) = front_ids();
        let mut request = publish(
            &scratch.0,
            &fixture_view(vec![face(0, 0), face(1, 0)], ids, depths),
        );
        let mut limits = ViewPolygonLimits::default();
        limits.spatial.max_node_visits = 1;
        limits.max_index_node_visits = 4;
        for mode in [ViewPolygonMode::PixelIds, ViewPolygonMode::CentroidVisible] {
            request.mode = mode;
            // The two-triangle fixture has one BVH leaf. A centroid uses one
            // ray; pick() partitions its aggregate budget across five rays
            // (centre plus four pixel-footprint corners).
            let query_nodes = match mode {
                ViewPolygonMode::PixelIds => 5,
                ViewPolygonMode::CentroidVisible => 1,
            };
            limits.spatial.max_node_visits = query_nodes;
            let error = select_visible_polygon(&asset, &model(), &request, &limits).unwrap_err();
            assert_eq!(error.code, "spatial_budget_exceeded");
            assert_eq!(error.field.as_deref(), Some("max_index_node_visits"));

            limits.max_index_node_visits = 8;
            let selected = select_visible_polygon(&asset, &model(), &request, &limits).unwrap();
            assert_eq!(selected.set.faces(), &[face(0, 0)]);

            limits.spatial.max_node_visits = query_nodes - 1;
            let error = select_visible_polygon(&asset, &model(), &request, &limits).unwrap_err();
            assert_eq!(error.code, "spatial_budget_exceeded");
            assert_eq!(error.field.as_deref(), Some("max_node_visits"));
            limits.spatial.max_node_visits = 0;
            let error = select_visible_polygon(&asset, &model(), &request, &limits).unwrap_err();
            assert_eq!(error.code, "spatial_budget_exceeded");
            assert_eq!(error.field.as_deref(), Some("max_node_visits"));
            limits.max_index_node_visits = 4;
            limits.spatial.max_node_visits = 1;
        }
    }

    #[test]
    fn unresolved_centroid_rays_exclude_only_uncertain_faces_and_charge_work() {
        let scratch = Scratch::new();
        let mut asset = front_rear();
        asset.objects.truncate(1);
        asset.meshes[0].positions = vec![
            [-2., -1., 0.],
            [-1., -1., 0.],
            [-1.5, 2., 0.],
            [1., -1., 0.],
            [2., -1., 0.],
            [1.5, 2., 0.],
            [-1.6, 0., 0.],
            [-1.4, 0., 0.],
            [-1.5, 0., 0.],
        ];
        asset.meshes[0].triangles = vec![[0, 1, 2], [3, 4, 5], [6, 7, 8]];
        asset.meshes[0].face_materials = vec![None; 3];
        let mut request = publish(
            &scratch.0,
            &fixture_view(
                (0..3).map(|i| face(0, i)).collect(),
                vec![0; 64],
                vec![0.; 64],
            ),
        );
        request.mode = ViewPolygonMode::CentroidVisible;
        let mut limits = ViewPolygonLimits::default();
        let selected = select_visible_polygon(&asset, &model(), &request, &limits).unwrap();
        assert_eq!(selected.set.faces(), &[face(0, 1)]);
        assert_eq!(selected.provenance.centroid_tested_faces, 3);
        assert_eq!(selected.provenance.centroid_unresolved_faces, 2);
        assert_eq!(
            selected.provenance.centroid_visibility_coverage,
            "partial_unresolved_centroids"
        );
        assert_eq!(selected.provenance.cpu_checked_faces, 1);
        assert!(selected.provenance.centroid_candidate_tests >= 5);
        assert!(selected.provenance.centroid_node_visits >= 3);
        assert!(
            selected.provenance.work_steps
                >= selected.provenance.centroid_candidate_tests
                    + selected.provenance.centroid_node_visits
        );
        assert!(
            selected
                .provenance
                .diagnostics
                .iter()
                .any(|d| d.kind == "centroid_ray_numerically_unresolved"
                    && d.face == Some(face(0, 0)))
        );
        limits.max_work_steps = selected.provenance.work_steps - 1;
        let error = select_visible_polygon(&asset, &model(), &request, &limits).unwrap_err();
        assert_eq!(error.code, "selection_view_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_work_steps"));
    }
}
