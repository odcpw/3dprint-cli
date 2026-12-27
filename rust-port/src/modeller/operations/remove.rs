//! Removal of complete face components without vertex compaction.
use super::transform::{complete_components, initial_effect, protected_refusal};
use super::{Candidate, Effect, Work};
use crate::modeller::mesh::{Mesh, ModelError, ModelResult};
use crate::modeller::select::{Connectivity, FaceSet};

/// `removed` contains sorted unique *current* face indices. Caller validates component
/// completeness and protection before this irreversible in-candidate mutation.
fn filter_faces_in_place(mesh: &mut Mesh, removed: &[usize], work: &mut Work) -> ModelResult<()> {
    debug_assert!(removed.windows(2).all(|v| v[0] < v[1]));
    debug_assert!(
        removed
            .last()
            .is_none_or(|&last| last < mesh.triangles.len())
    );

    retain_unremoved(&mut mesh.triangles, removed, 1, work)?;
    retain_unremoved(&mut mesh.face_materials, removed, 1, work)?;
    if let Some(rows) = &mut mesh.corner_normals {
        retain_unremoved(rows, removed, 3, work)?;
    }
    if let Some(rows) = &mut mesh.corner_uv0 {
        retain_unremoved(rows, removed, 3, work)?;
    }
    if let Some(rows) = &mut mesh.corner_colours {
        retain_unremoved(rows, removed, 3, work)?;
    }
    Ok(())
}

/// Stable, allocation-free compaction of a face-aligned buffer. Positions are deliberately
/// excluded: retained references never change and orphan vertices remain in the mesh.
fn retain_unremoved<T: Copy>(
    rows: &mut Vec<T>,
    removed: &[usize],
    stride: usize,
    work: &mut Work,
) -> ModelResult<()> {
    let original_faces = rows.len() / stride;
    let mut read_face = 0;
    let mut write_face = 0;
    for next_removed in removed
        .iter()
        .copied()
        .chain(std::iter::once(original_faces))
    {
        while read_face < next_removed {
            let count = (next_removed - read_face).min(4096);
            work.step((count * stride) as u64)?;
            let start = read_face * stride;
            rows.copy_within(start..start + count * stride, write_face * stride);
            read_face += count;
            write_face += count;
        }
        if next_removed < original_faces {
            work.step(stride as u64)?;
            read_face += 1;
        }
    }
    rows.truncate(write_face * stride);
    Ok(())
}

fn remove_inner(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    connectivity: Connectivity,
) -> ModelResult<Effect> {
    candidate.work.check()?;
    if parent_faces.is_empty() {
        let mut error =
            ModelError::new("edit_invalid", "component removal needs selected faces", 2);
        error.field = Some("faces".into());
        return Err(error);
    }
    protected_refusal(candidate, parent_faces)?;
    let start_steps = candidate.work.steps();
    let start_realized = candidate.realized.len();
    let mapped = candidate.map_selection(parent_faces)?;
    let faces = mapped.faces();
    let mut effect = initial_effect(candidate, "remove_components", faces)?;
    let mut begin = 0;
    while begin < faces.len() {
        let object = faces[begin].object;
        let mut end = begin + 1;
        while end < faces.len() && faces[end].object == object {
            end += 1;
        }
        let mesh_index = candidate.asset.objects[object].mesh;
        let plan = complete_components(
            &candidate.asset.meshes[mesh_index],
            &faces[begin..end],
            connectivity,
            &mut candidate.work,
        )?;
        let count = end - begin;
        let mut current_indices: Vec<usize> = candidate.work.vec(count)?;
        let mut parent_indices: Vec<usize> = candidate.work.vec(count)?;
        for i in begin..end {
            candidate.work.step(1)?;
            current_indices.push(faces[i].face);
            parent_indices.push(parent_faces.faces()[i].face);
        }
        let indices_bytes =
            (count as u64).saturating_mul((2 * std::mem::size_of::<usize>()) as u64);
        // `record_removed` creates a merged vector while the old vector still lives.
        let old_removed = candidate.mapping.objects()[object].removed.capacity();
        let new_removed = candidate.mapping.objects()[object]
            .removed
            .len()
            .saturating_add(count);
        candidate
            .work
            .admit((new_removed as u64).saturating_mul(std::mem::size_of::<usize>() as u64))?;
        candidate.realize_object(object)?;
        let edit_mesh = candidate.asset.objects[object].mesh;
        filter_faces_in_place(
            &mut candidate.asset.meshes[edit_mesh],
            &current_indices,
            &mut candidate.work,
        )?;
        candidate.mapping.record_removed(object, &parent_indices)?;
        candidate
            .work
            .release((old_removed as u64).saturating_mul(std::mem::size_of::<usize>() as u64));
        effect.removed_faces += count as u64;
        effect.objects_total += 1;
        if effect.objects.len() < 64 {
            effect.objects.push(object);
        }
        drop(current_indices);
        drop(parent_indices);
        candidate.work.release(indices_bytes);
        let plan_bytes = plan.resident_bytes;
        drop(plan);
        candidate.work.release(plan_bytes);
        begin = end;
    }
    let realized = &candidate.realized[start_realized..];
    effect.realized_meshes = candidate.work.vec(realized.len())?;
    effect.realized_meshes.extend_from_slice(realized);
    effect.work_steps = candidate.work.steps().saturating_sub(start_steps);
    effect.peak_bytes = candidate.work.peak_bytes();
    candidate.work.release(mapped.allocated_bytes());
    Ok(effect)
}

pub fn remove_components(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    connectivity: Connectivity,
) -> ModelResult<Effect> {
    let result = remove_inner(candidate, parent_faces, connectivity);
    if result.is_err() {
        candidate.failed = true;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::super::EditLimits;
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Material, ModelAsset, ModelObject};
    use crate::modeller::spatial::FaceRef;

    fn asset(two_instances: bool) -> ModelAsset {
        let mesh = attributed_mesh();
        let mut objects = vec![ModelObject {
            id: "a".into(),
            name: "a".into(),
            mesh: 0,
            transform: IDENTITY,
        }];
        if two_instances {
            objects.push(ModelObject {
                id: "b".into(),
                name: "b".into(),
                mesh: 0,
                transform: IDENTITY,
            });
        }
        ModelAsset {
            meshes: vec![mesh],
            objects,
            materials: (0..3)
                .map(|i| Material {
                    name: format!("material-{i}"),
                    definition: serde_json::Value::Null,
                })
                .collect(),
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    fn faces(asset: &ModelAsset, chosen: &[usize]) -> FaceSet {
        FaceSet::from_faces(
            asset,
            chosen.iter().map(|&face| FaceRef {
                object: 0,
                mesh: 0,
                face,
            }),
        )
        .unwrap()
    }

    fn attributed_mesh() -> Mesh {
        Mesh {
            id: "three".into(),
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [10.0, 0.0, 0.0],
                [11.0, 0.0, 0.0],
                [10.0, 1.0, 0.0],
                [20.0, 0.0, 0.0],
                [21.0, 0.0, 0.0],
                [20.0, 1.0, 0.0],
            ],
            triangles: vec![[0, 1, 2], [3, 4, 5], [6, 7, 8]],
            face_materials: vec![Some(0), Some(1), Some(2)],
            corner_normals: Some((0..9).map(|i| [i as f64, 0.0, 1.0]).collect()),
            corner_uv0: Some((0..9).map(|i| [i as f64, 0.5]).collect()),
            corner_colours: Some((0..9).map(|i| [i as f64, 0.0, 0.0, 1.0]).collect()),
        }
    }

    #[test]
    fn removing_middle_face_preserves_order_attribution_and_unused_positions() {
        let mut mesh = attributed_mesh();
        let positions = mesh.positions.clone();
        filter_faces_in_place(
            &mut mesh,
            &[1],
            &mut Work::new(&EditLimits::default()).unwrap(),
        )
        .unwrap();
        assert_eq!(mesh.positions, positions);
        assert_eq!(mesh.triangles, vec![[0, 1, 2], [6, 7, 8]]);
        assert_eq!(mesh.face_materials, vec![Some(0), Some(2)]);
        assert_eq!(
            mesh.corner_normals
                .as_ref()
                .unwrap()
                .iter()
                .map(|v| v[0])
                .collect::<Vec<_>>(),
            vec![0.0, 1.0, 2.0, 6.0, 7.0, 8.0]
        );
        assert_eq!(
            mesh.corner_uv0
                .as_ref()
                .unwrap()
                .iter()
                .map(|v| v[0])
                .collect::<Vec<_>>(),
            vec![0.0, 1.0, 2.0, 6.0, 7.0, 8.0]
        );
        assert_eq!(
            mesh.corner_colours
                .as_ref()
                .unwrap()
                .iter()
                .map(|v| v[0])
                .collect::<Vec<_>>(),
            vec![0.0, 1.0, 2.0, 6.0, 7.0, 8.0]
        );
    }

    #[test]
    fn removes_multiple_runs_without_reindexing_remaining_faces() {
        let mut mesh = attributed_mesh();
        filter_faces_in_place(
            &mut mesh,
            &[0, 2],
            &mut Work::new(&EditLimits::default()).unwrap(),
        )
        .unwrap();
        assert_eq!(mesh.triangles, vec![[3, 4, 5]]);
        assert_eq!(mesh.face_materials, vec![Some(1)]);
        assert_eq!(
            mesh.corner_uv0.unwrap(),
            vec![[3.0, 0.5], [4.0, 0.5], [5.0, 0.5]]
        );
    }

    #[test]
    fn face_filter_observes_work_budget_during_compaction() {
        let mut limits = EditLimits::default();
        limits.max_work_steps = 1;
        let mut work = Work::new(&limits).unwrap();
        let mut mesh = attributed_mesh();
        let error = filter_faces_in_place(&mut mesh, &[1], &mut work).unwrap_err();
        assert_eq!(error.code, "edit_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_work_steps"));
    }

    #[test]
    fn removal_composes_parent_face_mapping_and_keeps_other_instance_byte_exact() {
        let parent = asset(true);
        let mut candidate =
            Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
        let first = remove_components(&mut candidate, &faces(&parent, &[1]), Connectivity::Indexed)
            .unwrap();
        assert_eq!(first.removed_faces, 1);
        assert_ne!(
            candidate.asset.objects[0].mesh,
            candidate.asset.objects[1].mesh
        );
        assert_eq!(candidate.asset.meshes[0], parent.meshes[0]);
        let remaining = candidate.asset.objects[0].mesh;
        assert_eq!(
            candidate.asset.meshes[remaining].triangles,
            vec![[0, 1, 2], [6, 7, 8]]
        );
        assert_eq!(
            candidate
                .mapping
                .map(FaceRef {
                    object: 0,
                    mesh: 0,
                    face: 2
                })
                .unwrap()
                .face,
            1
        );
        assert!(
            candidate
                .mapping
                .map(FaceRef {
                    object: 0,
                    mesh: 0,
                    face: 1
                })
                .is_none()
        );
        let second =
            remove_components(&mut candidate, &faces(&parent, &[0]), Connectivity::Indexed)
                .unwrap();
        assert_eq!(second.removed_faces, 1);
        assert_eq!(candidate.asset.meshes[remaining].triangles, vec![[6, 7, 8]]);
        assert_eq!(
            candidate
                .mapping
                .map(FaceRef {
                    object: 0,
                    mesh: 0,
                    face: 2
                })
                .unwrap()
                .face,
            0
        );
        candidate.verify_preservation().unwrap();
        assert_eq!(
            remove_components(&mut candidate, &faces(&parent, &[1]), Connectivity::Indexed)
                .unwrap_err()
                .code,
            "edit_selection_removed"
        );
    }

    #[test]
    fn protected_removal_refuses_and_marks_candidate_failed() {
        let parent = asset(false);
        let chosen = faces(&parent, &[1]);
        let mut candidate =
            Candidate::new(&parent, chosen.clone(), &EditLimits::default()).unwrap();
        let error =
            remove_components(&mut candidate, &chosen, Connectivity::ExactPosition).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("faces"));
        assert!(candidate.is_failed());
        assert_eq!(candidate.asset.meshes[0], parent.meshes[0]);
    }

    #[test]
    fn exact_position_seam_blocks_partial_component_removal() {
        let mut parent = asset(false);
        parent.meshes[0].positions[3] = [1.0, 0.0, 0.0];
        parent.meshes[0].positions[4] = [0.0, 1.0, 0.0];
        parent.meshes[0].positions[5] = [1.0, 1.0, 0.0];
        let chosen = faces(&parent, &[0]);
        let mut exact =
            Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
        assert_eq!(
            remove_components(&mut exact, &chosen, Connectivity::ExactPosition)
                .unwrap_err()
                .code,
            "edit_invalid"
        );
        assert!(exact.is_failed());
        assert_eq!(exact.asset.meshes[0], parent.meshes[0]);
        let mut indexed =
            Candidate::new(&parent, faces(&parent, &[]), &EditLimits::default()).unwrap();
        assert_eq!(
            remove_components(&mut indexed, &chosen, Connectivity::Indexed)
                .unwrap()
                .removed_faces,
            1
        );
        indexed.verify_preservation().unwrap();
    }
}
