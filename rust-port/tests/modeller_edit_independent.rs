//! Independent analytic FM03 edit fixtures. Operation assertions follow Opus1's
//! exact public API; this scratch source is unlinked and has not been executed.
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use threedp_rs::modeller::mesh::{IDENTITY, Material, Mesh, ModelAsset, ModelObject};
use threedp_rs::modeller::observation::ModelBinding;
use threedp_rs::modeller::operations::{
    Candidate, EditLimits, FaceMapping, PlaceParams, TaubinParams, TransformParams, place,
    remove_components, smooth, transform,
};
use threedp_rs::modeller::select::FaceSet;
use threedp_rs::modeller::select::{Query, SelectOptions};
use threedp_rs::modeller::select_store::{QueryProvenance, SelectionRef, SelectionStoreLimits};
use threedp_rs::modeller::spatial::FaceRef;
use threedp_rs::modeller::transaction::{
    EditRequest, EditSelection, NamedOperation, Operation, RequiredChecks,
};
use threedp_rs::modeller::{check, feature, select, select_store, store, transaction};

fn f(object: usize, mesh: usize, face: usize) -> FaceRef {
    FaceRef { object, mesh, face }
}

fn faces(asset: &ModelAsset, refs: &[FaceRef]) -> FaceSet {
    FaceSet::from_faces(asset, refs.iter().copied()).expect("literal fixture references")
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
    let corners = triangles.len() * 3;
    Mesh {
        id: id.into(),
        positions,
        face_materials: vec![Some(0); triangles.len()],
        triangles,
        // Deliberately authored, distinct per-corner data: editing geometry must
        // keep every retained corner row byte-for-byte unchanged.
        corner_normals: Some(vec![[0., 0., 1.]; corners]),
        corner_uv0: Some(
            (0..corners)
                .map(|i| [i as f64 / 32., (corners - i) as f64 / 32.])
                .collect(),
        ),
        corner_colours: Some(vec![[0.125, 0.25, 0.5, 1.]; corners]),
    }
}

fn asset(meshes: Vec<Mesh>, objects: Vec<ModelObject>) -> ModelAsset {
    ModelAsset {
        meshes,
        objects,
        materials: vec![Material {
            name: "authored".into(),
            definition: json!({"baseColorFactor":[1.,1.,1.,1.]}),
        }],
        textures: vec![],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: vec![],
    }
}

/// The first four faces form a disk fan. Its centre is (0,0,1); four
/// neighbours average to (0,0,0). One uniform Taubin iteration with
/// lambda=.5 then mu=-.53 gives centre z=.765 and world displacement .235.
/// The fifth face is a disconnected nearby petal with separate indices.
fn fan_mesh() -> Mesh {
    mesh(
        "fan-and-petal",
        vec![
            [0., 0., 1.],
            [1., 0., 0.],
            [0., 1., 0.],
            [-1., 0., 0.],
            [0., -1., 0.],
            [0.2, 0.2, 0.],
            [0.4, 0.2, 0.],
            [0.2, 0.4, 0.],
        ],
        vec![[0, 1, 2], [0, 2, 3], [0, 3, 4], [0, 4, 1], [5, 6, 7]],
    )
}

fn fan_asset(instanced: bool) -> ModelAsset {
    let mut objects = vec![object("edited", 0, IDENTITY)];
    if instanced {
        let mut shifted = IDENTITY;
        shifted[0][3] = 20.;
        objects.push(object("untouched-instance", 0, shifted));
    }
    asset(vec![fan_mesh()], objects)
}

/// Two four-face fans share only centre index 0. Each fan has its own edge
/// cycle; the centre's face fan is disconnected and must be pinned as a bow-tie.
fn bowtie_asset() -> ModelAsset {
    let mut positions = fan_mesh().positions[..5].to_vec();
    positions.extend([[0.5, 0., 0.], [0., 0.5, 0.], [-0.5, 0., 0.], [0., -0.5, 0.]]);
    asset(
        vec![mesh(
            "bow-tie",
            positions,
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [0, 3, 4],
                [0, 4, 1],
                [0, 5, 6],
                [0, 6, 7],
                [0, 7, 8],
                [0, 8, 5],
            ],
        )],
        vec![object("bow-tie", 0, IDENTITY)],
    )
}

/// Two disconnected components, one triangle each. The nonuniform affine
/// placement maps local (1,1,1) displacement to world (2,3,4) mm. Removing
/// the first component must keep the six stored positions and copy old face
/// one's three authored corner rows to the new face-zero rows exactly.
fn affine_components_asset() -> ModelAsset {
    let transform = [
        [2., 0., 0., 10.],
        [0., 3., 0., 20.],
        [0., 0., 4., 30.],
        [0., 0., 0., 1.],
    ];
    asset(
        vec![mesh(
            "two-components",
            vec![
                [0., 0., 0.],
                [1., 0., 0.],
                [0., 1., 0.],
                [4., 0., 0.],
                [5., 0., 0.],
                [4., 1., 0.],
            ],
            vec![[0, 1, 2], [3, 4, 5]],
        )],
        vec![object("affine", 0, transform)],
    )
}

fn three_components_asset() -> ModelAsset {
    let mut parent = affine_components_asset();
    let mesh = &mut parent.meshes[0];
    mesh.positions
        .extend([[8., 0., 0.], [9., 0., 0.], [8., 1., 0.]]);
    mesh.triangles.push([6, 7, 8]);
    mesh.face_materials.push(Some(0));
    mesh.corner_normals
        .as_mut()
        .unwrap()
        .extend([[0., 0., 1.]; 3]);
    mesh.corner_uv0
        .as_mut()
        .unwrap()
        .extend([[0.75, 0.25], [0.875, 0.25], [0.75, 0.375]]);
    mesh.corner_colours
        .as_mut()
        .unwrap()
        .extend([[0.125, 0.25, 0.5, 1.]; 3]);
    parent
}

/// The east boundary vertex is at z=-10, other ring vertices at z=0 and
/// centre at z=1. Uniform lambda=.5 moves the centre to z=-.75. Face
/// [centre,north,west] has original normal (-1,1,1), new normal
/// (.75,-.75,1), and dot -0.5: the first half-step must refuse foldover.
fn foldover_fan_asset() -> ModelAsset {
    let mut fan = fan_mesh();
    fan.positions[1][2] = -10.;
    fan.triangles.truncate(4);
    fan.face_materials.truncate(4);
    fan.corner_normals.as_mut().unwrap().truncate(12);
    fan.corner_uv0.as_mut().unwrap().truncate(12);
    fan.corner_colours.as_mut().unwrap().truncate(12);
    asset(vec![fan], vec![object("foldover", 0, IDENTITY)])
}

/// Closed outward tetrahedron. Vertex 0 is on the declared bed; the other
/// three have closed fans and no boundary edge. Face 0 uses vertices 0,2,1,
/// so protecting face 0 also pins those three while leaving apex 3 free.
fn tetra_asset() -> ModelAsset {
    asset(
        vec![mesh(
            "tetra",
            vec![[0., 0., 0.], [1., 0., 1.], [0., 1., 1.], [0., 0., 2.]],
            vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
        )],
        vec![object("closed", 0, IDENTITY)],
    )
}

fn bits<const N: usize>(rows: &[[f64; N]]) -> Vec<[u64; N]> {
    rows.iter().map(|row| (*row).map(f64::to_bits)).collect()
}

fn assert_mesh_bytes_eq(actual: &Mesh, expected: &Mesh) {
    assert_eq!(actual.id, expected.id);
    assert_eq!(bits(&actual.positions), bits(&expected.positions));
    assert_eq!(actual.triangles, expected.triangles);
    assert_eq!(
        actual.corner_normals.as_ref().map(|x| bits(x)),
        expected.corner_normals.as_ref().map(|x| bits(x))
    );
    assert_eq!(
        actual.corner_uv0.as_ref().map(|x| bits(x)),
        expected.corner_uv0.as_ref().map(|x| bits(x))
    );
    assert_eq!(
        actual.corner_colours.as_ref().map(|x| bits(x)),
        expected.corner_colours.as_ref().map(|x| bits(x))
    );
    assert_eq!(actual.face_materials, expected.face_materials);
}

fn params(max_displacement_mm: f64, bed_z_mm: f64) -> TaubinParams {
    TaubinParams {
        connectivity: threedp_rs::modeller::select::Connectivity::ExactPosition,
        iterations: 1,
        max_displacement_mm,
        bed_z_mm,
        bed_band_mm: 0.0,
    }
}

fn near(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 1e-12,
        "actual {actual} differs from analytic {expected}"
    );
}

#[test]
fn one_taubin_cycle_moves_only_the_free_fan_centre() {
    let parent = fan_asset(false);
    let parent_snapshot = parent.clone();
    let selected = faces(&parent, &[f(0, 0, 0), f(0, 0, 1), f(0, 0, 2), f(0, 0, 3)]);
    let protected = faces(&parent, &[f(0, 0, 4)]);
    let mut candidate = Candidate::new(&parent, protected, &EditLimits::default()).unwrap();
    let effect = smooth(&mut candidate, &selected, &params(0.3, 0.)).unwrap();

    // The centre's four neighbours average to z=0. Lambda .5: 1 -> .5;
    // mu -.53: .5 -> .5 + (-.53)(0-.5) = .765.
    let after = &candidate.asset().meshes[candidate.asset().objects[0].mesh];
    near(after.positions[0][2], 0.765);
    near(effect.max_world_displacement_mm, 0.235);
    assert_eq!(effect.selected_faces, 4);
    assert_eq!(effect.moved_groups, 1);
    assert_eq!(effect.moved_vertices, 1);
    assert_eq!(effect.intersections, "unchecked");
    assert!(effect.stale_authored_normals > 0);
    for i in 1..parent.meshes[0].positions.len() {
        assert_eq!(
            bits(&after.positions[i..i + 1]),
            bits(&parent.meshes[0].positions[i..i + 1]),
            "boundary or detached-petal position {i} moved"
        );
    }
    assert_eq!(
        after.corner_normals.as_ref().map(|x| bits(x)),
        parent.meshes[0].corner_normals.as_ref().map(|x| bits(x))
    );
    assert_eq!(
        after.corner_uv0.as_ref().map(|x| bits(x)),
        parent.meshes[0].corner_uv0.as_ref().map(|x| bits(x))
    );
    assert_eq!(
        after.corner_colours.as_ref().map(|x| bits(x)),
        parent.meshes[0].corner_colours.as_ref().map(|x| bits(x))
    );
    assert_eq!(after.face_materials, parent.meshes[0].face_materials);
    assert!(effect.pins.get("boundary").copied().unwrap_or(0) > 0);
    assert_eq!(candidate.verify_preservation().unwrap().removed_faces, 0);
    assert_mesh_bytes_eq(&parent.meshes[0], &parent_snapshot.meshes[0]);
}

#[test]
fn closed_fan_pins_bed_and_protected_face_while_other_vertices_move() {
    let parent = tetra_asset();
    let all = faces(&parent, &[f(0, 0, 0), f(0, 0, 1), f(0, 0, 2), f(0, 0, 3)]);
    let mut bed = Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
    let bed_effect = smooth(&mut bed, &all, &params(10., 0.)).unwrap();
    assert!(bed_effect.moved_vertices > 0);
    assert!(bed_effect.pins.get("bed").copied().unwrap_or(0) > 0);
    assert_eq!(
        bits(&bed.asset().meshes[0].positions[..1]),
        bits(&parent.meshes[0].positions[..1])
    );

    let mut protected = Candidate::new(
        &parent,
        faces(&parent, &[f(0, 0, 0)]),
        &EditLimits::default(),
    )
    .unwrap();
    let effect = smooth(&mut protected, &all, &params(10., -10.)).unwrap();
    assert!(effect.moved_vertices > 0);
    assert!(effect.pins.get("protected").copied().unwrap_or(0) > 0);
    let after = &protected.asset().meshes[0];
    for i in 0..3 {
        assert_eq!(
            bits(&after.positions[i..i + 1]),
            bits(&parent.meshes[0].positions[i..i + 1]),
            "protected face vertex {i} moved"
        );
    }
    assert_ne!(
        bits(&after.positions[3..4]),
        bits(&parent.meshes[0].positions[3..4])
    );
    assert_eq!(
        after.corner_uv0.as_ref().map(|x| bits(x)),
        parent.meshes[0].corner_uv0.as_ref().map(|x| bits(x))
    );
    protected.verify_preservation().unwrap();
}

#[test]
fn one_instance_realizes_a_mesh_and_world_mm_limit_uses_affine_scale() {
    let parent = fan_asset(true);
    let selected = faces(&parent, &[f(0, 0, 0), f(0, 0, 1), f(0, 0, 2), f(0, 0, 3)]);
    let mut candidate = Candidate::new(
        &parent,
        faces(&parent, &[f(1, 0, 0)]),
        &EditLimits::default(),
    )
    .unwrap();
    let effect = smooth(&mut candidate, &selected, &params(0.3, 0.)).unwrap();
    let edited_mesh = candidate.asset().objects[0].mesh;
    let original_mesh = candidate.asset().objects[1].mesh;
    assert_ne!(edited_mesh, original_mesh);
    assert_eq!(candidate.asset().meshes.len(), 2);
    assert_eq!(candidate.realized().len(), 1);
    assert_eq!(effect.realized_meshes.len(), 1);
    near(candidate.asset().meshes[edited_mesh].positions[0][2], 0.765);
    assert_mesh_bytes_eq(&candidate.asset().meshes[original_mesh], &parent.meshes[0]);
    candidate.verify_preservation().unwrap();

    let mut scaled = fan_asset(false);
    scaled.objects[0].transform[2][2] = 2.;
    let selected = faces(&scaled, &[f(0, 0, 0), f(0, 0, 1), f(0, 0, 2), f(0, 0, 3)]);
    let mut accepted =
        Candidate::new(&scaled, faces(&scaled, &[]), &EditLimits::default()).unwrap();
    let effect = smooth(&mut accepted, &selected, &params(0.5, 0.)).unwrap();
    near(accepted.asset().meshes[0].positions[0][2], 0.765);
    near(effect.max_world_displacement_mm, 0.47);

    let mut refused = Candidate::new(&scaled, faces(&scaled, &[]), &EditLimits::default()).unwrap();
    let err = smooth(&mut refused, &selected, &params(0.3, 0.)).unwrap_err();
    assert_eq!(err.code, "edit_displacement_exceeded");
    assert!(refused.is_failed());
    assert_mesh_bytes_eq(&scaled.meshes[0], &fan_asset(false).meshes[0]);
}

#[test]
fn bow_tie_protected_overlap_foldover_budget_and_cancel_refuse() {
    let bow = bowtie_asset();
    let all = faces(&bow, &(0..8).map(|face| f(0, 0, face)).collect::<Vec<_>>());
    let mut candidate = Candidate::new(&bow, faces(&bow, &[]), &EditLimits::default()).unwrap();
    let err = smooth(&mut candidate, &all, &params(10., -10.)).unwrap_err();
    assert_eq!(err.code, "edit_no_change");
    assert!(candidate.is_failed());
    assert_mesh_bytes_eq(&bow.meshes[0], &bowtie_asset().meshes[0]);

    let parent = fan_asset(false);
    let selected = faces(&parent, &[f(0, 0, 0), f(0, 0, 1), f(0, 0, 2), f(0, 0, 3)]);
    let mut overlapping = Candidate::new(
        &parent,
        faces(&parent, &[f(0, 0, 0)]),
        &EditLimits::default(),
    )
    .unwrap();
    assert!(smooth(&mut overlapping, &selected, &params(10., -10.)).is_err());
    assert!(overlapping.is_failed());
    assert_mesh_bytes_eq(&parent.meshes[0], &fan_asset(false).meshes[0]);

    let foldover = foldover_fan_asset();
    let foldover_selected = faces(&foldover, &[f(0, 0, 0), f(0, 0, 1), f(0, 0, 2), f(0, 0, 3)]);
    let mut candidate =
        Candidate::new(&foldover, faces(&foldover, &[]), &EditLimits::default()).unwrap();
    let err = smooth(&mut candidate, &foldover_selected, &params(20., -10.)).unwrap_err();
    assert_eq!(err.code, "edit_local_foldover");
    assert!(candidate.is_failed());
    assert_mesh_bytes_eq(&foldover.meshes[0], &foldover_fan_asset().meshes[0]);

    let mut tight = EditLimits::default();
    tight.max_bytes = 1;
    let error = Candidate::new(&parent, faces(&parent, &[]), &tight)
        .err()
        .expect("resident parent/candidate exceed one byte");
    assert_eq!(error.code, "edit_budget_exceeded");
    assert_eq!(error.field.as_deref(), Some("max_bytes"));

    // Admission can succeed and the kernel can still exhaust its declared
    // work budget. A failed candidate cannot be published, and the immutable
    // parent remains byte-exact after the refusal.
    let baseline = Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
    let mut step_limited = EditLimits::default();
    step_limited.max_work_steps = baseline.work().steps() + 1;
    let mut candidate = Candidate::new(&parent, faces(&parent, &[]), &step_limited).unwrap();
    let error = smooth(&mut candidate, &selected, &params(1., 0.)).unwrap_err();
    assert_eq!(error.code, "edit_budget_exceeded");
    assert_eq!(error.field.as_deref(), Some("max_work_steps"));
    assert!(candidate.is_failed());
    assert_eq!(
        candidate
            .into_parts()
            .err()
            .expect("failed candidate refused")
            .code,
        "edit_candidate_failed"
    );
    assert_mesh_bytes_eq(&parent.meshes[0], &fan_asset(false).meshes[0]);

    let cancelled = Arc::new(AtomicBool::new(false));
    let mut limits = EditLimits::default();
    limits.cancellation = Some(cancelled.clone());
    let mut candidate = Candidate::new(&parent, faces(&parent, &[]), &limits).unwrap();
    cancelled.store(true, Ordering::Relaxed);
    let error = smooth(&mut candidate, &selected, &params(1., 0.)).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.exit_code),
        ("edit_cancelled", 130)
    );
    assert!(candidate.is_failed());
}

#[test]
fn face_mapping_removes_parent_identity_and_shifts_only_survivors() {
    let parent = affine_components_asset();
    let mut mapping = FaceMapping::identity(&parent);
    assert_eq!(mapping.try_map(f(0, 0, 0)).unwrap(), Some(f(0, 0, 0)));
    assert_eq!(mapping.try_map(f(0, 0, 1)).unwrap(), Some(f(0, 0, 1)));
    mapping.record_removed(0, &[0]).unwrap();
    assert_eq!(mapping.try_map(f(0, 0, 0)).unwrap(), None);
    assert_eq!(mapping.try_map(f(0, 0, 1)).unwrap(), Some(f(0, 0, 0)));
    assert_eq!(mapping.removed_faces(), 1);
    assert_eq!(
        mapping.try_map(f(0, 0, 2)).unwrap_err().code,
        "edit_mapping_invalid"
    );
}

#[test]
fn complete_component_translation_is_world_affine_and_keeps_other_bytes() {
    let parent = affine_components_asset();
    let untouched = parent.meshes[0].clone();
    let selected = faces(&parent, &[f(0, 0, 0)]);
    let mut candidate =
        Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
    let effect = transform(
        &mut candidate,
        &selected,
        &TransformParams::Translate {
            delta_mm: [2., 3., 4.],
            connectivity: threedp_rs::modeller::select::Connectivity::ExactPosition,
        },
    )
    .unwrap();
    let after = &candidate.asset().meshes[0];
    // The instance linear part is diag(2,3,4), so world (2,3,4)
    // translates this component by local (1,1,1).
    assert_eq!(
        bits(&after.positions[..3]),
        bits(&[[1., 1., 1.], [2., 1., 1.], [1., 2., 1.]])
    );
    assert_eq!(bits(&after.positions[3..]), bits(&untouched.positions[3..]));
    assert_eq!(after.triangles, untouched.triangles);
    assert_eq!(
        after.corner_uv0.as_ref().map(|x| bits(x)),
        untouched.corner_uv0.as_ref().map(|x| bits(x))
    );
    assert_eq!(
        after.corner_normals.as_ref().map(|x| bits(x)),
        untouched.corner_normals.as_ref().map(|x| bits(x))
    );
    assert_eq!(
        after.corner_colours.as_ref().map(|x| bits(x)),
        untouched.corner_colours.as_ref().map(|x| bits(x))
    );
    assert_eq!(
        candidate.asset().objects[0].transform,
        parent.objects[0].transform
    );
    near(effect.max_world_displacement_mm, 29_f64.sqrt());
    candidate.verify_preservation().unwrap();
    assert_mesh_bytes_eq(&parent.meshes[0], &untouched);
}

#[test]
fn whole_object_transform_changes_instance_only_and_place_uses_current_world_bounds() {
    let parent = fan_asset(false);
    let all = faces(
        &parent,
        &(0..5).map(|face| f(0, 0, face)).collect::<Vec<_>>(),
    );
    let mut whole = Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
    transform(
        &mut whole,
        &all,
        &TransformParams::Translate {
            delta_mm: [1., 2., 3.],
            connectivity: threedp_rs::modeller::select::Connectivity::ExactPosition,
        },
    )
    .unwrap();
    assert_mesh_bytes_eq(&whole.asset().meshes[0], &parent.meshes[0]);
    assert_eq!(whole.asset().objects[0].transform[0][3], 1.);
    assert_eq!(whole.asset().objects[0].transform[1][3], 2.);
    assert_eq!(whole.asset().objects[0].transform[2][3], 3.);
    whole.verify_preservation().unwrap();

    let parent = affine_components_asset();
    let selected = faces(&parent, &[f(0, 0, 0)]);
    let mut placed = Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
    transform(
        &mut placed,
        &selected,
        &TransformParams::Translate {
            delta_mm: [2., 3., 4.],
            connectivity: threedp_rs::modeller::select::Connectivity::ExactPosition,
        },
    )
    .unwrap();
    place(
        &mut placed,
        &selected,
        &PlaceParams {
            plane_z_mm: 0.,
            center_xy_mm: Some([0., 0.]),
            connectivity: threedp_rs::modeller::select::Connectivity::ExactPosition,
        },
    )
    .unwrap();
    let m = &placed.asset().meshes[0];
    // After the first edit, CURRENT selected world bounds are
    // [12,14]×[23,26] at Z=34. The target centre/plane still leaves final
    // selected bounds [-1,1]×[-1.5,1.5] at Z=0. Parent-bounds placement fails.
    for (i, expected) in [[-1., -1.5, 0.], [1., -1.5, 0.], [-1., 1.5, 0.]]
        .into_iter()
        .enumerate()
    {
        let p = m.positions[i];
        let world = [10. + 2. * p[0], 20. + 3. * p[1], 30. + 4. * p[2]];
        for axis in 0..3 {
            near(world[axis], expected[axis]);
        }
    }
    assert_eq!(
        bits(&m.positions[3..]),
        bits(&parent.meshes[0].positions[3..])
    );
    placed.verify_preservation().unwrap();
}

#[test]
fn removal_keeps_unused_positions_and_exact_corner_rows_and_stales_removed_faces() {
    let parent = affine_components_asset();
    let selected = faces(&parent, &[f(0, 0, 0)]);
    let mut candidate =
        Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
    let effect = remove_components(
        &mut candidate,
        &selected,
        threedp_rs::modeller::select::Connectivity::ExactPosition,
    )
    .unwrap();
    assert_eq!(effect.removed_faces, 1);
    assert_eq!(candidate.mapping().try_map(f(0, 0, 0)).unwrap(), None);
    assert_eq!(
        candidate.mapping().try_map(f(0, 0, 1)).unwrap(),
        Some(f(0, 0, 0))
    );
    let after = &candidate.asset().meshes[0];
    assert_eq!(bits(&after.positions), bits(&parent.meshes[0].positions));
    assert_eq!(after.triangles, vec![[3, 4, 5]]);
    assert_eq!(
        after.face_materials.as_slice(),
        &parent.meshes[0].face_materials[1..]
    );
    assert_eq!(
        bits(after.corner_normals.as_ref().unwrap()),
        bits(&parent.meshes[0].corner_normals.as_ref().unwrap()[3..6])
    );
    assert_eq!(
        bits(after.corner_uv0.as_ref().unwrap()),
        bits(&parent.meshes[0].corner_uv0.as_ref().unwrap()[3..6])
    );
    assert_eq!(
        bits(after.corner_colours.as_ref().unwrap()),
        bits(&parent.meshes[0].corner_colours.as_ref().unwrap()[3..6])
    );
    candidate.verify_preservation().unwrap();
    let surviving = candidate
        .map_selection(&faces(&parent, &[f(0, 0, 1)]))
        .unwrap();
    assert_eq!(surviving.faces(), &[f(0, 0, 0)]);
    let stale = candidate.map_selection(&selected).unwrap_err();
    assert_eq!(stale.code, "edit_selection_removed");
    assert_mesh_bytes_eq(&parent.meshes[0], &affine_components_asset().meshes[0]);
}

#[test]
fn two_removals_compose_parent_mapping_and_protection_or_partial_patch_refuses() {
    let parent = three_components_asset();
    let mut candidate =
        Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
    remove_components(
        &mut candidate,
        &faces(&parent, &[f(0, 0, 0)]),
        threedp_rs::modeller::select::Connectivity::ExactPosition,
    )
    .unwrap();
    remove_components(
        &mut candidate,
        &faces(&parent, &[f(0, 0, 2)]),
        threedp_rs::modeller::select::Connectivity::ExactPosition,
    )
    .unwrap();
    assert_eq!(candidate.mapping().try_map(f(0, 0, 0)).unwrap(), None);
    assert_eq!(
        candidate.mapping().try_map(f(0, 0, 1)).unwrap(),
        Some(f(0, 0, 0))
    );
    assert_eq!(candidate.mapping().try_map(f(0, 0, 2)).unwrap(), None);
    assert_eq!(candidate.asset().meshes[0].triangles, vec![[3, 4, 5]]);
    assert_eq!(
        bits(&candidate.asset().meshes[0].positions),
        bits(&parent.meshes[0].positions)
    );
    candidate.verify_preservation().unwrap();

    let mut protected = Candidate::new(
        &parent,
        faces(&parent, &[f(0, 0, 0)]),
        &EditLimits::default(),
    )
    .unwrap();
    assert!(
        remove_components(
            &mut protected,
            &faces(&parent, &[f(0, 0, 0)]),
            threedp_rs::modeller::select::Connectivity::ExactPosition,
        )
        .is_err()
    );
    assert!(protected.is_failed());
    assert_mesh_bytes_eq(&parent.meshes[0], &three_components_asset().meshes[0]);

    let attached = fan_asset(false);
    let mut partial =
        Candidate::new(&attached, faces(&attached, &[]), &EditLimits::default()).unwrap();
    let err = transform(
        &mut partial,
        &faces(&attached, &[f(0, 0, 0)]),
        &TransformParams::Translate {
            delta_mm: [0., 0., 1.],
            connectivity: threedp_rs::modeller::select::Connectivity::ExactPosition,
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "edit_invalid");
    assert!(partial.is_failed());
}

#[test]
fn reflected_existing_instance_moves_in_world_frame_but_singular_inverse_refuses() {
    let mut mirrored = affine_components_asset();
    mirrored.objects[0].transform[0][0] = -2.;
    let selected = faces(&mirrored, &[f(0, 0, 0)]);
    let mut candidate =
        Candidate::new(&mirrored, faces(&mirrored, &[]), &EditLimits::default()).unwrap();
    let effect = transform(
        &mut candidate,
        &selected,
        &TransformParams::Translate {
            delta_mm: [2., 3., 4.],
            connectivity: threedp_rs::modeller::select::Connectivity::ExactPosition,
        },
    )
    .unwrap();
    assert_eq!(
        bits(&candidate.asset().meshes[0].positions[..3]),
        bits(&[[-1., 1., 1.], [0., 1., 1.], [-1., 2., 1.]])
    );
    assert_eq!(
        bits(&candidate.asset().meshes[0].positions[3..]),
        bits(&mirrored.meshes[0].positions[3..])
    );
    near(effect.max_world_displacement_mm, 29_f64.sqrt());
    candidate.verify_preservation().unwrap();

    let mut singular = affine_components_asset();
    singular.objects[0].transform[2][2] = 0.;
    let selected = faces(&singular, &[f(0, 0, 0)]);
    let mut candidate =
        Candidate::new(&singular, faces(&singular, &[]), &EditLimits::default()).unwrap();
    let err = transform(
        &mut candidate,
        &selected,
        &TransformParams::Translate {
            delta_mm: [0., 0., 1.],
            connectivity: threedp_rs::modeller::select::Connectivity::ExactPosition,
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "edit_invalid");
    assert!(candidate.is_failed());
}

// The following use actual immutable document, selection and feature stores.
// They are deliberately small CPU-only transaction tests; no CLI or engine is involved.
struct EditTestDirectory(std::path::PathBuf);

impl EditTestDirectory {
    fn new() -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-edit-tests"));
        let path = base.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn document(&self) -> std::path::PathBuf {
        self.0.join("document")
    }
}

impl Drop for EditTestDirectory {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retained failed FM03 edit test at {}", self.0.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn create_edit_document(document: &std::path::Path, asset: &ModelAsset) -> ModelBinding {
    let status = store::create_document(
        document,
        std::path::Path::new("literal-source.stl"),
        b"retained literal source bytes",
        "stl",
        asset,
    )
    .unwrap();
    ModelBinding::from_status(&status).unwrap()
}

fn save_exact_faces(
    document: &std::path::Path,
    binding: &ModelBinding,
    asset: &ModelAsset,
    chosen: &[FaceRef],
) -> SelectionRef {
    let query = Query::Faces {
        faces: chosen.to_vec(),
    };
    let result = select::select(asset, &query, &SelectOptions::default()).unwrap();
    assert_eq!(result.set.faces(), chosen);
    let provenance = QueryProvenance {
        request: serde_json::to_value(&query).unwrap(),
        query_sha256: result.report.query_sha256.clone(),
        bound_selections: vec![],
    };
    select_store::save_selection(
        document,
        binding,
        &result.set,
        provenance,
        &result.report,
        None,
        &SelectionStoreLimits::default(),
    )
    .unwrap()
}

fn translation(id: &str, selection: EditSelection, delta_mm: [f64; 3]) -> NamedOperation {
    NamedOperation {
        id: id.into(),
        selection,
        edit: Operation::Transform {
            parameters: TransformParams::Translate {
                delta_mm,
                connectivity: threedp_rs::modeller::select::Connectivity::ExactPosition,
            },
        },
    }
}

fn edit_request(
    id: &str,
    expected_parent: ModelBinding,
    operations: Vec<NamedOperation>,
) -> EditRequest {
    EditRequest {
        schema: transaction::EDIT_SCHEMA.into(),
        request_id: id.into(),
        expected_parent,
        operations,
        protect: vec![],
        propose: false,
        limits: EditLimits::default(),
        selection_limits: SelectionStoreLimits::default(),
        feature_limits: feature::FeatureLimits::default(),
        publication_limits: Default::default(),
        require: None,
        observation: None,
    }
}

fn manifest_bytes(document: &std::path::Path) -> Vec<u8> {
    std::fs::read(document.join("model.json")).unwrap()
}

#[test]
fn required_intersections_cannot_accept_an_explicitly_unchecked_section() {
    let dir = EditTestDirectory::new();
    let document = dir.document();
    let parent = affine_components_asset();
    let binding = create_edit_document(&document, &parent);
    let both = save_exact_faces(&document, &binding, &parent, &[f(0, 0, 0), f(0, 0, 1)]);
    let before = manifest_bytes(&document);
    let mut request = edit_request(
        "required-intersections",
        binding.clone(),
        vec![translation(
            "translate-object",
            EditSelection::Stored { selection: both },
            [0., 0., 1.],
        )],
    );
    request.require = Some(RequiredChecks {
        checks: vec![check::CheckName::Intersections],
        options: check::CheckOptions {
            intersections: None,
            ..Default::default()
        },
        tolerate: Vec::new(),
    });
    let error = transaction::edit(&document, &request)
        .err()
        .expect("unchecked required intersections must refuse publication");
    assert_eq!(error.code, "edit_postcondition_failed");
    assert_eq!(manifest_bytes(&document), before);
    assert_eq!(
        ModelBinding::from_status(&store::status(&document).unwrap()).unwrap(),
        binding
    );
}

#[test]
fn stored_selection_from_prior_metadata_revision_is_stale_for_edit() {
    let dir = EditTestDirectory::new();
    let document = dir.document();
    let parent = affine_components_asset();
    let original = create_edit_document(&document, &parent);
    let saved = save_exact_faces(&document, &original, &parent, &[f(0, 0, 0)]);
    let metadata = feature::declare_feature(
        &document,
        &original,
        feature::FeatureInput {
            constraints: Vec::new(),
            source_bindings: Vec::new(),
            name: "component".into(),
            selections: vec![saved.id.clone()],
            protect: false,
            description: None,
            kind: None,
        },
        &feature::FeatureLimits::default(),
    )
    .unwrap();
    let before = manifest_bytes(&document);
    let request = edit_request(
        "stale-stored-selection",
        metadata.model.clone(),
        vec![translation(
            "translate-old-selection",
            EditSelection::Stored { selection: saved },
            [2., 0., 0.],
        )],
    );
    let error = transaction::edit(&document, &request)
        .err()
        .expect("stored selection is bound to the old revision");
    assert_eq!(error.code, "edit_selection_stale");
    assert_eq!(manifest_bytes(&document), before);
    assert_eq!(
        ModelBinding::from_status(&store::status(&document).unwrap()).unwrap(),
        metadata.model
    );
}

#[test]
fn feature_selection_uses_exact_name_even_when_name_looks_like_another_feature_id() {
    let dir = EditTestDirectory::new();
    let document = dir.document();
    let parent = affine_components_asset();
    let original = create_edit_document(&document, &parent);
    let first = save_exact_faces(&document, &original, &parent, &[f(0, 0, 0)]);
    let second = save_exact_faces(&document, &original, &parent, &[f(0, 0, 1)]);
    let first_feature = feature::declare_feature(
        &document,
        &original,
        feature::FeatureInput {
            constraints: Vec::new(),
            source_bindings: Vec::new(),
            name: "first component".into(),
            selections: vec![first.id],
            protect: false,
            description: None,
            kind: None,
        },
        &feature::FeatureLimits::default(),
    )
    .unwrap();
    assert_eq!(first_feature.feature.id, "f0001");
    let named_like_id = feature::declare_feature(
        &document,
        &first_feature.model,
        feature::FeatureInput {
            constraints: Vec::new(),
            source_bindings: Vec::new(),
            name: "f0001".into(),
            selections: vec![second.id],
            protect: false,
            description: None,
            kind: None,
        },
        &feature::FeatureLimits::default(),
    )
    .unwrap();
    assert_eq!(named_like_id.feature.id, "f0002");
    let request = edit_request(
        "feature-exact-name",
        named_like_id.model.clone(),
        vec![translation(
            "translate-second",
            EditSelection::Feature {
                name: "f0001".into(),
            },
            [2., 0., 0.],
        )],
    );
    let published = transaction::edit(&document, &request).unwrap();
    assert_eq!(published.current_head, published.resulting);
    let source = &published.effects["operations"][0];
    assert_eq!(source["id"], "translate-second");
    assert_eq!(
        source["source"],
        json!({
            "kind": "feature",
            "model": named_like_id.model,
            "feature_id": "f0002",
            "name": "f0001",
        })
    );
    assert_eq!(source["source_faces"], 1);
    let expected_membership = faces(&parent, &[f(0, 0, 1)]).membership_sha256();
    assert_eq!(
        source["source_membership_sha256"].as_str(),
        Some(expected_membership.as_str())
    );
    let reopened = store::load_document(&document, None, &Default::default()).unwrap();
    assert_eq!(
        bits(&reopened.meshes[0].positions[..3]),
        bits(&parent.meshes[0].positions[..3])
    );
    assert_eq!(
        bits(&reopened.meshes[0].positions[3..6]),
        bits(&[[5., 0., 0.], [6., 0., 0.], [5., 1., 0.]])
    );
}

#[test]
fn failure_in_second_batch_operation_publishes_no_partial_revision() {
    let dir = EditTestDirectory::new();
    let document = dir.document();
    let parent = fan_asset(false);
    let binding = create_edit_document(&document, &parent);
    let all = save_exact_faces(
        &document,
        &binding,
        &parent,
        &(0..5).map(|face| f(0, 0, face)).collect::<Vec<_>>(),
    );
    let attached = save_exact_faces(&document, &binding, &parent, &[f(0, 0, 0)]);
    let before = manifest_bytes(&document);
    let before_revisions = std::fs::read_dir(document.join("revisions"))
        .unwrap()
        .count();
    let request = edit_request(
        "late-batch-refusal",
        binding.clone(),
        vec![
            translation(
                "first-valid",
                EditSelection::Stored { selection: all },
                [0., 0., 1.],
            ),
            translation(
                "second-invalid-attached-patch",
                EditSelection::Stored {
                    selection: attached,
                },
                [0., 0., 1.],
            ),
        ],
    );
    let error = transaction::edit(&document, &request)
        .err()
        .expect("attached partial patch must fail after the first edit");
    assert_eq!(error.code, "edit_invalid");
    assert_eq!(manifest_bytes(&document), before);
    assert_eq!(
        std::fs::read_dir(document.join("revisions"))
            .unwrap()
            .count(),
        before_revisions
    );
    assert_eq!(
        ModelBinding::from_status(&store::status(&document).unwrap()).unwrap(),
        binding
    );
    let reopened = store::load_document(&document, None, &Default::default()).unwrap();
    assert_mesh_bytes_eq(&reopened.meshes[0], &parent.meshes[0]);
    assert_eq!(reopened.objects[0].transform, parent.objects[0].transform);
}
