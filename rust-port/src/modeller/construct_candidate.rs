//! One-object candidate adapter for an explicit constructive mesh kernel.
//!
//! This establishes exact parent-face relations, protection, and instance placement. It does
//! not certify the Boolean, attachment, topology, or the mandatory world checks; the calling
//! transaction must perform those before publication.

use super::cut_candidate::{
    Counts, CutCandidateSummary, CutMembershipMap, Kind, LocalOutput, install_local, placement,
    refused_by, validate_set_by,
};
use super::mesh::{IDENTITY, Mesh, ModelAsset, ModelResult};
use super::operations::{
    ConstructOutput, ConstructReport, FaceOrigin, GeneratedRole, SplitCornerTrace, Work,
    asset_resident_bytes,
};
use super::select::FaceSet;

const CONSTRUCT: Kind = Kind {
    code: "edit_construct_refused",
    field: "construct",
    noun: "Construct",
};

pub struct ConstructCandidate {
    pub asset: ModelAsset,
    pub mapping: CutMembershipMap,
    pub faces: Vec<FaceOrigin>,
    pub split_corners: Vec<SplitCornerTrace>,
    pub report: ConstructReport,
    pub summary: CutCandidateSummary,
}

/// Prepare an uncommitted candidate from exactly one nonempty, whole, identity-placed object.
/// The kernel admits its own output buffers to `work`; the shared installer accounts for the
/// candidate clone and verifies exact unchanged rows and protected faces.
pub fn prepare_construct(
    parent: &ModelAsset,
    selected: &FaceSet,
    protected: &FaceSet,
    kernel: impl FnOnce(&Mesh, usize, &mut Work) -> ModelResult<ConstructOutput>,
    work: &mut Work,
) -> ModelResult<ConstructCandidate> {
    work.check()?;
    let parent_bytes = asset_resident_bytes(parent)?;
    work.admit(parent_bytes)?;
    work.admit(selected.allocated_bytes())?;
    work.admit(protected.allocated_bytes())?;
    validate_set_by(CONSTRUCT, parent, selected, "selected", work)?;
    validate_set_by(CONSTRUCT, parent, protected, "protected", work)?;

    let first = *selected.faces().first().ok_or_else(|| {
        refused_by(
            CONSTRUCT,
            "selected",
            "Construction requires every face of one nonempty object",
        )
    })?;
    let last = selected.faces()[selected.len() - 1];
    let source = &parent.meshes[first.mesh];
    if selected.len() != source.triangles.len()
        || first.face != 0
        || last.object != first.object
        || last.mesh != first.mesh
        || last.face != source.triangles.len() - 1
    {
        return Err(refused_by(
            CONSTRUCT,
            "selected",
            format!(
                "Object {} has {} faces; select exactly all of them",
                first.object,
                source.triangles.len()
            ),
        ));
    }
    if parent.objects[first.object].transform != IDENTITY {
        return Err(refused_by(
            CONSTRUCT,
            "selected.object.transform",
            "This constructive increment requires an identity object transform",
        ));
    }
    let place = placement(parent, first.object, first.mesh, work)?;
    let output = kernel(source, parent.materials.len(), work)?;
    check_generated_sources(&output, work)?;
    let ConstructOutput {
        mesh,
        faces,
        split_corners,
        generated_face_sources: _,
        report,
    } = output;
    let installed = install_local(
        CONSTRUCT,
        parent,
        protected,
        first.object,
        first.mesh,
        place,
        parent_bytes,
        LocalOutput {
            mesh,
            faces,
            split_corners,
        },
        |counts, _, _| check_report_counts(counts, &report, source.triangles.len()),
        work,
    )?;
    Ok(ConstructCandidate {
        asset: installed.asset,
        mapping: installed.mapping,
        faces: installed.faces,
        split_corners: installed.split_corners,
        report,
        summary: installed.summary,
    })
}

fn check_generated_sources(output: &ConstructOutput, work: &mut Work) -> ModelResult<()> {
    let mut next = 0;
    let mut roles = [0_u64; 3];
    let ids = &output.report.generated_primitive_face_ids;
    if ids.len() > output.generated_face_sources.len() {
        return Err(refused_by(
            CONSTRUCT,
            "construct.report.generated_primitive_face_ids",
            "Unique primitive source IDs outnumber generated output faces",
        ));
    }
    // The report is a compact sorted set, while the dense rows below retain every output
    // face. A charged byte per report ID proves coverage without cloning/sorting output IDs.
    let mut seen = work.vec::<u8>(ids.len())?;
    seen.resize(ids.len(), 0);
    for (index, &id) in ids.iter().enumerate() {
        work.step(1)?;
        if index % 4096 == 0 {
            work.check()?;
        }
        if id as u64 >= output.report.primitive_input_faces || (index > 0 && ids[index - 1] >= id) {
            return Err(refused_by(
                CONSTRUCT,
                "construct.report.generated_primitive_face_ids",
                format!(
                    "Report primitive face ID at index {index} is out of range or not sorted unique"
                ),
            ));
        }
    }
    let lookup_steps = (usize::BITS - ids.len().leading_zeros()) as u64;
    for (face, relation) in output.faces.iter().enumerate() {
        work.step(1)?;
        if face % 4096 == 0 {
            work.check()?;
        }
        if let FaceOrigin::Generated { role, .. } = relation {
            let role_slot = match role {
                GeneratedRole::Cap => 0,
                GeneratedRole::Wall => 1,
                GeneratedRole::Bottom => 2,
                GeneratedRole::Adapter => {
                    return Err(refused_by(
                        CONSTRUCT,
                        "construct.report",
                        "The construct kernel returned an adapter-generated face",
                    ));
                }
            };
            roles[role_slot] = roles[role_slot].checked_add(1).ok_or_else(|| {
                refused_by(
                    CONSTRUCT,
                    "construct.report",
                    "Generated face count overflow",
                )
            })?;
            let source = output.generated_face_sources.get(next).ok_or_else(|| {
                refused_by(
                    CONSTRUCT,
                    "construct.report.generated_face_sources",
                    format!("Generated output face {face} has no primitive source"),
                )
            })?;
            if source.output_face as usize != face
                || source.role != *role
                || source.primitive_face as u64 >= output.report.primitive_input_faces
            {
                return Err(refused_by(
                    CONSTRUCT,
                    "construct.report.generated_face_sources",
                    format!("Generated output face {face} has inconsistent primitive attribution"),
                ));
            }
            work.step(lookup_steps)?;
            let report_index = ids.binary_search(&source.primitive_face).map_err(|_| {
                refused_by(
                    CONSTRUCT,
                    "construct.report.generated_primitive_face_ids",
                    format!(
                        "Generated output face {face} uses a primitive face absent from the report"
                    ),
                )
            })?;
            seen[report_index] = 1;
            next += 1;
        }
    }
    if next != output.generated_face_sources.len()
        || roles
            != [
                output.report.generated_cap_faces,
                output.report.generated_wall_faces,
                output.report.generated_bottom_faces,
            ]
    {
        return Err(refused_by(
            CONSTRUCT,
            "construct.report.generated_face_sources",
            "Primitive source rows do not correspond one-to-one with generated output faces",
        ));
    }
    work.step(ids.len() as u64)?;
    if seen.contains(&0) {
        return Err(refused_by(
            CONSTRUCT,
            "construct.report.generated_primitive_face_ids",
            "Report includes a primitive face with no generated output",
        ));
    }
    work.release(ids.len() as u64);
    Ok(())
}

fn check_report_counts(
    counts: &Counts,
    report: &ConstructReport,
    parent_faces: usize,
) -> ModelResult<()> {
    let generated = report
        .generated_cap_faces
        .checked_add(report.generated_wall_faces)
        .and_then(|n| n.checked_add(report.generated_bottom_faces));
    if report.source_input_faces != parent_faces as u64
        || report.output_faces != counts.unchanged + counts.split_outputs + counts.generated
        || report.source_unchanged_faces != counts.unchanged
        || report.source_split_faces != counts.split_parents
        || report.source_removed_faces != counts.removed
        || generated != Some(counts.generated)
    {
        return Err(refused_by(
            CONSTRUCT,
            "construct.report",
            "Construct report counts disagree with the installed face relations",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::feature::edit_carry::MembershipMap;
    use crate::modeller::mesh::{ModelError, ModelObject};
    use crate::modeller::operations::{ConstructOp, EditLimits, GeneratedFaceSource};
    use crate::modeller::spatial::FaceRef;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn parent(instances: usize) -> ModelAsset {
        let positions = vec![
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 2.0, 0.0],
            [0.0, 2.0, 0.0],
            [0.0, 0.0, 2.0],
            [2.0, 0.0, 2.0],
            [2.0, 2.0, 2.0],
            [0.0, 2.0, 2.0],
        ];
        let triangles = vec![
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7],
        ];
        let mesh = Mesh {
            id: "source".into(),
            positions,
            triangles,
            corner_normals: Some(vec![[0.0, 0.0, 1.0]; 36]),
            corner_uv0: Some((0..36).map(|i| [i as f64 / 64.0, 0.25]).collect()),
            corner_colours: None,
            face_materials: vec![None; 12],
        };
        ModelAsset {
            meshes: vec![mesh],
            objects: (0..instances)
                .map(|i| ModelObject {
                    id: format!("o{i}"),
                    name: format!("object {i}"),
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

    fn face(object: usize, face: usize) -> FaceRef {
        FaceRef {
            object,
            mesh: 0,
            face,
        }
    }

    fn set(asset: &ModelAsset, faces: impl IntoIterator<Item = FaceRef>) -> FaceSet {
        FaceSet::from_faces(asset, faces).unwrap()
    }

    // This is a deliberately hand-built adapter fixture. It tests relation installation,
    // including generated base rows, and makes no claim that the rows are a Boolean union.
    fn fixture(mesh: &Mesh, work: &mut Work) -> ModelResult<ConstructOutput> {
        work.admit(4096)?;
        let mut result = mesh.clone();
        result.positions.extend_from_slice(&[
            [-0.5, -0.5, -1.0],
            [2.5, -0.5, -1.0],
            [2.5, 2.5, -1.0],
            [-0.5, 2.5, -1.0],
        ]);
        result
            .triangles
            .extend_from_slice(&[[8, 10, 9], [8, 11, 10]]);
        result.face_materials.extend_from_slice(&[None, None]);
        result
            .corner_normals
            .as_mut()
            .unwrap()
            .extend_from_slice(&[[0.0, 0.0, -1.0]; 6]);
        result
            .corner_uv0
            .as_mut()
            .unwrap()
            .extend_from_slice(&[[0.0, 0.0]; 6]);
        let mut faces: Vec<_> = (0..12)
            .map(|parent| FaceOrigin::Unchanged { parent })
            .collect();
        faces.extend([
            FaceOrigin::Generated {
                role: GeneratedRole::Bottom,
                loop_index: 0,
            },
            FaceOrigin::Generated {
                role: GeneratedRole::Bottom,
                loop_index: 0,
            },
        ]);
        Ok(ConstructOutput {
            mesh: result,
            faces,
            split_corners: vec![],
            generated_face_sources: vec![
                GeneratedFaceSource {
                    output_face: 12,
                    primitive_face: 0,
                    role: GeneratedRole::Bottom,
                },
                GeneratedFaceSource {
                    output_face: 13,
                    primitive_face: 0,
                    role: GeneratedRole::Bottom,
                },
            ],
            report: ConstructReport {
                backend: "adapter_test_fixture".into(),
                engine: "adapter_test_fixture".into(),
                op: ConstructOp::Union,
                source_original_id: 1,
                primitive_original_id: 2,
                source_input_faces: 12,
                primitive_input_faces: 2,
                output_faces: 14,
                source_unchanged_faces: 12,
                source_split_faces: 0,
                source_removed_faces: 0,
                generated_cap_faces: 0,
                generated_wall_faces: 0,
                generated_bottom_faces: 2,
                generated_primitive_face_ids: vec![0],
                backend_volume_mm3: 0.0,
                output_signed_volume_mm3: 0.0,
                work_steps: 0,
                peak_admitted_bytes: 0,
                backend_memory_scope: "adapter_test_fixture".into(),
            },
        })
    }

    fn prepare(
        asset: &ModelAsset,
        object: usize,
        protected: &[FaceRef],
        change: impl FnOnce(&mut ConstructOutput),
    ) -> ModelResult<ConstructCandidate> {
        let selected = set(asset, (0..12).map(|i| face(object, i)));
        let protected = set(asset, protected.iter().copied());
        let mut work = Work::new(&EditLimits::default()).unwrap();
        prepare_construct(
            asset,
            &selected,
            &protected,
            |mesh, materials, work| {
                assert_eq!(materials, 0);
                let mut out = fixture(mesh, work)?;
                change(&mut out);
                Ok(out)
            },
            &mut work,
        )
    }

    fn refused(result: ModelResult<ConstructCandidate>, field: &str) -> ModelError {
        let error = result.err().expect("must refuse");
        assert_eq!(error.code, "edit_construct_refused", "{error:?}");
        assert_eq!(error.field.as_deref(), Some(field), "{error:?}");
        error
    }

    #[test]
    fn generated_base_rows_and_protected_source_top_install_with_exact_direct_membership() {
        let source = parent(1);
        let candidate = prepare(&source, 0, &[face(0, 2), face(0, 3)], |_| {}).unwrap();
        assert_eq!(candidate.summary.generated_faces, 2);
        assert_eq!(candidate.summary.unchanged_faces, 12);
        assert_eq!(candidate.summary.protected_faces_exact, 2);
        assert_eq!(candidate.asset.meshes[0].triangles.len(), 14);
        assert_eq!(
            &candidate.asset.meshes[0].positions[..8],
            &source.meshes[0].positions
        );
        for top in [2, 3] {
            assert_eq!(candidate.mapping.map(face(0, top)), Some(face(0, top)));
            assert_eq!(
                candidate.asset.meshes[0].triangles[top],
                source.meshes[0].triangles[top]
            );
            let row = top * 3..top * 3 + 3;
            assert_eq!(
                candidate.asset.meshes[0].corner_uv0.as_ref().unwrap()[row.clone()],
                source.meshes[0].corner_uv0.as_ref().unwrap()[row]
            );
        }
        assert!(matches!(
            candidate.faces[12],
            FaceOrigin::Generated {
                role: GeneratedRole::Bottom,
                ..
            }
        ));
        // Two generated fragments may have one primitive source face; the report is unique.
        assert_eq!(candidate.report.generated_primitive_face_ids, [0]);
    }

    #[test]
    fn shared_mesh_other_instance_remains_exact_and_selected_object_gets_new_slot() {
        let source = parent(2);
        let candidate = prepare(&source, 0, &[face(1, 2)], |_| {}).unwrap();
        assert_eq!(candidate.asset.meshes.len(), 2);
        assert_eq!(candidate.asset.objects[0].mesh, 1);
        assert_eq!(candidate.asset.objects[1], source.objects[1]);
        assert_eq!(candidate.asset.meshes[0], source.meshes[0]);
        assert_eq!(
            candidate.mapping.map(face(0, 2)),
            Some(FaceRef {
                object: 0,
                mesh: 1,
                face: 2
            })
        );
        assert_eq!(candidate.mapping.map(face(1, 2)), Some(face(1, 2)));
    }

    #[test]
    fn partial_selection_and_nonidentity_placement_refuse_before_kernel() {
        let source = parent(1);
        let partial = set(&source, (0..11).map(|i| face(0, i)));
        let protected = set(&source, []);
        let mut work = Work::new(&EditLimits::default()).unwrap();
        refused(
            prepare_construct(
                &source,
                &partial,
                &protected,
                |_, _, _| panic!("kernel ran"),
                &mut work,
            ),
            "selected",
        );
        let mut translated = source.clone();
        translated.objects[0].transform[0][3] = 1.0;
        let whole = set(&translated, (0..12).map(|i| face(0, i)));
        let mut work = Work::new(&EditLimits::default()).unwrap();
        refused(
            prepare_construct(
                &translated,
                &whole,
                &protected,
                |_, _, _| panic!("kernel ran"),
                &mut work,
            ),
            "selected.object.transform",
        );
    }

    #[test]
    fn lost_protected_row_and_false_source_attribution_refuse() {
        let source = parent(1);
        refused(
            prepare(&source, 0, &[face(0, 2)], |out| {
                out.mesh.triangles[2] = [4, 6, 5];
            }),
            "construct.faces",
        );
        refused(
            prepare(&source, 0, &[face(0, 2)], |out| {
                out.faces[2] = FaceOrigin::Split { parent: 2 };
                out.split_corners.push(SplitCornerTrace {
                    face: 2,
                    weights: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                });
                out.report.source_unchanged_faces = 11;
                out.report.source_split_faces = 1;
            }),
            "protected",
        );
        refused(
            prepare(&source, 0, &[], |out| {
                out.generated_face_sources[0].primitive_face = 2;
            }),
            "construct.report.generated_face_sources",
        );
        refused(
            prepare(&source, 0, &[], |out| {
                out.report.generated_primitive_face_ids = vec![0, 1];
            }),
            "construct.report.generated_primitive_face_ids",
        );
        refused(
            prepare(&source, 0, &[], |out| {
                out.report.generated_primitive_face_ids.clear();
            }),
            "construct.report.generated_primitive_face_ids",
        );
        refused(
            prepare(&source, 0, &[], |out| {
                out.report.generated_primitive_face_ids = vec![0, 0];
            }),
            "construct.report.generated_primitive_face_ids",
        );
        refused(
            prepare(&source, 0, &[], |out| {
                out.faces[0] = FaceOrigin::Unchanged { parent: 999 };
            }),
            "construct.faces",
        );
    }

    #[test]
    fn budget_and_cancellation_refuse_without_a_candidate() {
        let source = parent(1);
        let selected = set(&source, (0..12).map(|i| face(0, i)));
        let protected = set(&source, []);
        let mut limits = EditLimits {
            max_work_steps: 1,
            ..EditLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        let error = prepare_construct(
            &source,
            &selected,
            &protected,
            |_, _, _| panic!("kernel ran"),
            &mut work,
        )
        .err()
        .unwrap();
        assert_eq!(error.code, "edit_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_work_steps"));

        let mut work = Work::new(&EditLimits {
            max_bytes: 1,
            ..EditLimits::default()
        })
        .unwrap();
        let error = prepare_construct(
            &source,
            &selected,
            &protected,
            |_, _, _| panic!("kernel ran"),
            &mut work,
        )
        .err()
        .unwrap();
        assert_eq!(error.code, "edit_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_bytes"));

        let cancellation = Arc::new(AtomicBool::new(false));
        limits = EditLimits {
            cancellation: Some(cancellation.clone()),
            ..EditLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        let error = prepare_construct(
            &source,
            &selected,
            &protected,
            |mesh, _, work| {
                let result = fixture(mesh, work)?;
                cancellation.store(true, Ordering::Relaxed);
                Ok(result)
            },
            &mut work,
        )
        .err()
        .unwrap();
        assert_eq!(error.code, "edit_cancelled");
        assert_eq!(error.exit_code, 130);
    }
}
