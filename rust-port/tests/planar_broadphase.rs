//! Production importer regressions for spatial pruning. Constructed software
//! solids exercise work bounds and strict topology, not physical qualification.
use std::{collections::BTreeSet, fs, path::PathBuf};
use threedp_rs::{evidence, manufacturing as m, planar as p};

type Triangle = [[f64; 3]; 3];
struct Input(PathBuf);
impl Input {
    fn new(triangles: &[Triangle]) -> Self {
        let path =
            std::env::temp_dir().join(format!("fs04-broadphase-{}.stl", uuid::Uuid::new_v4()));
        let mut bytes = vec![0_u8; 80];
        bytes.extend_from_slice(&(triangles.len() as u32).to_le_bytes());
        for t in triangles {
            bytes.extend_from_slice(&[0_u8; 12]);
            for value in t.iter().flatten() {
                bytes.extend_from_slice(&(*value as f32).to_le_bytes());
            }
            bytes.extend_from_slice(&[0_u8; 2]);
        }
        fs::write(&path, bytes).unwrap();
        Self(path)
    }
    fn object(&self) -> m::ManufacturingObject {
        m::ManufacturingObject {
            id: "spatial-fixture".into(),
            instance_id: "instance-1".into(),
            role: m::ObjectRole::FinishedModel,
            material_id: "software-material".into(),
            pin_contacts: vec![],
            geometry: m::Geometry {
                artifact: evidence::artifact(&self.0).unwrap(),
                units: "mm".into(),
                source_to_part: m::IDENTITY,
                part_to_plate: m::IDENTITY,
            },
        }
    }
}
impl Drop for Input {
    fn drop(&mut self) {
        fs::remove_file(&self.0).unwrap();
    }
}
fn resources() -> m::ResourceBudget {
    m::ResourceBudget {
        memory_bytes: 64 * 1024 * 1024,
        wall_time_seconds: 30,
        max_candidates: 1,
        max_input_bytes: 4 * 1024 * 1024,
    }
}
fn cube(lo: [f64; 3], hi: [f64; 3]) -> Vec<Triangle> {
    let [x, y, z] = lo;
    let [u, v, w] = hi;
    let vertices = [
        [x, y, z],
        [u, y, z],
        [u, v, z],
        [x, v, z],
        [x, y, w],
        [u, y, w],
        [u, v, w],
        [x, v, w],
    ];
    let mut result = vec![];
    for [a, b, c, d] in [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [1, 2, 6, 5],
        [2, 3, 7, 6],
        [3, 0, 4, 7],
    ] {
        result.extend([
            [vertices[a], vertices[b], vertices[c]],
            [vertices[a], vertices[c], vertices[d]],
        ]);
    }
    result
}

#[test]
fn dense_flat_grid_loads_with_linear_scale_work_allowance_in_every_axis() {
    // 1,024 disjoint cubes, 12,288 source faces. In the original orientation
    // 10,240 faces start at X=0 and 8,192 span the entire common X interval:
    // the old X-only scan charges >70 million pairs before Y/Z rejection.
    // 256 work units per face allows bounded construction/traversal, not that
    // all-pairs scan. No timing assertion.
    let mut original = vec![];
    for y in 0..32 {
        for z in 0..32 {
            original.extend(cube(
                [0., 3. * y as f64, 3. * z as f64],
                [1., 3. * y as f64 + 1., 3. * z as f64 + 1.],
            ));
        }
    }
    for axis in 0..3 {
        let mut triangles = original
            .iter()
            .map(|t| t.map(|v| std::array::from_fn(|k| v[(k + axis) % 3])))
            .collect::<Vec<_>>();
        if axis == 1 {
            triangles.reverse();
        }
        let input = Input::new(&triangles);
        let mut budget =
            p::WorkBudget::with_work_limit(&resources(), 256 * triangles.len() as u64).unwrap();
        let mesh = p::load_object(
            &input.object(),
            &[],
            &p::AccuracyPolicy::default(),
            &mut budget,
        )
        .unwrap();
        assert_eq!(mesh.triangles().len(), 12_288);
        assert_eq!(mesh.vertices().len(), 8_192);
        assert_eq!(
            mesh.component_ids()
                .iter()
                .copied()
                .collect::<BTreeSet<_>>()
                .len(),
            1_024
        );
        assert_eq!(
            evidence::digest(&input.0).unwrap(),
            mesh.object.geometry.artifact.sha256
        );
    }
}

#[test]
fn crossing_and_coplanar_contacts_are_not_pruned_as_disjoint() {
    let original = cube([0., 0., 0.], [2., 2., 2.]);
    for other in [
        cube([1., 1., 1.], [3., 3., 3.]), // proper crossing through a face
        cube([2., 0.5, 0.5], [3., 1.5, 1.5]), // zero-thickness coplanar box overlap
        cube([2., 0.5, 2.], [3., 1.5, 3.]), // edge contact with no identical source vertices
    ] {
        for reversed in [false, true] {
            let mut triangles = original.clone();
            triangles.extend(other.clone());
            if reversed {
                triangles.reverse();
            }
            let input = Input::new(&triangles);
            let error = p::load_object(
                &input.object(),
                &[],
                &p::AccuracyPolicy::default(),
                &mut p::WorkBudget::new(&resources()).unwrap(),
            )
            .unwrap_err();
            assert_eq!(error.code, "self_intersection", "{error:?}");
            assert_eq!(error.object_id.as_deref(), Some("spatial-fixture"));
            assert_eq!(error.faces.len(), 2);
            assert_ne!(error.faces[0], error.faces[1]);
            assert!(error.faces.iter().all(|&face| face < 24));
        }
    }
}

#[test]
fn separated_submicron_gap_remains_separate_without_implicit_joining() {
    let mut triangles = cube([0., 0., 0.], [1., 1., 1.]);
    let adjacent = f64::from(f32::from_bits(1_f32.to_bits() + 1));
    triangles.extend(cube([adjacent, 0., 0.], [2., 1., 1.]));
    let input = Input::new(&triangles);
    let mesh = p::load_object(
        &input.object(),
        &[],
        &p::AccuracyPolicy::default(),
        &mut p::WorkBudget::new(&resources()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        mesh.component_ids()
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .len(),
        2
    );
    assert!(mesh.vertices().iter().any(|v| v[0] == adjacent));
    assert!(mesh.vertices().iter().any(|v| v[0] == 1.));
}
