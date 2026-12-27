//! FM08 local topology repair candidate.
//!
//! A pure repair kernel runs once on one object's ORIGINAL parent mesh. For the retained
//! gift-finished asset, that is the batch of three collinear-seam stitches plus the approved
//! flap removal. Every output face relates to an original parent face: `Unchanged` with exact
//! rows and corners, or `Split` with a corner trace. Approved removals have no output. The
//! result is installed through the same kernel-independent path as an FM06 cut
//! (`cut_candidate::install_local`), so membership, protection, shared-mesh realization and
//! lineage input are identical. No `CutReport` is involved, and no generated face is accepted.
//!
//! This establishes only exact relations to the parent for the declared change set. Topology,
//! intersections and every other required check stay with the transaction's mandatory
//! all-eight world checks.
use super::cut_candidate::{
    Counts, CutCandidateSummary, CutMembershipMap, Kind, LocalOutput, install_local, placement,
    refused_by, validate_set_by,
};
use super::mesh::{Mesh, ModelAsset, ModelResult};
use super::operations::{FaceOrigin, SplitCornerTrace, Work, asset_resident_bytes};
use super::select::FaceSet;
use super::spatial::FaceRef;

pub(crate) const REPAIR: Kind = Kind {
    code: "edit_repair_refused",
    field: "repair",
    noun: "Repair",
};

/// Owned output for root's lineage (`transaction_cut::build_topology`, method `ExactRepair`),
/// feature carry, the all-eight world recheck and publication.
pub struct RepairCandidate {
    pub asset: ModelAsset,
    pub mapping: CutMembershipMap,
    pub faces: Vec<FaceOrigin>,
    pub split_corners: Vec<SplitCornerTrace>,
    pub summary: CutCandidateSummary,
}

/// Prepare one local repair without mutating or publishing the parent.
///
/// This is crate-internal. There is no public way to approve an arbitrary removal. For
/// `RepairParams::LocalStitch { stitches, flaps, protected_edges }`, the transaction derives
/// both sets from the request and never takes them as caller IDs:
/// - `removed` = every `stitch.degenerate` ∪ `flaps`;
/// - `selected` = `removed` ∪ every `stitch.host`.
///
/// The kernel validates each stitch site and each flap by exact incidence (it invokes the
/// flap validator), and derives protected edge coordinates from verified parent face/edge
/// references. This function then checks the kernel's output against those derived sets
/// exactly:
/// - `selected`: every parent face the repair removes or splits, on ONE object. Nothing else
///   may change;
/// - `removed`: exactly the parent faces without output (⊆ `selected`);
/// - `kernel`: a pure kernel on the object's original parent mesh. It admits its own output
///   buffers to `work`, including the output mesh ID, and returns relations indexed by
///   original parent faces.
///
/// `work` accounts for the already-live parent and the borrowed sets, as `prepare_cut` does.
pub(crate) fn prepare_repair(
    parent: &ModelAsset,
    selected: &FaceSet,
    removed: &FaceSet,
    protected: &FaceSet,
    kernel: impl FnOnce(&Mesh, &mut Work) -> ModelResult<LocalOutput>,
    work: &mut Work,
) -> ModelResult<RepairCandidate> {
    work.check()?;
    let parent_bytes = asset_resident_bytes(parent)?;
    work.admit(parent_bytes)?;
    work.admit(selected.allocated_bytes())?;
    work.admit(removed.allocated_bytes())?;
    work.admit(protected.allocated_bytes())?;
    validate_set_by(REPAIR, parent, selected, "selected", work)?;
    validate_set_by(REPAIR, parent, removed, "removed", work)?;
    validate_set_by(REPAIR, parent, protected, "protected", work)?;
    let (Some(&first), Some(&last)) = (selected.faces().first(), selected.faces().last()) else {
        return Err(refused_by(
            REPAIR,
            "selected",
            "A repair requires its approved parent faces",
        ));
    };
    if first.object != last.object {
        return Err(refused_by(
            REPAIR,
            "selected",
            "A local repair changes exactly one object; split the request per object",
        ));
    }
    for &face in removed.faces() {
        work.step(1)?;
        if !selected.contains(face) {
            return Err(refused_by(
                REPAIR,
                "removed",
                format!("Approved removal {face:?} is not in the approved change set"),
            ));
        }
    }
    let (object_index, parent_mesh_index) = (first.object, first.mesh);
    let place = placement(parent, object_index, parent_mesh_index, work)?;
    let output = kernel(&parent.meshes[parent_mesh_index], work)?;
    let installed = install_local(
        REPAIR,
        parent,
        protected,
        object_index,
        parent_mesh_index,
        place,
        parent_bytes,
        output,
        |counts, class, work| approved_exactly(counts, class, selected, removed, first, work),
        work,
    )?;
    Ok(RepairCandidate {
        asset: installed.asset,
        mapping: installed.mapping,
        faces: installed.faces,
        split_corners: installed.split_corners,
        summary: installed.summary,
    })
}

/// The kernel changed exactly the approved set:
/// - no generated face;
/// - the parent faces without output are exactly `removed`;
/// - every split parent is approved;
/// - no approved face survives unchanged.
fn approved_exactly(
    counts: &Counts,
    class: &[u8],
    selected: &FaceSet,
    removed: &FaceSet,
    first: FaceRef,
    work: &mut Work,
) -> ModelResult<()> {
    if counts.generated != 0 {
        return Err(refused_by(
            REPAIR,
            "repair.faces",
            format!(
                "Repair output has {} generated faces; only exact removal and split are accepted",
                counts.generated
            ),
        ));
    }
    // Every approved removal has no output, and the counts agree, so the sets are equal.
    for &face in removed.faces() {
        work.step(1)?;
        if class[face.face] != 0 {
            return Err(refused_by(
                REPAIR,
                "removed",
                format!(
                    "Approved removal parent face {} still has output",
                    face.face
                ),
            ));
        }
    }
    if counts.removed != removed.len() as u64 {
        return Err(refused_by(
            REPAIR,
            "removed",
            format!(
                "Repair removed {} parent faces; exactly {} were approved",
                counts.removed,
                removed.len()
            ),
        ));
    }
    for &face in selected.faces() {
        work.step(1)?;
        if class[face.face] == 1 {
            return Err(refused_by(
                REPAIR,
                "selected",
                format!(
                    "Approved parent face {} is unchanged; the approved set must be exactly what changes",
                    face.face
                ),
            ));
        }
    }
    // Split parents outside the approved set, in bounded chunks.
    for (start, chunk) in (0..).step_by(4096).zip(class.chunks(4096)) {
        work.step(chunk.len() as u64)?;
        for (offset, &state) in chunk.iter().enumerate() {
            let index = start + offset;
            if state == 2
                && !selected.contains(FaceRef {
                    face: index,
                    ..first
                })
            {
                return Err(refused_by(
                    REPAIR,
                    "selected",
                    format!("Repair split parent face {index}, which was not approved"),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::feature::edit_carry::MembershipMap;
    use crate::modeller::mesh::{IDENTITY, ModelError, ModelObject};
    use crate::modeller::operations::EditLimits;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    // A local seam of the retained kind:
    // - face 1 is a collinear zero-area A-B-C face on the host's long edge A-C;
    // - face 0 is the host (A, C, D);
    // - faces 2 and 3 are its short-edge neighbours;
    // - face 4 is a surplus flap;
    // - face 5 is a separate protected face.
    // The kernel splits the host at B and removes faces 1 and 4.
    const A: [f64; 3] = [0.0, 0.0, 0.0];
    const C: [f64; 3] = [2.0, 0.0, 0.0];
    const B: [f64; 3] = [0.5, 0.0, 0.0]; // t = 3/4 from C toward A, exact in binary
    const D: [f64; 3] = [1.0, 1.0, 0.0];
    const E: [f64; 3] = [1.0, -1.0, 0.0];

    fn parent(instances: usize) -> ModelAsset {
        let positions = vec![
            A,
            C,
            D, // 0 host: A C D
            A,
            B,
            C, // 1 degenerate
            A,
            E,
            B, // 2
            B,
            E,
            C, // 3
            [5.0, 5.0, 0.0],
            [6.0, 5.0, 0.0],
            [5.0, 6.0, 0.0], // 4 flap
            [9.0, 9.0, 0.0],
            [10.0, 9.0, 0.0],
            [9.0, 10.0, 0.0], // 5 protected
        ];
        let triangles = (0..6_u32).map(|f| [3 * f, 3 * f + 1, 3 * f + 2]).collect();
        let mesh = Mesh {
            id: "gift".into(),
            positions,
            triangles,
            corner_normals: Some(vec![[0.0, 0.0, 1.0]; 18]),
            corner_uv0: Some((0..18).map(|i| [i as f64 / 32.0, 0.25]).collect()),
            corner_colours: None,
            face_materials: vec![Some(0), Some(0), Some(0), Some(0), Some(1), Some(2)],
        };
        ModelAsset {
            meshes: vec![mesh],
            objects: (0..instances)
                .map(|i| ModelObject {
                    id: format!("o{i}"),
                    name: format!("o{i}"),
                    mesh: 0,
                    transform: IDENTITY,
                })
                .collect(),
            materials: vec![],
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

    fn set(asset: &ModelAsset, faces: &[FaceRef]) -> FaceSet {
        FaceSet::from_faces(asset, faces.iter().copied()).unwrap()
    }

    /// A hand-built exact stitch output, admitted like a kernel's. `edit` may corrupt it.
    fn stitch(
        mesh: &Mesh,
        work: &mut Work,
        edit: impl FnOnce(&mut LocalOutput),
    ) -> ModelResult<LocalOutput> {
        let b = 4; // B's existing position index in face 1
        let mut out = LocalOutput {
            mesh: Mesh {
                id: mesh.id.clone(),
                positions: mesh.positions.clone(),
                triangles: vec![[0, b, 2], [b, 1, 2]],
                corner_normals: Some(vec![[0.0, 0.0, 1.0]; 6]),
                corner_uv0: Some(vec![[0.0, 0.25]; 6]),
                corner_colours: None,
                face_materials: vec![Some(0), Some(0)],
            },
            faces: vec![
                FaceOrigin::Split { parent: 0 },
                FaceOrigin::Split { parent: 0 },
            ],
            split_corners: vec![
                SplitCornerTrace {
                    face: 0,
                    weights: [[1.0, 0.0, 0.0], [0.25, 0.75, 0.0], [0.0, 0.0, 1.0]],
                },
                SplitCornerTrace {
                    face: 1,
                    weights: [[0.25, 0.75, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                },
            ],
        };
        for parent_face in [2, 3, 5] {
            out.mesh.triangles.push(mesh.triangles[parent_face]);
            out.mesh
                .face_materials
                .push(mesh.face_materials[parent_face]);
            let rows = parent_face * 3..parent_face * 3 + 3;
            out.mesh
                .corner_normals
                .as_mut()
                .unwrap()
                .extend_from_slice(&mesh.corner_normals.as_ref().unwrap()[rows.clone()]);
            out.mesh
                .corner_uv0
                .as_mut()
                .unwrap()
                .extend_from_slice(&mesh.corner_uv0.as_ref().unwrap()[rows]);
            out.faces.push(FaceOrigin::Unchanged {
                parent: parent_face as u32,
            });
        }
        edit(&mut out);
        work.admit(4096)?; // the fixture's output buffers, as a kernel admits its own
        Ok(out)
    }

    fn prepare(
        asset: &ModelAsset,
        object: usize,
        protected: &[FaceRef],
        edit: impl FnOnce(&mut LocalOutput),
    ) -> ModelResult<RepairCandidate> {
        let selected = set(asset, &[f(object, 0), f(object, 1), f(object, 4)]);
        let removed = set(asset, &[f(object, 1), f(object, 4)]);
        let mut work = Work::new(&EditLimits::default()).unwrap();
        prepare_repair(
            asset,
            &selected,
            &removed,
            &set(asset, protected),
            |mesh, work| stitch(mesh, work, edit),
            &mut work,
        )
    }

    fn refused(result: ModelResult<RepairCandidate>, field: &str, text: &str) -> ModelError {
        let error = result.err().expect("refusal");
        assert_eq!(error.code, "edit_repair_refused", "{error:?}");
        assert_eq!(error.field.as_deref(), Some(field), "{error:?}");
        assert!(error.message.contains(text), "{error:?}");
        error
    }

    #[test]
    fn exact_split_and_approved_removals_install_with_direct_survivors_only() {
        let asset = parent(1);
        let candidate = prepare(&asset, 0, &[f(0, 5)], |_| {}).unwrap();
        let s = &candidate.summary;
        assert_eq!(
            (
                s.unchanged_faces,
                s.split_parent_faces,
                s.split_output_faces,
                s.removed_parent_faces,
                s.generated_faces
            ),
            (3, 1, 2, 2, 0)
        );
        assert_eq!((s.parent_faces, s.output_faces, s.current_mesh), (6, 5, 0));
        assert_eq!(candidate.asset.meshes.len(), 1); // unshared: replaced in its slot
        assert_eq!(candidate.asset.meshes[0].id, "gift");
        assert_eq!(
            candidate.asset.meshes[0].positions,
            asset.meshes[0].positions
        ); // no vertex moved or added
        assert_eq!(candidate.split_corners.len(), 2);
        // Removed and split parents carry no direct identity; survivors map exactly.
        for gone in [0, 1, 4] {
            assert_eq!(candidate.mapping.map(f(0, gone)), None);
        }
        assert_eq!(candidate.mapping.map(f(0, 2)), Some(f(0, 2)));
        assert_eq!(candidate.mapping.map(f(0, 5)), Some(f(0, 4)));
    }

    #[test]
    fn shared_mesh_is_appended_and_the_other_instance_keeps_the_original() {
        let asset = parent(2);
        let candidate = prepare(&asset, 0, &[f(1, 0), f(1, 1)], |_| {}).unwrap();
        assert_eq!(candidate.asset.meshes.len(), 2);
        assert_eq!(candidate.asset.meshes[0], asset.meshes[0]);
        assert_eq!(candidate.asset.meshes[1].id, "gift~repair-object0-mesh1");
        assert_eq!(
            (
                candidate.asset.objects[0].mesh,
                candidate.asset.objects[1].mesh
            ),
            (1, 0)
        );
        assert_eq!(candidate.mapping.map(f(1, 1)), Some(f(1, 1))); // protected, other instance
        assert_eq!(
            candidate.mapping.map(f(0, 2)),
            Some(FaceRef {
                object: 0,
                mesh: 1,
                face: 2
            })
        );
    }

    #[test]
    fn output_outside_the_approved_change_set_refuses() {
        let asset = parent(1);
        // An extra removal (the kernel dropped face 3 as well).
        refused(
            prepare(&asset, 0, &[], |out| {
                let at = out
                    .faces
                    .iter()
                    .position(|o| *o == FaceOrigin::Unchanged { parent: 3 })
                    .unwrap();
                out.faces.remove(at);
                out.mesh.triangles.remove(at);
                out.mesh.face_materials.remove(at);
                out.mesh
                    .corner_normals
                    .as_mut()
                    .unwrap()
                    .drain(3 * at..3 * at + 3);
                out.mesh
                    .corner_uv0
                    .as_mut()
                    .unwrap()
                    .drain(3 * at..3 * at + 3);
            }),
            "removed",
            "exactly 2 were approved",
        );
        // A split parent outside the approval (face 2 relabelled as split).
        refused(
            prepare(&asset, 0, &[], |out| {
                out.faces[2] = FaceOrigin::Split { parent: 2 };
                out.split_corners.push(SplitCornerTrace {
                    face: 2,
                    weights: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                });
            }),
            "selected",
            "split parent face 2",
        );
        // A generated face.
        refused(
            prepare(&asset, 0, &[], |out| {
                out.faces[0] = FaceOrigin::Generated {
                    role: crate::modeller::operations::GeneratedRole::Cap,
                    loop_index: 0,
                };
                out.split_corners.remove(0);
            }),
            "repair.faces",
            "generated",
        );
        // A survivor whose authored row changed is not "unchanged".
        refused(
            prepare(&asset, 0, &[], |out| {
                out.mesh.corner_uv0.as_mut().unwrap()[6][0] += 1.0
            }),
            "repair.faces",
            "lost exact corner or row data",
        );
    }

    #[test]
    fn approval_mismatch_protection_and_object_scope_refuse() {
        let asset = parent(2);
        // An approved face left unchanged: the host is approved but not split.
        let mut work = Work::new(&EditLimits::default()).unwrap();
        refused(
            prepare_repair(
                &asset,
                &set(&asset, &[f(0, 1), f(0, 2), f(0, 4)]),
                &set(&asset, &[f(0, 1), f(0, 4)]),
                &set(&asset, &[]),
                |mesh, work| stitch(mesh, work, |_| {}),
                &mut work,
            ),
            "selected",
            "Approved parent face 2 is unchanged",
        );
        // A protected face that the repair splits.
        refused(
            prepare(&asset, 0, &[f(0, 0)], |_| {}),
            "protected",
            "face 0 is split or removed by this repair",
        );
        // A removal outside the approved change set, and a two-object selection.
        let mut work = Work::new(&EditLimits::default()).unwrap();
        let called = std::cell::Cell::new(false);
        refused(
            prepare_repair(
                &asset,
                &set(&asset, &[f(0, 0), f(0, 1)]),
                &set(&asset, &[f(0, 1), f(0, 4)]),
                &set(&asset, &[]),
                |mesh, work| {
                    called.set(true);
                    stitch(mesh, work, |_| {})
                },
                &mut work,
            ),
            "removed",
            "not in the approved change set",
        );
        let mut work = Work::new(&EditLimits::default()).unwrap();
        refused(
            prepare_repair(
                &asset,
                &set(&asset, &[f(0, 1), f(1, 1)]),
                &set(&asset, &[f(0, 1)]),
                &set(&asset, &[]),
                |mesh, work| {
                    called.set(true);
                    stitch(mesh, work, |_| {})
                },
                &mut work,
            ),
            "selected",
            "exactly one object",
        );
        assert!(!called.get(), "the kernel never runs for a refused request");
    }

    #[test]
    fn budget_and_cancellation_refuse_before_the_kernel() {
        let asset = parent(1);
        let selected = set(&asset, &[f(0, 0), f(0, 1), f(0, 4)]);
        let removed = set(&asset, &[f(0, 1), f(0, 4)]);
        let none = set(&asset, &[]);
        let mut limits = EditLimits::default();
        limits.max_bytes = asset_resident_bytes(&asset).unwrap() + 1;
        let mut work = Work::new(&limits).unwrap();
        let error = prepare_repair(
            &asset,
            &selected,
            &removed,
            &none,
            |m, w| stitch(m, w, |_| {}),
            &mut work,
        )
        .err()
        .unwrap();
        assert_eq!(
            (error.code.as_str(), error.field.as_deref()),
            ("edit_budget_exceeded", Some("max_bytes"))
        );

        let cancelled = Arc::new(AtomicBool::new(false));
        let limits = EditLimits {
            cancellation: Some(cancelled.clone()),
            ..EditLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        cancelled.store(true, Ordering::Relaxed);
        let error = prepare_repair(
            &asset,
            &selected,
            &removed,
            &none,
            |m, w| stitch(m, w, |_| {}),
            &mut work,
        )
        .err()
        .unwrap();
        assert_eq!(error.code, "edit_cancelled");
        assert_eq!(work.resident_bytes(), 0);
    }
}
