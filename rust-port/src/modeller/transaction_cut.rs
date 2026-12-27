//! One exact-cut CSR for an already verified parent and prepared cut candidate.
//! This is a child of `transaction`: it never publishes or infers projected ancestry.

use super::super::cut_candidate::CutCandidate;
use super::super::document::RevisionRecord;
use super::super::lineage::{
    Ancestor, CornerTrace, CsrLineage, DomainMaps, FaceClass, FaceDomain, GeneratedKind,
    LineageLimits, LineageMethod, LineageReport, SourceMesh,
};
use super::super::mesh::{ModelAsset, ModelResult};
use super::super::observation::ModelBinding;
use super::super::operations::{FaceOrigin, GeneratedRole, SplitCornerTrace, Work};
use super::{EditLimits, add_bytes, budget, error, remaining};
use std::mem::size_of;
use std::time::Instant;

const SOURCE_BYTES: u64 = 1024; // one binding and six 64-byte digest strings

pub(super) struct BuiltLineage {
    pub csr: CsrLineage,
    pub report: LineageReport,
    /// Shared edit work conservatively reserved for Sol3's validator, which does not expose
    /// an observed step count. This is charged, not reported as measured validator work.
    pub validator_step_reservation: u64,
    pub admitted_bytes: u64,
    pub raw_bytes: u64,
}

fn raw_bytes(csr: &CsrLineage) -> ModelResult<u64> {
    let arrays = [
        (csr.child_object_offsets.len(), 8_u64),
        (csr.offsets.len(), 8),
        (csr.entries.len(), 12),
        (csr.classes.len(), 8),
        (csr.corner_traces.len(), 8),
        (csr.corner_traces.len(), 72),
        (csr.projection.len(), 8),
        (csr.projection.len(), 24),
    ];
    arrays.into_iter().try_fold(0_u64, |sum, (count, stride)| {
        let bytes = (count as u64)
            .checked_mul(stride)
            .ok_or_else(|| budget("max_buffer_bytes", "Lineage byte count overflow."))?;
        sum.checked_add(bytes)
            .ok_or_else(|| budget("max_buffer_bytes", "Lineage byte count overflow."))
    })
}

fn count_faces(asset: &ModelAsset) -> ModelResult<usize> {
    asset.objects.iter().try_fold(0usize, |total, object| {
        let mesh = asset
            .meshes
            .get(object.mesh)
            .ok_or_else(|| error("edit_invalid", "objects.mesh", "Object mesh is absent.", 2))?;
        total
            .checked_add(mesh.triangles.len())
            .ok_or_else(|| budget("max_bytes", "Object-expanded face count overflows."))
    })
}

fn source_table(
    parent: &ModelAsset,
    record: &RevisionRecord,
    binding: &ModelBinding,
    work: &mut Work,
) -> ModelResult<Vec<SourceMesh>> {
    if record.meshes.len() != parent.meshes.len() || record.objects.len() != parent.objects.len() {
        return Err(error(
            "model_artifact_changed",
            "parent",
            "Verified parent record and decoded asset have different object or mesh tables.",
            5,
        ));
    }
    work.admit((parent.objects.len() as u64).saturating_mul(SOURCE_BYTES))?;
    let mut sources = work.vec::<SourceMesh>(parent.objects.len())?;
    for (object_index, object) in parent.objects.iter().enumerate() {
        work.step(1)?;
        let stored_object = &record.objects[object_index];
        let mesh = record.meshes.get(object.mesh).ok_or_else(|| {
            error(
                "model_artifact_changed",
                "parent",
                "Parent mesh record is absent.",
                5,
            )
        })?;
        if stored_object.mesh != object.mesh
            || stored_object.id != object.id
            || object_index > u32::MAX as usize
            || object.mesh > u32::MAX as usize
        {
            return Err(error(
                "model_artifact_changed",
                "parent",
                format!("Parent object {object_index} changed its mesh or identity."),
                5,
            ));
        }
        sources.push(SourceMesh {
            object: object_index as u32,
            mesh: object.mesh as u32,
            revision: binding.clone(),
            positions_sha256: mesh.positions.sha256.clone(),
            triangles_sha256: mesh.triangles.sha256.clone(),
            corner_normals_sha256: mesh.corner_normals.as_ref().map(|r| r.sha256.clone()),
            corner_uv0_sha256: mesh.corner_uv0.as_ref().map(|r| r.sha256.clone()),
            corner_colours_sha256: mesh.corner_colours.as_ref().map(|r| r.sha256.clone()),
            face_materials_sha256: mesh.face_materials.sha256.clone(),
        });
    }
    Ok(sources)
}

fn generated_kind(role: GeneratedRole) -> GeneratedKind {
    match role {
        GeneratedRole::Cap => GeneratedKind::Cap,
        GeneratedRole::Wall => GeneratedKind::PlinthSide,
        GeneratedRole::Bottom => GeneratedKind::PlinthBottom,
        GeneratedRole::Adapter => GeneratedKind::Adapter,
    }
}

/// Build and independently validate exact face/corner relations. `domains` are neutral zero
/// labels because this path has no projection or declared cross-region transfer; they are
/// validation scratch, not a persisted claim about semantic component/role/region identity.
pub(super) fn build(
    parent: &ModelAsset,
    record: &RevisionRecord,
    binding: &ModelBinding,
    cut: &CutCandidate,
    work: &mut Work,
    started: Instant,
    edit_limits: &EditLimits,
) -> ModelResult<BuiltLineage> {
    build_topology(
        parent,
        record,
        binding,
        TopologyLineageInput {
            asset: &cut.asset,
            selected_object: cut.summary.selected_object,
            current_mesh: cut.summary.current_mesh,
            generated_faces: cut.summary.generated_faces,
            faces: &cut.faces,
            split_corners: &cut.split_corners,
            method: LineageMethod::ExactCut,
        },
        work,
        started,
        edit_limits,
    )
}

/// Borrowed geometry relations from an already validated topology-changing edit.
/// This reuses the same CSR validator; the recorded method names the actual operation.
pub(super) struct TopologyLineageInput<'a> {
    pub asset: &'a ModelAsset,
    pub selected_object: usize,
    pub current_mesh: usize,
    pub generated_faces: u64,
    pub faces: &'a [FaceOrigin],
    pub split_corners: &'a [SplitCornerTrace],
    pub method: LineageMethod,
}

pub(super) fn build_topology(
    parent: &ModelAsset,
    record: &RevisionRecord,
    binding: &ModelBinding,
    input: TopologyLineageInput<'_>,
    work: &mut Work,
    started: Instant,
    edit_limits: &EditLimits,
) -> ModelResult<BuiltLineage> {
    remaining(started, edit_limits)?;
    let admitted_before = work.resident_bytes();
    let child = input.asset;
    if parent.objects.len() != child.objects.len()
        || input.selected_object >= child.objects.len()
        || record.document_id != binding.document_id
        || record.revision != binding.revision
    {
        return Err(error(
            "model_artifact_changed",
            "parent",
            "Topology lineage parent/object identity is not bound to the verified revision.",
            5,
        ));
    }
    let parent_faces = count_faces(parent)?;
    let child_faces = count_faces(child)?;
    let generated = usize::try_from(input.generated_faces)
        .map_err(|_| budget("max_bytes", "Generated face count is unrepresentable."))?;
    let entries_count = child_faces.checked_sub(generated).ok_or_else(|| {
        error(
            "lineage_invalid",
            "classes",
            "Generated count exceeds child faces.",
            2,
        )
    })?;
    if parent_faces > u32::MAX as usize || child_faces > u64::MAX as usize {
        return Err(budget(
            "max_bytes",
            "Face index exceeds this lineage encoding.",
        ));
    }
    let mut sources = source_table(parent, record, binding, work)?;
    let mut methods = work.vec::<LineageMethod>(1)?;
    methods.push(input.method);
    let mut child_object_offsets = work.vec::<u64>(child.objects.len() + 1)?;
    let mut offsets = work.vec::<u64>(child_faces + 1)?;
    let mut entries = work.vec::<Ancestor>(entries_count)?;
    let mut classes = work.vec::<FaceClass>(child_faces)?;
    let mut corner_traces = work.vec::<CornerTrace>(input.split_corners.len())?;
    child_object_offsets.push(0);
    offsets.push(0);
    let mut trace_cursor = 0usize;
    for (object_index, object) in child.objects.iter().enumerate() {
        work.check()?;
        let face_count = child.meshes[object.mesh].triangles.len();
        for face in 0..face_count {
            work.step(1)?;
            let is_selected = object_index == input.selected_object;
            let relation = if is_selected {
                *input.faces.get(face).ok_or_else(|| {
                    error("lineage_invalid", "faces", "Topology origin is missing.", 2)
                })?
            } else {
                let parent_object = &parent.objects[object_index];
                if object.mesh != parent_object.mesh
                    || face >= parent.meshes[parent_object.mesh].triangles.len()
                {
                    return Err(error(
                        "lineage_invalid",
                        "objects",
                        "An unselected object changed its mesh or face table.",
                        2,
                    ));
                }
                FaceOrigin::Unchanged {
                    parent: u32::try_from(face)
                        .map_err(|_| budget("max_bytes", "Source face index exceeds u32."))?,
                }
            };
            match relation {
                FaceOrigin::Unchanged { parent: source } | FaceOrigin::Split { parent: source } => {
                    if source as usize
                        >= parent.meshes[parent.objects[object_index].mesh]
                            .triangles
                            .len()
                    {
                        return Err(error(
                            "lineage_invalid",
                            "faces",
                            "Source face is absent.",
                            2,
                        ));
                    }
                    entries.push(Ancestor {
                        source_mesh: object_index as u32,
                        face: source,
                        method: 0,
                    });
                    match relation {
                        FaceOrigin::Unchanged { .. } => classes.push(FaceClass::Unchanged),
                        FaceOrigin::Split { .. } => {
                            classes.push(FaceClass::Split);
                            let trace = input.split_corners.get(trace_cursor).ok_or_else(|| {
                                error(
                                    "lineage_invalid",
                                    "corner_traces",
                                    "Split trace is absent.",
                                    2,
                                )
                            })?;
                            if trace.face as usize != face {
                                return Err(error(
                                    "lineage_invalid",
                                    "corner_traces",
                                    "Split trace order disagrees with output faces.",
                                    2,
                                ));
                            }
                            corner_traces.push(CornerTrace {
                                child_face: classes.len() as u64 - 1,
                                weights: trace.weights,
                            });
                            trace_cursor += 1;
                        }
                        _ => unreachable!(),
                    }
                }
                FaceOrigin::Generated { role, .. } => {
                    // Primitive Boolean faces are generated geometry, not semantic plinth
                    // parts. Difference reverses their use; do not imply a plinth here.
                    let kind = if input.method == LineageMethod::ExactBoolean {
                        GeneratedKind::Other
                    } else {
                        generated_kind(role)
                    };
                    classes.push(FaceClass::Generated(kind));
                }
            }
            offsets.push(entries.len() as u64);
        }
        child_object_offsets.push(classes.len() as u64);
    }
    if trace_cursor != input.split_corners.len()
        || classes.len() != child_faces
        || entries.len() != entries_count
        || input.current_mesh != child.objects[input.selected_object].mesh
    {
        return Err(error(
            "lineage_invalid",
            "csr",
            "Topology lineage arrays are incomplete.",
            2,
        ));
    }
    let csr = CsrLineage {
        source_table: std::mem::take(&mut sources),
        methods,
        child_object_offsets,
        offsets,
        entries,
        classes,
        corner_traces,
        projection: Vec::new(),
    };
    let raw_bytes = raw_bytes(&csr)?;

    // Charge both neutral domain buffers through shared Work. Sol3's validator allocates a
    // parent-face seen table and two small object-offset arrays; admit that scratch too.
    let neutral = FaceDomain {
        component: 0,
        role: 0,
        region: 0,
    };
    let mut parent_domains = work.vec::<FaceDomain>(parent_faces)?;
    let mut child_domains = work.vec::<FaceDomain>(child_faces)?;
    parent_domains.resize(parent_faces, neutral);
    child_domains.resize(child_faces, neutral);
    let scratch = add_bytes(
        parent_faces as u64,
        ((parent.objects.len() + child.objects.len() + 2) as u64)
            .saturating_mul(size_of::<u64>() as u64),
    )?;
    work.admit(scratch)?;
    let remaining_steps = work.limits().max_work_steps.saturating_sub(work.steps());
    let planned_steps = (parent_faces as u64)
        .saturating_add(child_faces as u64)
        .saturating_add(csr.entries.len() as u64)
        .saturating_mul(16)
        .min(remaining_steps);
    if planned_steps == 0 {
        return Err(budget(
            "max_work_steps",
            "No edit work remains for lineage validation.",
        ));
    }
    // The validator does not return observed steps. Reserve its entire child limit in the
    // shared Work up front so its private counter cannot oversubscribe this request.
    work.step(planned_steps)?;
    let mut limits = LineageLimits::default();
    limits.max_faces = limits.max_faces.min(parent_faces.max(child_faces));
    limits.max_entries = limits.max_entries.min(csr.entries.len());
    limits.max_bytes = limits.max_bytes.min(work.limits().max_bytes);
    limits.max_steps = planned_steps;
    limits.max_elapsed_ms = remaining(started, edit_limits)?;
    limits.cancellation = edit_limits.cancellation.clone();
    let report = super::super::lineage::validate_lineage(
        parent,
        child,
        &csr,
        &DomainMaps {
            parent: &parent_domains,
            child: &child_domains,
        },
        &limits,
    )?;
    remaining(started, edit_limits)?;
    work.release(scratch);
    work.release((parent_domains.capacity() as u64).saturating_mul(size_of::<FaceDomain>() as u64));
    work.release((child_domains.capacity() as u64).saturating_mul(size_of::<FaceDomain>() as u64));
    drop((parent_domains, child_domains));
    let admitted_bytes = work.resident_bytes().saturating_sub(admitted_before);
    Ok(BuiltLineage {
        csr,
        report,
        validator_step_reservation: planned_steps,
        admitted_bytes,
        raw_bytes,
    })
}
