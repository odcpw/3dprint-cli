//! FM08 exact cleanup applied to an FM03 candidate.
//!
//! Sol1's `repair_mesh` is a pure kernel over one mesh. It deletes selected exact-zero-area
//! faces and exact-coordinate duplicates, keeps the position table, and copies surviving rows.
//! Exact cleanup only deletes faces, so this adapter reuses the FM03 removal model (the same
//! as `remove.rs`) instead of a new lineage framework:
//! - a parent-indexed selection is mapped to current faces through the candidate's
//!   `FaceMapping`;
//! - an object whose mesh is shared is realized explicitly, so other instances, protected or
//!   not, keep the original mesh;
//! - removed faces are recorded as removed PARENT face IDs, which then map to nothing. A
//!   duplicate's survivor is an explanation only: no face identity or feature membership is
//!   transferred to it;
//! - `Candidate::verify_preservation` and the caller's required checks still apply.
//!
//! The kernel compares `selected` with protected faces by face index on the mesh it is given.
//! After an earlier removal, current indices differ from parent indices, so the kernel is given
//! current indices and a protected set mapped to current indices; its results are mapped back
//! to parent IDs here.
use super::repair::{RemovedFace, RemovedReason, RepairFaceOrigin, RepairParams, repair_mesh};
use super::transform::{initial_effect, protected_refusal};
use super::{
    Candidate, EditExample, Effect, FACE_BYTES, REALIZED_ID_BYTES, RealizedMesh, Work, budget,
    edit_error, invalid, mesh_resident_bytes, object_span, same_corner_rows,
};
use crate::modeller::mesh::{Mesh, ModelError, ModelResult};
use crate::modeller::select::FaceSet;
use crate::modeller::spatial::FaceRef;
use std::mem::size_of;

pub const REPAIR_OPERATION: &str = "repair_exact_cleanup";
/// `Effect.pins` keys for the removal counts by reason.
pub const PIN_ZERO_AREA: &str = "removed_exact_zero_area";
pub const PIN_DUPLICATE: &str = "removed_exact_duplicate";
pub const PIN_KEPT: &str = "selected_kept_unchanged";
const USIZE_BYTES: u64 = size_of::<usize>() as u64;
/// Admitted per located example before its `kind` and `detail` strings are built. The
/// longest detail is under 100 bytes.
const EXAMPLE_TEXT_BYTES: u64 = 256;
/// Admitted for the three reason pins (map entries and short keys).
const PIN_BYTES: u64 = 1024; // One BTreeMap leaf, its keys and effect labels.

/// The transaction seam, `operations::repair`: exact cleanup of `parent_faces`
/// (parent-indexed, any objects).
///
/// It returns the compact FM03 effect. `removed_faces` is the total, and `pins` holds the
/// counts per reason (`PIN_ZERO_AREA`, `PIN_DUPLICATE`, `PIN_KEPT`). The bounded located
/// diagnostics are in `examples`:
/// - `kind` is "exact_zero_area" or "exact_duplicate";
/// - `parent_face` is the removed parent face, and `face` is `None`;
/// - `detail` names a duplicate's survivor as an explanation only: the removed parent maps to
///   no current face, and nothing is transferred to the survivor.
///
/// A failure marks the candidate failed; the caller then discards it and starts again from the
/// parent.
pub fn repair(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    parameters: &RepairParams,
) -> ModelResult<Effect> {
    let result = repair_inner(candidate, parent_faces, parameters);
    if result.is_err() {
        candidate.failed = true;
    }
    result
}

fn inconsistent(object: usize, message: impl Into<String>) -> ModelError {
    edit_error(
        "edit_preservation_violated",
        "candidate",
        format!("object {object}: exact cleanup result {}", message.into()),
        1,
    )
}

/// The parent face whose current index is `current`, given the parent faces already removed
/// from this object (sorted, unique). It inverts `FaceMapping::try_map` for a surviving face.
///
/// `survivors(p) = p + 1 - #{removed <= p}` counts surviving parent faces in [0, p]; it never
/// decreases. The answer is the smallest p with `survivors(p) = current + 1`, and it lies in
/// [current, current + removed.len()]. A binary search over that range makes O(log R) probes
/// of O(log R) each, and each probe is charged to `work`.
fn parent_of(current: usize, removed: &[usize], work: &mut Work) -> ModelResult<usize> {
    let (mut lo, mut hi) = (current, current + removed.len());
    while lo < hi {
        work.step(1)?;
        let mid = lo + (hi - lo) / 2;
        if mid + 1 - removed.partition_point(|&r| r <= mid) > current {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Ok(lo)
}

/// Phase 1 output for one object; nothing in the candidate has changed yet.
struct Prepared {
    object: usize,
    mesh: Mesh,
    removed_parent: Vec<usize>,
    realize: bool,
    /// Capacity of the object's mapping `removed` list before merging (released after).
    old_mapping_capacity: usize,
}

struct Plan {
    objects: Vec<Prepared>,
    zero_area: u64,
    duplicates: u64,
    kept: u64,
    examples: Vec<EditExample>,
    truncated: bool,
}

fn repair_inner(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    params: &RepairParams,
) -> ModelResult<Effect> {
    candidate.usable()?;
    candidate.work.check()?;
    if parent_faces.is_empty() {
        return Err(invalid("faces", "exact cleanup needs selected faces"));
    }
    protected_refusal(candidate, parent_faces)?;
    let start_steps = candidate.work.steps();
    let start_realized = candidate.realized.len();
    let mapped = candidate.map_selection(parent_faces)?;
    let mapped_bytes = mapped.allocated_bytes();
    // Everything admitted after this mark belongs to this call. Phase 1 does not mutate the
    // candidate, so a phase 1 failure releases exactly that. `allowed` keeps its growth,
    // because the union is still alive.
    let mark = candidate.work.resident_bytes();
    let prepared = initial_effect(candidate, REPAIR_OPERATION, mapped.faces())
        .and_then(|effect| Ok((effect, prepare(candidate, &mapped, params)?)));
    let (mut effect, plan) = match prepared {
        Ok(ok) => ok,
        Err(error) => {
            let extra = candidate.work.resident_bytes().saturating_sub(mark);
            candidate.work.release(extra + mapped_bytes);
            return Err(error);
        }
    };

    // Phase 2: install. Realization bytes and mapping growth were admitted in phase 1.
    let mut removed_total = 0_u64;
    let plan_bytes = (plan.objects.capacity() * size_of::<Prepared>()) as u64;
    for prepared in plan.objects {
        let Prepared {
            object,
            mut mesh,
            removed_parent,
            realize,
            old_mapping_capacity,
        } = prepared;
        let mesh_index = candidate.asset.objects[object].mesh;
        if realize {
            let mut id = format!("{}~object{object}", mesh.id);
            while candidate.asset.meshes.iter().any(|m| m.id == id) {
                id.push('~');
            }
            mesh.id = id;
            candidate
                .asset
                .meshes
                .try_reserve_exact(1)
                .map_err(|_| budget("allocation"))?;
            candidate
                .realized
                .try_reserve_exact(1)
                .map_err(|_| budget("allocation"))?;
            candidate.asset.meshes.push(mesh);
            let to = candidate.asset.meshes.len() - 1;
            candidate.asset.objects[object].mesh = to;
            candidate.mapping.objects[object].current_mesh = to;
            candidate.realized.push(RealizedMesh {
                object,
                from_mesh: mesh_index,
                to_mesh: to,
            });
        } else {
            let old = std::mem::replace(&mut candidate.asset.meshes[mesh_index], mesh);
            let old_bytes = mesh_resident_bytes(&old)?;
            drop(old);
            candidate.work.release(old_bytes);
        }
        candidate.mapping.record_removed(object, &removed_parent)?;
        candidate
            .work
            .release(old_mapping_capacity as u64 * USIZE_BYTES);
        removed_total += removed_parent.len() as u64;
        let removed_bytes = removed_parent.capacity() as u64 * USIZE_BYTES;
        drop(removed_parent);
        candidate.work.release(removed_bytes);
        effect.objects_total += 1;
        if effect.objects.len() < effect.objects.capacity() {
            effect.objects.push(object);
        }
    }
    candidate.work.release(plan_bytes); // the consumed phase 1 container
    effect.removed_faces = removed_total;
    let realized = &candidate.realized[start_realized..];
    effect.realized_meshes = candidate.work.vec(realized.len())?;
    effect.realized_meshes.extend_from_slice(realized);
    effect.examples = plan.examples;
    effect.examples_truncated = plan.truncated;
    effect.pin(PIN_ZERO_AREA, plan.zero_area); // PIN_BYTES admitted in phase 1
    effect.pin(PIN_DUPLICATE, plan.duplicates);
    effect.pin(PIN_KEPT, plan.kept);
    effect.work_steps = candidate.work.steps().saturating_sub(start_steps);
    effect.peak_bytes = candidate.work.peak_bytes();
    drop(mapped);
    candidate.work.release(mapped_bytes);
    Ok(effect)
}

/// Phase 1: run and independently validate the kernel for every selected object, and admit
/// everything phase 2 needs. The candidate asset and mapping are not changed.
fn prepare(
    candidate: &mut Candidate<'_>,
    mapped: &FaceSet,
    params: &RepairParams,
) -> ModelResult<Plan> {
    let faces = mapped.faces();
    let max_examples = candidate.work.limits.max_examples;
    let mut plan = Plan {
        objects: Vec::new(),
        zero_area: 0,
        duplicates: 0,
        kept: 0,
        examples: candidate.work.vec(max_examples)?,
        truncated: false,
    };
    candidate.work.admit(PIN_BYTES)?; // the three reason pins set in phase 2
    // Mesh users, to decide which objects must be realized at their turn (objects are
    // processed in order; the last user of a shared mesh edits it in place).
    let mut users = candidate.work.vec::<usize>(candidate.asset.meshes.len())?;
    users.resize(candidate.asset.meshes.len(), 0);
    for o in &candidate.asset.objects {
        candidate.work.step(1)?;
        users[o.mesh] += 1;
    }
    let groups = faces
        .windows(2)
        .filter(|w| w[0].object != w[1].object)
        .count()
        + 1;
    plan.objects = candidate.work.vec(groups)?;
    let mut begin = 0;
    while begin < faces.len() {
        let object = faces[begin].object;
        let mut end = begin + 1;
        while end < faces.len() && faces[end].object == object {
            end += 1;
        }
        let prepared = prepare_object(candidate, object, &faces[begin..end], params, &mut plan)?;
        let realize = users[candidate.asset.objects[object].mesh] > 1;
        if realize {
            users[candidate.asset.objects[object].mesh] -= 1;
            if candidate.realized.len() + plan.objects.iter().filter(|p| p.realize).count()
                >= candidate.work.limits.max_realized_meshes
            {
                return Err(budget("max_realized_meshes"));
            }
            candidate.work.admit(
                (size_of::<Mesh>() + size_of::<RealizedMesh>()) as u64 + REALIZED_ID_BYTES,
            )?;
        }
        plan.objects.push(Prepared {
            realize,
            ..prepared
        });
        begin = end;
    }
    let users_bytes = users.capacity() as u64 * USIZE_BYTES;
    drop(users);
    candidate.work.release(users_bytes);
    Ok(plan)
}

fn prepare_object(
    candidate: &mut Candidate<'_>,
    object: usize,
    current: &[FaceRef],
    params: &RepairParams,
    plan: &mut Plan,
) -> ModelResult<Prepared> {
    let mesh_index = candidate.asset.objects[object].mesh;
    // Current selected face IDs, for the kernel.
    let mut selected = candidate.work.vec::<u32>(current.len())?;
    for f in current {
        candidate.work.step(1)?;
        selected.push(u32::try_from(f.face).map_err(|_| budget("max_bytes"))?);
    }
    // This object's protected faces, current-indexed as the kernel compares them.
    let span = object_span(candidate.protected.faces(), object);
    let mut protected = candidate.work.vec::<FaceRef>(span.len())?;
    for &f in span {
        candidate.work.step(1)?;
        match candidate.mapping.try_map(f)? {
            Some(c) => protected.push(c),
            None => {
                return Err(inconsistent(
                    object,
                    "found a protected face already removed",
                ));
            }
        }
    }
    let protected_bytes = span.len() as u64 * FACE_BYTES;
    let protected = FaceSet::from_sorted_unique(&candidate.asset, protected)?;
    let result = repair_mesh(
        &candidate.asset.meshes[mesh_index],
        object,
        &selected,
        &protected,
        params,
        &mut candidate.work,
    )?;
    drop(protected);
    candidate.work.release(protected_bytes);

    // Do not trust the kernel: exactly the complement of the removed faces survives, in order,
    // with bit-exact rows, materials, corner attributes and the full position table.
    let source = &candidate.asset.meshes[mesh_index];
    let removed = &result.removed_parent_faces;
    let n = source.triangles.len();
    let out = &result.mesh;
    if result.faces.len() + removed.len() != n
        || out.triangles.len() != result.faces.len()
        || out.id != source.id
        || out.positions.len() != source.positions.len()
    {
        return Err(inconsistent(object, "changes the face or position count"));
    }
    for (i, r) in removed.iter().enumerate() {
        candidate.work.step(1)?;
        if (i > 0 && removed[i - 1].parent >= r.parent)
            || selected.binary_search(&r.parent).is_err()
        {
            return Err(inconsistent(
                object,
                "removes an unselected or unsorted face",
            ));
        }
    }
    for (a, b) in source
        .positions
        .chunks(4096)
        .zip(out.positions.chunks(4096))
    {
        candidate.work.step(a.len() as u64)?;
        if !a
            .iter()
            .zip(b)
            .all(|(p, q)| p.map(f64::to_bits) == q.map(f64::to_bits))
        {
            return Err(inconsistent(object, "changes the position table"));
        }
    }
    let (mut r, mut kept) = (0, 0);
    for face in 0..n {
        candidate.work.step(1)?;
        if r < removed.len() && removed[r].parent as usize == face {
            r += 1;
            continue;
        }
        let exact = matches!(result.faces[kept], RepairFaceOrigin::Unchanged { parent } if parent as usize == face)
            && out.triangles[kept] == source.triangles[face]
            && out.face_materials[kept] == source.face_materials[face]
            && same_corner_rows(source, face, out, kept);
        if !exact {
            return Err(inconsistent(
                object,
                format!("changes surviving face {face}"),
            ));
        }
        kept += 1;
    }

    // Removed faces as PARENT IDs, and located, bounded diagnostics.
    let history = &candidate.mapping.objects[object];
    let (parent_mesh, earlier) = (history.parent_mesh, &history.removed);
    let old_mapping_capacity = earlier.capacity();
    let mut removed_parent = candidate.work.vec::<usize>(removed.len())?;
    let parent_ref = |face: usize| FaceRef {
        object,
        mesh: parent_mesh,
        face,
    };
    for r in removed {
        let parent = parent_of(r.parent as usize, earlier, &mut candidate.work)?;
        removed_parent.push(parent);
        let (reason, survivor) = match r.reason {
            RemovedReason::ExactZeroArea => {
                plan.zero_area += 1;
                ("exact_zero_area", None)
            }
            RemovedReason::ExactDuplicate { survivor } => {
                plan.duplicates += 1;
                if removed
                    .binary_search_by_key(&survivor, |x| x.parent)
                    .is_ok()
                {
                    return Err(inconsistent(object, "names a removed face as survivor"));
                }
                let survivor = parent_of(survivor as usize, earlier, &mut candidate.work)?;
                ("exact_duplicate", Some(survivor))
            }
        };
        if plan.examples.len() < plan.examples.capacity() {
            candidate.work.admit(EXAMPLE_TEXT_BYTES)?;
            plan.examples.push(EditExample {
                kind: reason.into(),
                parent_face: Some(parent_ref(parent)),
                face: None,
                detail: match survivor {
                    Some(s) => format!(
                        "exact duplicate of surviving parent face {s}; explanation only, nothing transferred"
                    ),
                    None => "exact zero area in mesh-local coordinates".into(),
                },
            });
        } else {
            plan.truncated = true;
        }
    }
    plan.kept += (current.len() - removed.len()) as u64;
    // Phase 2 merges the mapping's removed list while the old list still lives.
    candidate
        .work
        .admit((earlier.len() + removed.len()) as u64 * USIZE_BYTES)?;

    // Only the mesh stays charged; the kernel's relation and removal buffers are dropped.
    let transient = result.faces.capacity() * size_of::<RepairFaceOrigin>()
        + result.removed_parent_faces.capacity() * size_of::<RemovedFace>();
    let selected_bytes = selected.capacity() as u64 * size_of::<u32>() as u64;
    drop(selected);
    candidate.work.release(transient as u64 + selected_bytes);
    Ok(Prepared {
        object,
        mesh: result.mesh,
        removed_parent,
        realize: false,
        old_mapping_capacity,
    })
}

#[cfg(test)]
mod tests {
    use super::super::{EditLimits, FaceMapping, remove_components};
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Material, ModelAsset, ModelObject};
    use crate::modeller::select::Connectivity;

    /// Face 0 and face 1 are the same triangle with bit-exact rows (face 1 is an STL-soup copy);
    /// face 2 is exactly collinear; face 3 is separate, with distinct authored corners.
    fn mesh() -> Mesh {
        let t = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
        let positions = vec![
            t[0],
            t[1],
            t[2],
            t[0],
            t[1],
            t[2],
            [0., 0., 0.],
            [1., 0., 0.],
            [2., 0., 0.],
            [5., 5., 0.],
            [6., 5., 0.],
            [5., 6., 0.],
        ];
        let uv = |f: usize| {
            [[0., 0.], [1., 0.], [0., 1.]]
                .map(|u: [f64; 2]| if f == 3 { [u[0] + 0.25, u[1] + 0.5] } else { u })
        };
        Mesh {
            id: "analytic".into(),
            positions,
            triangles: vec![[0, 1, 2], [3, 4, 5], [6, 7, 8], [9, 10, 11]],
            corner_normals: Some(vec![[0., 0., 1.]; 12]),
            corner_uv0: Some((0..4).flat_map(uv).collect()),
            corner_colours: Some(
                (0..12)
                    .map(|c| {
                        if c >= 9 {
                            [0., 1., 0., 1.]
                        } else {
                            [1., 0., 0., 1.]
                        }
                    })
                    .collect(),
            ),
            face_materials: vec![Some(0), Some(0), Some(1), Some(2)],
        }
    }

    fn asset(instances: usize) -> ModelAsset {
        ModelAsset {
            meshes: vec![mesh()],
            objects: (0..instances)
                .map(|i| ModelObject {
                    id: format!("o{i}"),
                    name: format!("o{i}"),
                    mesh: 0,
                    transform: IDENTITY,
                })
                .collect(),
            materials: (0..3)
                .map(|i| Material {
                    name: format!("m{i}"),
                    definition: serde_json::Value::Null,
                })
                .collect(),
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    fn f(object: usize, face: usize) -> FaceRef {
        FaceRef {
            object,
            mesh: 0,
            face,
        }
    }

    fn set(asset: &ModelAsset, faces: &[(usize, usize)]) -> FaceSet {
        FaceSet::from_faces(asset, faces.iter().map(|&(o, face)| f(o, face))).unwrap()
    }

    #[test]
    fn removes_exact_duplicate_and_zero_area_without_transferring_identity() {
        let parent = asset(1);
        let protected = set(&parent, &[(0, 0), (0, 3)]); // the survivor and a neighbour
        let mut candidate = Candidate::new(&parent, protected, &EditLimits::default()).unwrap();
        let effect = repair(
            &mut candidate,
            &set(&parent, &[(0, 1), (0, 2)]),
            &RepairParams::ExactCleanup,
        )
        .unwrap();
        assert_eq!(effect.pins.get(PIN_ZERO_AREA), Some(&1));
        assert_eq!(effect.pins.get(PIN_DUPLICATE), Some(&1));
        assert_eq!(effect.pins.get(PIN_KEPT), None); // zero counts are not pinned
        assert_eq!(effect.operation, REPAIR_OPERATION);
        assert_eq!((effect.selected_faces, effect.removed_faces), (2, 2));
        assert!(effect.realized_meshes.is_empty() && !effect.examples_truncated);
        let located: Vec<_> = effect
            .examples
            .iter()
            .map(|e| (e.kind.as_str(), e.parent_face, e.face))
            .collect();
        assert_eq!(
            located,
            vec![
                ("exact_duplicate", Some(f(0, 1)), None),
                ("exact_zero_area", Some(f(0, 2)), None)
            ]
        );
        assert!(
            effect.examples[0]
                .detail
                .contains("surviving parent face 0")
        );
        let edited = &candidate.asset.meshes[0];
        assert_eq!(edited.positions, parent.meshes[0].positions); // no vertex compaction
        assert_eq!(edited.triangles, vec![[0, 1, 2], [9, 10, 11]]);
        assert_eq!(edited.face_materials, vec![Some(0), Some(2)]);
        assert_eq!(
            edited.corner_uv0.as_ref().unwrap()[3..],
            parent.meshes[0].corner_uv0.as_ref().unwrap()[9..]
        );
        // Removed parents map to nothing; the survivor keeps only its own identity.
        assert_eq!(candidate.mapping.map(f(0, 1)), None);
        assert_eq!(candidate.mapping.map(f(0, 2)), None);
        assert_eq!(candidate.mapping.map(f(0, 0)), Some(f(0, 0)));
        assert_eq!(candidate.mapping.map(f(0, 3)), Some(f(0, 1)));
        assert_eq!(candidate.verify_preservation().unwrap().removed_faces, 2);
    }

    #[test]
    fn shared_mesh_is_realized_and_protected_other_instance_stays_exact() {
        let parent = asset(2);
        // Instance 1's copy of the duplicate is protected; instance 0's copy is cleaned.
        let protected = set(&parent, &[(1, 1)]);
        let mut candidate = Candidate::new(&parent, protected, &EditLimits::default()).unwrap();
        let effect = repair(
            &mut candidate,
            &set(&parent, &[(0, 1), (0, 2)]),
            &RepairParams::ExactCleanup,
        )
        .unwrap();
        assert_eq!(
            effect.realized_meshes,
            vec![RealizedMesh {
                object: 0,
                from_mesh: 0,
                to_mesh: 1
            }]
        );
        assert_eq!(candidate.asset.objects[0].mesh, 1);
        assert_eq!(candidate.asset.objects[1].mesh, 0);
        assert_eq!(candidate.asset.meshes[0], parent.meshes[0]); // instance 1 untouched
        assert_eq!(candidate.asset.meshes[1].id, "analytic~object0");
        assert_eq!(
            candidate.asset.meshes[1].triangles,
            vec![[0, 1, 2], [9, 10, 11]]
        );
        assert_eq!(candidate.mapping.map(f(1, 1)), Some(f(1, 1)));
        assert_eq!(candidate.mapping.map(f(0, 1)), None);
        candidate.verify_preservation().unwrap();

        // Selecting the protected copy itself refuses before any change.
        let protected = set(&parent, &[(1, 1)]);
        let mut refused = Candidate::new(&parent, protected, &EditLimits::default()).unwrap();
        let error = repair(
            &mut refused,
            &set(&parent, &[(1, 1)]),
            &RepairParams::ExactCleanup,
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("faces"));
        assert!(refused.is_failed());
        assert_eq!(refused.asset.meshes, parent.meshes);
    }

    #[test]
    fn both_users_of_a_shared_mesh_in_one_request() {
        // Object 0 is realized at its turn; object 1, then the last user, edits mesh 0 in place.
        let parent = asset(2);
        let mut candidate =
            Candidate::new(&parent, set(&parent, &[]), &EditLimits::default()).unwrap();
        let effect = repair(
            &mut candidate,
            &set(&parent, &[(0, 2), (1, 1), (1, 2)]),
            &RepairParams::ExactCleanup,
        )
        .unwrap();
        assert_eq!((effect.objects_total, effect.removed_faces), (2, 3));
        assert_eq!(effect.realized_meshes.len(), 1);
        assert_eq!(
            (
                candidate.asset.objects[0].mesh,
                candidate.asset.objects[1].mesh
            ),
            (1, 0)
        );
        assert_eq!(
            candidate.asset.meshes[1].triangles,
            vec![[0, 1, 2], [3, 4, 5], [9, 10, 11]]
        );
        assert_eq!(
            candidate.asset.meshes[0].triangles,
            vec![[0, 1, 2], [9, 10, 11]]
        );
        assert_eq!(candidate.mapping.objects()[0].removed, vec![2]);
        assert_eq!(candidate.mapping.objects()[1].removed, vec![1, 2]);
        assert_eq!(
            candidate.mapping.map(f(0, 1)),
            Some(FaceRef {
                object: 0,
                mesh: 1,
                face: 1
            })
        );
        assert_eq!(candidate.verify_preservation().unwrap().removed_faces, 3);
    }

    #[test]
    fn earlier_removal_maps_current_indices_back_to_parent_ids() {
        let parent = asset(1);
        let none = set(&parent, &[]);
        let mut candidate = Candidate::new(&parent, none, &EditLimits::default()).unwrap();
        remove_components(
            &mut candidate,
            &set(&parent, &[(0, 0)]),
            Connectivity::Indexed,
        )
        .unwrap();
        // Current faces are parent [1, 2, 3]; parent face 2 is current face 1.
        let effect = repair(
            &mut candidate,
            &set(&parent, &[(0, 2)]),
            &RepairParams::ExactCleanup,
        )
        .unwrap();
        assert_eq!(effect.examples[0].parent_face, Some(f(0, 2)));
        assert_eq!(candidate.mapping.objects()[0].removed, vec![0, 2]);
        assert_eq!(candidate.mapping.map(f(0, 1)), Some(f(0, 0)));
        assert_eq!(candidate.mapping.map(f(0, 3)), Some(f(0, 1)));
        assert_eq!(
            candidate.asset.meshes[0].triangles,
            vec![[3, 4, 5], [9, 10, 11]]
        );
        candidate.verify_preservation().unwrap();

        // A face removed by the earlier operation cannot be selected again.
        let mut again = Candidate::new(&parent, set(&parent, &[]), &EditLimits::default()).unwrap();
        remove_components(&mut again, &set(&parent, &[(0, 0)]), Connectivity::Indexed).unwrap();
        let error = repair(
            &mut again,
            &set(&parent, &[(0, 0)]),
            &RepairParams::ExactCleanup,
        )
        .unwrap_err();
        assert_eq!(error.code, "edit_selection_removed");
        assert!(again.is_failed());

        // With its twin removed, face 1 is no longer a duplicate: nothing is removed.
        let mut lone = Candidate::new(&parent, set(&parent, &[]), &EditLimits::default()).unwrap();
        remove_components(&mut lone, &set(&parent, &[(0, 0)]), Connectivity::Indexed).unwrap();
        let error = repair(
            &mut lone,
            &set(&parent, &[(0, 1)]),
            &RepairParams::ExactCleanup,
        )
        .unwrap_err();
        assert_eq!(error.code, "edit_repair_no_effect");
        assert!(lone.is_failed());
    }

    #[test]
    fn kernel_budget_failure_leaves_the_asset_and_releases_every_transient() {
        let parent = asset(2);
        let mut candidate =
            Candidate::new(&parent, set(&parent, &[]), &EditLimits::default()).unwrap();
        let before = candidate.work.resident_bytes();
        // Room for the selection checks and mapping, not for the kernel's scan.
        candidate.work.limits.max_work_steps = candidate.work.steps() + 2 + 4096 + 2 + 8;
        let error = repair(
            &mut candidate,
            &set(&parent, &[(0, 1), (0, 2)]),
            &RepairParams::ExactCleanup,
        )
        .unwrap_err();
        assert_eq!(error.code, "edit_budget_exceeded");
        assert!(candidate.is_failed());
        assert_eq!(candidate.asset.meshes, parent.meshes);
        assert_eq!(candidate.asset.objects, parent.objects);
        assert!(candidate.realized.is_empty() && candidate.mapping.is_identity());
        // Only the still-live `allowed` union growth remains charged.
        assert_eq!(
            candidate.work.resident_bytes(),
            before + candidate.allowed.allocated_bytes()
        );
        assert_eq!(
            repair(
                &mut candidate,
                &set(&parent, &[(0, 1)]),
                &RepairParams::ExactCleanup
            )
            .unwrap_err()
            .code,
            "edit_candidate_failed"
        );
    }

    #[test]
    fn parent_of_inverts_face_mapping_try_map_with_bounded_charged_probes() {
        // Scattered removals and a long leading run (the worst case for a fixed-point walk).
        let mut removed: Vec<usize> = (0..1000).collect();
        removed.extend([1002, 1003, 1007]);
        let faces = 1010;
        let mut mapping = FaceMapping::identity(&asset(1));
        mapping.objects[0].parent_faces = faces;
        mapping.objects[0].removed = removed.clone();
        let mut work = Work::new(&EditLimits::default()).unwrap();
        for p in (0..faces).filter(|p| removed.binary_search(p).is_err()) {
            let current = mapping.try_map(f(0, p)).unwrap().unwrap().face;
            let before = work.steps();
            assert_eq!(parent_of(current, &removed, &mut work).unwrap(), p);
            // At most ceil(log2(removed.len() + 1)) probes, each charged.
            assert!(work.steps() - before <= 11, "{}", work.steps() - before);
        }
        let mut limits = EditLimits::default();
        limits.max_work_steps = 1;
        let mut tight = Work::new(&limits).unwrap();
        tight.step(1).unwrap();
        assert_eq!(
            parent_of(0, &removed, &mut tight).unwrap_err().code,
            "edit_budget_exceeded"
        );
    }
}
