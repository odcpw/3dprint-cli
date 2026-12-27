//! Authored analytical fixtures. GPU tests really request a device/draw/read back;
//! an absent adapter is a failure, never a skipped or synthetic success.
use super::*;
use crate::modeller::camera::Projection;
use crate::modeller::mesh::{IDENTITY, Material, Mesh, ModelObject, Texture};
use image::ImageEncoder;

fn camera() -> Camera {
    Camera {
        eye_mm: [0.0, 0.0, 10.0],
        target_mm: [0.0; 3],
        up: [0.0, 1.0, 0.0],
        projection: Projection::Orthographic { width_mm: 2.0 },
        near_mm: 1.0,
        far_mm: 20.0,
        width: 65,
        height: 49,
        clip_planes: Vec::new(),
    }
}
fn asset() -> ModelAsset {
    let mut meshes = Vec::new();
    for (i, z) in [2.0, 0.0].into_iter().enumerate() {
        meshes.push(Mesh {
            id: format!("mesh-{i}"),
            positions: vec![[-0.75, -0.75, z], [0.75, -0.75, z], [0.0, 0.75, z]],
            triangles: vec![[0, 1, 2]],
            corner_normals: Some(vec![[0.0, 0.0, 1.0]; 3]),
            corner_uv0: None,
            corner_colours: Some(vec![
                if i == 0 {
                    [1.0, 0.0, 0.0, 1.0]
                } else {
                    [0.0, 0.0, 1.0, 1.0]
                };
                3
            ]),
            face_materials: vec![None],
        });
    }
    ModelAsset {
        meshes,
        objects: (0..2)
            .map(|i| ModelObject {
                id: format!("object-{i}"),
                name: format!("object-{i}"),
                mesh: i,
                transform: IDENTITY,
            })
            .collect(),
        materials: Vec::new(),
        textures: Vec::new(),
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: Vec::new(),
    }
}
fn textured() -> ModelAsset {
    let mut bytes = Vec::new();
    let rgba = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(&rgba, 2, 2, image::ExtendedColorType::Rgba8)
        .unwrap();
    ModelAsset {
        meshes: vec![Mesh {
            id: "seam".into(),
            positions: vec![
                [-1.0, -1.0, 0.0],
                [1.0, -1.0, 0.0],
                [1.0, 1.0, 0.0],
                [-1.0, 1.0, 0.0],
            ],
            triangles: vec![[0, 1, 2], [0, 2, 3]],
            corner_normals: Some(vec![
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ]),
            corner_uv0: Some(vec![
                [0.25, 0.25],
                [0.25, 0.25],
                [0.25, 0.25],
                [0.75, 0.75],
                [0.75, 0.75],
                [0.75, 0.75],
            ]),
            corner_colours: None,
            face_materials: vec![Some(0), Some(0)],
        }],
        objects: vec![ModelObject {
            id: "quad".into(),
            name: "authored texture seam".into(),
            mesh: 0,
            transform: IDENTITY,
        }],
        materials: vec![Material {
            name: "two corner UV regions".into(),
            definition: json!({"pbrMetallicRoughness":{"baseColorTexture":{"index":0}},"_fmodeller_gltf":{"textures":[{"source":0,"sampler":0}],"samplers":[{"magFilter":9728,"minFilter":9728,"wrapS":33071,"wrapT":33071}]}}),
        }],
        textures: vec![Texture {
            name: "authored2x2".into(),
            mime_type: "image/png".into(),
            bytes,
        }],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: Vec::new(),
    }
}
fn pixel(view: &RenderedView, x: u32, y: u32) -> (u32, f32, [u8; 4], [f32; 3]) {
    let i = (y * view.width + x) as usize;
    (
        view.face_ids[i],
        view.depth_mm[i],
        view.rgba[i * 4..i * 4 + 4].try_into().unwrap(),
        view.normals_world[i],
    )
}

fn distant_opening() -> ModelAsset {
    // Exact 600 x 600 x 120 mm ring from the retained opening failure, authored
    // here without a parser or external file dependency. The top/bottom planes
    // are oblique to the distant camera. Preserve all 32 faces and their order.
    let ring = [
        [-300.0, -300.0],
        [300.0, -300.0],
        [300.0, 300.0],
        [-300.0, 300.0],
        [-120.0, -120.0],
        [120.0, -120.0],
        [120.0, 120.0],
        [-120.0, 120.0],
    ];
    let positions = [120.0, 0.0]
        .into_iter()
        .flat_map(|z| ring.map(|[x, y]| [x, y, z]))
        .collect();
    let mut triangles = Vec::new();
    for s in 0..4_u32 {
        let t = (s + 1) % 4;
        triangles.extend([
            [s, t, t + 4],
            [s, t + 4, s + 4],
            [s + 12, t + 12, t + 8],
            [s + 12, t + 8, s + 8],
            [s + 8, t + 8, t],
            [s + 8, t, s],
            [t + 12, s + 12, s + 4],
            [t + 12, s + 4, t + 4],
        ]);
    }
    let mut source = asset();
    source.meshes = vec![Mesh {
        id: "large-oblique-planes".into(),
        positions,
        triangles,
        corner_normals: None,
        corner_uv0: None,
        corner_colours: None,
        face_materials: vec![None; 32],
    }];
    source.objects.truncate(1);
    source
}

#[test]
fn headless_distant_oblique_planes_retain_millimetre_depth() {
    let mut renderer =
        Renderer::new(&RenderLimits::default()).expect("actual headless adapter/device required");
    let source = distant_opening();
    let scene = renderer.prepare(&source).unwrap();
    assert_eq!(
        scene.bounds(),
        Some([[-300.0, -300.0, 0.0], [300.0, 300.0, 120.0]])
    );
    assert_eq!(scene.triangle_count(), 32);
    let overview = Camera {
        eye_mm: [-1464.6252485342684, -1464.6252485342684, 938.775149120561],
        target_mm: [0.0, 0.0, 60.0],
        up: [0.0, 0.0, 1.0],
        projection: Projection::Orthographic { width_mm: 750.0 },
        near_mm: 0.1,
        far_mm: 10000.0,
        width: 1024,
        height: 1024,
        clip_planes: Vec::new(),
    };
    let mut closeup = overview.clone();
    closeup.eye_mm[0] = -1284.6252485342684;
    closeup.target_mm[0] = 180.0;
    closeup.projection = Projection::Orthographic { width_mm: 300.0 };

    // Every distinct failed sample from real-render01, without resampling. These
    // are locations/identities, not recorded output used as an expected depth.
    // Tuple: pixel, one-based face ID, plane's coordinate axis, plane coordinate.
    let overview_samples = [
        ([507, 260], 18, 2, 120.0),
        ([370, 297], 17, 2, 120.0),
        ([616, 376], 10, 2, 120.0),
        ([752, 429], 10, 2, 120.0),
        ([310, 442], 24, 1, 120.0),
        ([713, 581], 1, 2, 120.0),
        ([499, 619], 25, 2, 120.0),
    ];
    let closeup_samples = [([918, 492], 10, 2, 120.0)];

    // Independent f64 ray/plane equations: explicit unit basis for direction
    // (1,1,-0.6), up Z. Do not use CameraFrame, renderer matrices or CPU pick.
    let forward = [1.0, 1.0, -0.6].map(|v| v / 2.36_f64.sqrt());
    let right = [1.0 / 2.0_f64.sqrt(), -1.0 / 2.0_f64.sqrt(), 0.0];
    let up = [0.6, 0.6, 2.0].map(|v| v / 4.72_f64.sqrt());
    for (camera, width_mm, samples) in [
        (&overview, 750.0, overview_samples.as_slice()),
        (&closeup, 300.0, closeup_samples.as_slice()),
    ] {
        let view = renderer
            .render(&scene, camera, RenderMode::Neutral)
            .unwrap();
        for &(xy, id, axis, plane) in samples {
            let x = ((f64::from(xy[0]) + 0.5) / 1024.0 - 0.5) * width_mm;
            let y = (0.5 - (f64::from(xy[1]) + 0.5) / 1024.0) * width_mm;
            let ray_origin_axis = camera.eye_mm[axis] + right[axis] * x + up[axis] * y;
            // This unit forward ray's distance equals positive forward depth;
            // its origin is offset only along the perpendicular image plane.
            let expected = (plane - ray_origin_axis) / forward[axis];
            let (actual_id, actual_depth, _, _) = pixel(&view, xy[0], xy[1]);
            assert_eq!(actual_id, id, "face identity at {xy:?}");
            assert_eq!(
                view.face_at(xy).unwrap(),
                Some(FaceRef {
                    object: 0,
                    mesh: 0,
                    face: id as usize - 1
                })
            );
            assert!(expected > 0.0);
            assert!(
                (f64::from(actual_depth) - expected).abs() <= 0.001,
                "{xy:?}, width {width_mm}: GPU {actual_depth:.12}, analytic {expected:.12} mm"
            );
        }
    }

    // Geometry origin Z=60 differs from camera eye Z: plane translation must use
    // the scene origin after changing the interpolated position convention.
    let mut clipped = overview;
    clipped.clip_planes = vec![[0.0, 0.0, 1.0, -121.0]];
    let clear = renderer
        .render(&scene, &clipped, RenderMode::Neutral)
        .unwrap();
    assert!(clear.face_ids.iter().all(|&id| id == 0));
    assert!(clear.depth_mm.iter().all(|&d| d == 0.0));
    assert!(clear.rgba.iter().all(|&b| b == 0));
}

#[test]
fn headless_analytic_depth_oblique_perspective_and_foreground_refusal() {
    let mut renderer = Renderer::new(&RenderLimits::default()).unwrap();
    let mut source = asset();
    source.objects.truncate(1);
    source.meshes.truncate(1);
    let mesh = &mut source.meshes[0];
    mesh.positions = [[-50., -50.], [50., -50.], [50., 50.], [-50., 50.]]
        .map(|[x, y]| [x, y, 0.2 * x + 20.0])
        .to_vec();
    mesh.triangles = vec![[0, 1, 2], [0, 2, 3]];
    // Shading normals deliberately differ from the original geometric plane.
    mesh.corner_normals = Some(vec![[0.0, 1.0, 0.0]; 6]);
    mesh.corner_colours = None;
    mesh.face_materials = vec![None; 2];
    let scene = renderer.prepare(&source).unwrap();
    let mut view_camera = Camera {
        eye_mm: [5.0, 10.0, 100.0],
        target_mm: [5.0, 10.0, 20.0],
        up: [0.0, 1.0, 0.0],
        projection: Projection::Orthographic { width_mm: 80.0 },
        near_mm: 1.0,
        far_mm: 200.0,
        width: 65,
        height: 65,
        clip_planes: Vec::new(),
    };
    for (projection, half, perspective) in [
        (Projection::Orthographic { width_mm: 80.0 }, 40.0, false),
        (
            Projection::Perspective {
                vertical_fov_degrees: 2.0 * 0.4_f64.atan().to_degrees(),
            },
            0.4,
            true,
        ),
    ] {
        view_camera.projection = projection;
        let view = renderer
            .render(&scene, &view_camera, RenderMode::Neutral)
            .unwrap();
        for y in [16, 32, 48] {
            for x in [16, 32, 48] {
                // Independent closed forms for E=(5,10,100), F=-Z, z=.2*x+20.
                let lx = (2.0 * (f64::from(x) + 0.5) / 65.0 - 1.0) * half;
                let expected = if perspective {
                    79.0 / (1.0 + 0.2 * lx)
                } else {
                    79.0 - 0.2 * lx
                };
                let (id, depth, _, normal) = pixel(&view, x, y);
                assert!((1..=2).contains(&id));
                assert!(
                    (f64::from(depth) - expected).abs() <= 0.001,
                    "perspective={perspective}, pixel [{x},{y}]: GPU {depth}, analytic {expected}"
                );
                assert_eq!(normal, [0.0, 1.0, 0.0]);
            }
        }
    }

    // A narrow orthographic view makes a real grazing facet cover pixels without
    // relaxing the default position admission limit. A valid rear triangle must
    // not be revealed by discarding an unresolved foreground fragment.
    let mut grazing = asset();
    grazing.meshes[0].positions = vec![
        [-0.8e-7, -0.8e-7, 0.0],
        [0.8e-7, -0.8e-7, -1.6],
        [0.0, 0.8e-7, -0.8],
    ];
    grazing.meshes[1].positions = grazing.meshes[0]
        .positions
        .iter()
        .map(|p| [p[0], p[1], -2.0])
        .collect();
    let grazing_scene = renderer.prepare(&grazing).unwrap();
    let mut grazing_camera = camera();
    grazing_camera.projection = Projection::Orthographic { width_mm: 2e-7 };
    let e = renderer
        .render(&grazing_scene, &grazing_camera, RenderMode::Neutral)
        .unwrap_err();
    assert_eq!(e.code, "render_precision");
    assert_eq!(e.field.as_deref(), Some("depth_mm"));
    assert_eq!(e.exit_code, 2);
    assert!(e.message.contains("pixel ["));
    assert!(e.message.contains("object 0, mesh 0, face 0"));
    assert!(e.message.contains("hardware foreground was retained"));
    // The numerical refusal does not poison the healthy device or publish stale buffers.
    grazing.objects.remove(0);
    let rear = renderer.prepare(&grazing).unwrap();
    let rear_view = renderer
        .render(&rear, &grazing_camera, RenderMode::Neutral)
        .unwrap();
    assert!((pixel(&rear_view, 32, 24).1 - 12.0).abs() <= 0.001);
}

#[test]
fn prepared_geometry_retains_instances_face_ids_corner_seams_and_budget_refusal() {
    let mut source = textured();
    let mut instance = source.objects[0].clone();
    instance.id = "instance".into();
    instance.transform[0][3] = 10.0;
    source.objects.push(instance);
    // Provenance is intentionally nonidentity; it must not be applied again.
    source.normalization[0][0] = 100.0;
    source.source_to_mm_z_up[1][1] = 1000.0;
    let mut uploads = Vec::new();
    let geometry = geometry::build(
        &source,
        &RenderLimits::default(),
        Instant::now(),
        |bytes, material| {
            uploads.push((bytes.to_vec(), material));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(geometry.faces.len(), 4);
    assert_eq!(geometry.bounds, Some([[-1.0, -1.0, 0.0], [11.0, 1.0, 0.0]]));
    assert_eq!(
        geometry.faces[2],
        FaceRef {
            object: 1,
            mesh: 0,
            face: 0
        }
    );
    assert_eq!(uploads.len(), 2);
    assert_eq!(uploads[0].0.len(), 6 * 68);
    // Vertex 0 and vertex 3 reference the same mesh position but distinct corner UVs.
    let f =
        |offset: usize| f32::from_le_bytes(uploads[0].0[offset..offset + 4].try_into().unwrap());
    assert_eq!(f(24), 0.25);
    assert_eq!(f(3 * geometry::STRIDE as usize + 24), 0.75);
    assert_eq!(f(20), 1.0);
    assert_eq!(f(3 * geometry::STRIDE as usize + 16), 1.0);
    // Both triangles share the geometric Z plane despite different corner normals.
    for vertex in 0..6 {
        let offset = vertex * geometry::STRIDE as usize + 52;
        assert_eq!(
            [f(offset), f(offset + 4), f(offset + 8), f(offset + 12)],
            [0.0, 0.0, 1.0, 0.0]
        );
    }
    let id = |vertex: usize| {
        let offset = vertex * geometry::STRIDE as usize + 48;
        u32::from_le_bytes(uploads[0].0[offset..offset + 4].try_into().unwrap())
    };
    assert_eq!(id(0), 1);
    assert_eq!(id(3), 2);
    let limits = RenderLimits {
        max_triangles: 3,
        ..Default::default()
    };
    let mut called = false;
    let e = geometry::build(&source, &limits, Instant::now(), |_, _| {
        called = true;
        Ok(())
    })
    .unwrap_err();
    assert!(!called);
    assert_eq!(e.code, "render_budget_exceeded");
    assert_eq!(e.field.as_deref(), Some("max_triangles"));
    let mut invalid = source.clone();
    invalid.meshes[0].triangles[0][0] = 99;
    assert!(
        geometry::build(
            &invalid,
            &RenderLimits::default(),
            Instant::now(),
            |_, _| panic!("invalid asset reached upload")
        )
        .is_err()
    );
}

#[test]
fn geometric_plane_bytes_are_charged_before_cpu_upload() {
    // Allow the old 52-byte upload peak plus half of the new 96 plane bytes.
    // Account for host usize width in FaceRef; no upload may escape this budget.
    let limits = RenderLimits {
        max_cpu_bytes: (4 * std::mem::size_of::<FaceRef>() + 32 + 256 + 6 * 52 + 48) as u64,
        ..Default::default()
    };
    let mut uploaded = false;
    let e = geometry::build(&asset(), &limits, Instant::now(), |_, _| {
        uploaded = true;
        Ok(())
    })
    .unwrap_err();
    assert_eq!(e.code, "render_budget_exceeded");
    assert_eq!(e.field.as_deref(), Some("max_cpu_bytes"));
    assert!(!uploaded);
}

#[test]
fn limits_allow_partial_defaults_but_reject_misspelled_budget_fields() {
    let limits: RenderLimits = serde_json::from_value(json!({"max_texture_bytes": 64})).unwrap();
    assert_eq!(limits.max_texture_bytes, 64);
    assert_eq!(limits.max_pixels, RenderLimits::default().max_pixels);
    for value in [
        json!({"max_texture_byte": 64}),
        json!({"max_pixel": 20}),
        json!({"max_elapsed_millis": 1}),
    ] {
        let error = serde_json::from_value::<RenderLimits>(value).unwrap_err();
        assert!(error.to_string().contains("unknown field"));
    }
}

#[test]
fn allocation_lease_limits_include_other_live_scenes_and_release_on_drop() {
    let resident = Arc::new(AtomicU64::new(0));
    let first = Lease::acquire(&resident, 60, 100).unwrap();
    assert!(Lease::acquire(&resident, 41, 100).is_err());
    assert_eq!(resident.load(Ordering::Relaxed), 60);
    let second = Lease::acquire(&resident, 40, 100).unwrap();
    drop(first);
    assert_eq!(resident.load(Ordering::Relaxed), 40);
    drop(second);
    assert_eq!(resident.load(Ordering::Relaxed), 0);
    assert!(
        Renderer::new(&RenderLimits {
            max_elapsed_ms: 0,
            ..Default::default()
        })
        .is_err()
    );
}

#[test]
fn headless_render_visibility_materials_reuse_clipping_and_failures() {
    let mut renderer =
        Renderer::new(&RenderLimits::default()).expect("actual headless adapter/device required");
    let source = asset();
    let original = source.clone();
    let scene = renderer.prepare(&source).unwrap();
    let camera = camera();
    let view = renderer
        .render(&scene, &camera, RenderMode::SourceColour)
        .unwrap();
    assert_eq!(
        view.face_at([32, 24]).unwrap(),
        Some(FaceRef {
            object: 0,
            mesh: 0,
            face: 0
        })
    );
    let (id, depth, rgba, normal) = pixel(&view, 32, 24);
    assert_eq!(id, 1);
    assert!((depth - 8.0).abs() < 1e-4);
    assert_eq!(rgba, [255, 0, 0, 255]);
    assert_eq!(normal, [0.0, 0.0, 1.0]);
    assert_eq!(pixel(&view, 0, 0), (0, 0.0, [0; 4], [0.0; 3]));
    assert_eq!(pixel(&view, 16, 38).0, 1);
    assert_eq!(pixel(&view, 16, 10).0, 0);
    assert!(view.face_at([65, 0]).is_err());
    assert!(view.metadata().to_string().len() < 5000);
    let repeat = renderer
        .render(&scene, &camera, RenderMode::SourceColour)
        .unwrap();
    assert_eq!(repeat.face_ids, view.face_ids);
    assert_eq!(repeat.depth_mm, view.depth_mm);
    assert_eq!(repeat.rgba, view.rgba);
    assert!(Arc::ptr_eq(&repeat.face_table, &view.face_table));
    assert_eq!(source, original);

    // Same camera; moving the nearer triangle away produces +1 mm camera depth.
    let mut changed = source.clone();
    changed.objects[0].transform[2][3] = -1.0;
    let moved = renderer.prepare(&changed).unwrap();
    let after = renderer
        .render(&moved, &camera, RenderMode::Neutral)
        .unwrap();
    let difference = depth_difference(&view, &after).unwrap();
    let centre = (24 * 65 + 32) as usize;
    assert_eq!(difference.visibility[centre], 1);
    assert!((difference.delta_mm[centre] - 1.0).abs() < 1e-4);
    let mut other_camera = camera.clone();
    other_camera.width = 33;
    let resized = renderer
        .render(&scene, &other_camera, RenderMode::Neutral)
        .unwrap();
    assert_eq!(
        depth_difference(&view, &resized).unwrap_err().code,
        "unmatched_render_cameras"
    );

    // Large world coordinates still retain millimetre geometry through the local origin.
    let mut translated = source.clone();
    for object in &mut translated.objects {
        object.transform[0][3] = 1e12;
    }
    let large = renderer.prepare(&translated).unwrap();
    let mut large_camera = camera.clone();
    large_camera.eye_mm[0] = 1e12;
    large_camera.target_mm[0] = 1e12;
    let large_view = renderer
        .render(&large, &large_camera, RenderMode::SourceColour)
        .unwrap();
    assert_eq!(large_view.face_ids, view.face_ids);
    assert_eq!(pixel(&large_view, 32, 24).2, [255, 0, 0, 255]);
    assert!(large_view.position_error_estimate_mm < 0.01);
    assert_eq!(
        renderer
            .render(&large, &camera, RenderMode::Neutral)
            .unwrap_err()
            .code,
        "render_precision"
    );

    let mut clipped = camera.clone();
    clipped.clip_planes = vec![[1.0, 0.0, 0.0, 0.0]];
    let clipped_view = renderer
        .render(&scene, &clipped, RenderMode::Neutral)
        .unwrap();
    assert_eq!(pixel(&clipped_view, 24, 24).0, 0);
    assert_eq!(pixel(&clipped_view, 40, 24).0, 1);
    let mut perspective = camera.clone();
    perspective.projection = Projection::Perspective {
        vertical_fov_degrees: 30.0,
    };
    let perspective_view = renderer
        .render(&scene, &perspective, RenderMode::SourceColour)
        .unwrap();
    assert_eq!(pixel(&perspective_view, 32, 24).0, 1);
    assert!((pixel(&perspective_view, 32, 24).1 - 8.0).abs() < 1e-4);

    let mut masked = source.clone();
    masked.materials.push(Material{name:"invisible foreground mask".into(),definition:json!({"alphaMode":"MASK","alphaCutoff":0.5,"pbrMetallicRoughness":{"baseColorFactor":[1.0,1.0,1.0,0.0]}})});
    masked.meshes[0].face_materials[0] = Some(0);
    let masked_scene = renderer.prepare(&masked).unwrap();
    let mask_view = renderer
        .render(&masked_scene, &camera, RenderMode::SourceColour)
        .unwrap();
    assert_eq!(
        pixel(&mask_view, 32, 24),
        (2, 10.0, [0, 0, 255, 255], [0.0, 0.0, 1.0])
    );
    let neutral = renderer
        .render(&masked_scene, &camera, RenderMode::Neutral)
        .unwrap();
    assert_eq!(pixel(&neutral, 32, 24).0, 1);
    masked.materials[0].definition["alphaMode"] = json!("BLEND");
    let blend = renderer.prepare(&masked).unwrap();
    assert!(blend.appearance_error().is_some());
    assert_eq!(
        renderer
            .render(&blend, &camera, RenderMode::SourceColour)
            .unwrap_err()
            .code,
        "unsupported_appearance"
    );
    assert_eq!(
        pixel(
            &renderer
                .render(&blend, &camera, RenderMode::Neutral)
                .unwrap(),
            32,
            24
        )
        .0,
        1
    );

    // Real PNG decode + upload + sampling at distinct corner UVs across a shared edge.
    let texture_asset = textured();
    let texture_scene = renderer.prepare(&texture_asset).unwrap();
    let mut texture_camera = camera.clone();
    texture_camera.width = 64;
    texture_camera.height = 64;
    texture_camera.projection = Projection::Orthographic { width_mm: 4.0 };
    let image = renderer
        .render(&texture_scene, &texture_camera, RenderMode::SourceColour)
        .unwrap();
    assert_eq!(
        pixel(&image, 40, 40),
        (1, 10.0, [255, 0, 0, 255], [0.0, 0.0, 1.0])
    );
    assert_eq!(pixel(&image, 24, 24), (2, 10.0, [255; 4], [0.0, 1.0, 0.0]));
    let mut missing = texture_asset.clone();
    missing.textures[0].bytes.clear();
    let missing_scene = renderer.prepare(&missing).unwrap();
    assert!(missing_scene.appearance_error().is_some());
    assert!(
        renderer
            .render(&missing_scene, &texture_camera, RenderMode::SourceColour)
            .is_err()
    );
    assert!(
        renderer
            .render(&missing_scene, &texture_camera, RenderMode::Neutral)
            .is_ok()
    );

    let mut second = Renderer::new(&RenderLimits {
        max_decoded_texture_bytes: 15,
        max_pixels: 2048,
        ..Default::default()
    })
    .unwrap();
    let over_texture = second.prepare(&texture_asset).unwrap();
    let e = second
        .render(&over_texture, &texture_camera, RenderMode::SourceColour)
        .unwrap_err();
    assert_eq!(e.code, "render_budget_exceeded");
    assert_eq!(e.field.as_deref(), Some("max_decoded_texture_bytes"));
    let small_scene = second.prepare(&source).unwrap();
    let e = second
        .render(&small_scene, &camera, RenderMode::Neutral)
        .unwrap_err();
    assert_eq!(e.field.as_deref(), Some("max_pixels"));
    assert_eq!(
        second
            .render(&scene, &camera, RenderMode::Neutral)
            .unwrap_err()
            .code,
        "render_scene_mismatch"
    );

    // Reused attachments must not retain any foreground from previous renders.
    let mut empty = source.clone();
    empty.objects.clear();
    let empty_scene = renderer.prepare(&empty).unwrap();
    let clear = renderer
        .render(&empty_scene, &camera, RenderMode::Neutral)
        .unwrap();
    assert!(clear.face_ids.iter().all(|&id| id == 0));
    assert!(clear.depth_mm.iter().all(|&d| d == 0.0));
    assert!(clear.rgba.iter().all(|&b| b == 0));
    assert!(clear.normals_world.iter().all(|&n| n == [0.0; 3]));
    let visibility = depth_difference(&view, &clear).unwrap();
    assert_eq!(visibility.visibility[centre], 2);
    assert_eq!(visibility.delta_mm[centre], 0.0);

    // Actual device destruction must fail; stale CPU buffers cannot become success.
    renderer.device.destroy();
    let e = renderer.prepare(&source).unwrap_err();
    assert_eq!(e.code, "render_gpu_error");
    assert!(!renderer.faults.lock().unwrap().is_empty());
    let e = renderer
        .render(&scene, &camera, RenderMode::Neutral)
        .unwrap_err();
    assert_eq!(e.code, "render_gpu_error");
    assert_eq!(e.field.as_deref(), Some("backend"));
    assert_eq!(e.exit_code, 4);
}
