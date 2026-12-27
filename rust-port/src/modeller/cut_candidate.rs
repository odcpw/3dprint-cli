//! Pure FM06 bridge from a whole-object selection to a topology-changing cut candidate.
//!
//! The cut kernel works in mesh-local storage against an object's world transform. This
//! adapter never reapplies `source_to_mm_z_up`: the object's transform is the sole placement
//! of its already-canonical positions. Only the selected object points to the appended cut
//! mesh. Direct face membership exists solely for unchanged triangle rows; split and removed
//! faces deliberately have no semantic identity in `MembershipMap`.
//!
//! Everything after the kernel is kernel-independent and shared with FM08's local repair
//! (`repair_candidate`):
//! - exact relations of every output face to the ORIGINAL parent mesh;
//! - the split corner traces;
//! - protection;
//! - installation in the mesh's own slot, or an appended slot when the mesh is shared;
//! - direct membership.

use super::feature::edit_carry::MembershipMap;
use super::mesh::{Mesh, ModelAsset, ModelError, ModelResult};
use super::operations::{
    CutParams, CutReport, CutResult, FaceOrigin, SplitCornerTrace, Work, asset_resident_bytes,
    cut_mesh,
};
use super::select::FaceSet;
use super::spatial::FaceRef;
use serde::Serialize;
use std::mem::size_of;

/// Refusal vocabulary of one topology-changing path. The cut values reproduce the original
/// cut errors exactly.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Kind {
    pub code: &'static str,
    /// Field prefix and lower-case noun: "cut" or "repair".
    pub field: &'static str,
    /// Capitalized noun for messages: "Cut" or "Repair".
    pub noun: &'static str,
}

pub(crate) const CUT: Kind = Kind {
    code: "edit_cut_refused",
    field: "cut",
    noun: "Cut",
};

pub(crate) fn refused_by(kind: Kind, field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new(kind.code, message, 2);
    error.field = Some(field.into());
    error.hint = format!(
        "The candidate was not published. Correct the located {} or selection, then repeat.",
        kind.field
    );
    error
}

fn refused(field: &str, message: impl Into<String>) -> ModelError {
    refused_by(CUT, field, message)
}

fn budget(field: &str) -> ModelError {
    let mut error = ModelError::new(
        "edit_budget_exceeded",
        format!("Cut candidate exceeds {field}"),
        2,
    );
    error.field = Some(field.into());
    error.hint = "Repeat with an explicit sufficient edit budget.".into();
    error
}

fn face_valid(parent: &ModelAsset, face: FaceRef) -> bool {
    parent.objects.get(face.object).is_some_and(|object| {
        object.mesh == face.mesh
            && parent
                .meshes
                .get(face.mesh)
                .is_some_and(|mesh| face.face < mesh.triangles.len())
    })
}

pub(crate) fn validate_set_by(
    kind: Kind,
    parent: &ModelAsset,
    set: &FaceSet,
    field: &str,
    work: &mut Work,
) -> ModelResult<()> {
    for (index, &face) in set.faces().iter().enumerate() {
        work.step(1)?;
        if index % 4096 == 0 {
            work.check()?;
        }
        if !face_valid(parent, face) || (index > 0 && set.faces()[index - 1] >= face) {
            return Err(refused_by(
                kind,
                field,
                format!("{field}[{index}] is not a sorted, unique face of this parent: {face:?}"),
            ));
        }
    }
    Ok(())
}

fn validate_set(
    parent: &ModelAsset,
    set: &FaceSet,
    field: &str,
    work: &mut Work,
) -> ModelResult<()> {
    validate_set_by(CUT, parent, set, field, work)
}

fn selected_object(parent: &ModelAsset, set: &FaceSet) -> ModelResult<(usize, usize)> {
    let first = set.faces().first().copied().ok_or_else(|| {
        refused(
            "whole_object",
            "A cut requires every face of one nonempty object",
        )
    })?;
    let mesh = &parent.meshes[first.mesh];
    let last = set.faces()[set.len() - 1];
    if set.len() != mesh.triangles.len()
        || first.face != 0
        || last.object != first.object
        || last.mesh != first.mesh
        || last.face != mesh.triangles.len() - 1
    {
        return Err(refused(
            "whole_object",
            format!(
                "Object {} has {} faces; select exactly all of them for this cut",
                first.object,
                mesh.triangles.len()
            ),
        ));
    }
    Ok((first.object, first.mesh))
}

fn bits_eq<const N: usize>(a: &[f64; N], b: &[f64; N]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn corner_rows_eq<const N: usize>(
    parent: &Option<Vec<[f64; N]>>,
    parent_face: usize,
    child: &Option<Vec<[f64; N]>>,
    child_face: usize,
) -> bool {
    match (parent, child) {
        (None, None) => true,
        (Some(a), Some(b)) => (0..3).all(|corner| {
            a.get(parent_face * 3 + corner)
                .zip(b.get(child_face * 3 + corner))
                .is_some_and(|(x, y)| bits_eq(x, y))
        }),
        _ => false,
    }
}

/// Exact authored face identity, including signed-zero bits and every corner attribute row.
fn exact_face(parent: &Mesh, parent_face: usize, child: &Mesh, child_face: usize) -> bool {
    let Some(&a) = parent.triangles.get(parent_face) else {
        return false;
    };
    let Some(&b) = child.triangles.get(child_face) else {
        return false;
    };
    a == b
        && parent.face_materials.get(parent_face) == child.face_materials.get(child_face)
        && (0..3).all(|corner| {
            parent
                .positions
                .get(a[corner] as usize)
                .zip(child.positions.get(b[corner] as usize))
                .is_some_and(|(x, y)| bits_eq(x, y))
        })
        && corner_rows_eq(
            &parent.corner_normals,
            parent_face,
            &child.corner_normals,
            child_face,
        )
        && corner_rows_eq(
            &parent.corner_uv0,
            parent_face,
            &child.corner_uv0,
            child_face,
        )
        && corner_rows_eq(
            &parent.corner_colours,
            parent_face,
            &child.corner_colours,
            child_face,
        )
}

#[derive(Clone, Copy, Debug)]
struct ObjectDomain {
    parent_mesh: usize,
    parent_faces: usize,
}

/// Exact parent-to-child face membership for an appended cut mesh. A selected split or
/// removed parent face maps to `None`, preserving feature-carry uncertainty.
#[derive(Debug)]
pub struct CutMembershipMap {
    selected_object: usize,
    selected_mesh: usize,
    domains: Vec<ObjectDomain>,
    selected_direct: Vec<Option<u32>>,
}

impl MembershipMap for CutMembershipMap {
    fn map(&self, parent: FaceRef) -> Option<FaceRef> {
        let domain = self.domains.get(parent.object)?;
        if parent.mesh != domain.parent_mesh || parent.face >= domain.parent_faces {
            return None;
        }
        if parent.object == self.selected_object {
            Some(FaceRef {
                object: parent.object,
                mesh: self.selected_mesh,
                face: self.selected_direct[parent.face]? as usize,
            })
        } else {
            Some(parent)
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CutCandidateSummary {
    pub selected_object: usize,
    pub parent_mesh: usize,
    pub current_mesh: usize,
    pub parent_faces: u64,
    pub output_faces: u64,
    pub unchanged_faces: u64,
    pub split_parent_faces: u64,
    pub split_output_faces: u64,
    pub removed_parent_faces: u64,
    pub generated_faces: u64,
    pub protected_faces_exact: u64,
    pub protected_corners_exact: u64,
    pub parent_admitted_bytes: u64,
    pub candidate_clone_admitted_bytes: u64,
    pub work_steps: u64,
    pub peak_bytes: u64,
    pub resident_bytes: u64,
    pub semantic_transfer: &'static str,
}

/// Owned output ready for root's feature carry, FM04 recheck and immutable publication.
pub struct CutCandidate {
    pub asset: ModelAsset,
    pub mapping: CutMembershipMap,
    pub faces: Vec<FaceOrigin>,
    pub split_corners: Vec<SplitCornerTrace>,
    pub report: CutReport,
    pub summary: CutCandidateSummary,
}

fn clone_slice<T: Clone>(source: &[T], work: &mut Work) -> ModelResult<Vec<T>> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(source.len())
        .map_err(|_| budget("allocation"))?;
    for chunk in source.chunks(4096) {
        work.step(chunk.len() as u64)?;
        output.extend_from_slice(chunk);
    }
    Ok(output)
}

fn clone_optional<T: Clone>(
    source: &Option<Vec<T>>,
    work: &mut Work,
) -> ModelResult<Option<Vec<T>>> {
    source.as_deref().map(|v| clone_slice(v, work)).transpose()
}

/// Caller has admitted the conservative parent clone and possible appended mesh slot.
/// An unshared selected mesh is omitted and replaced in its existing slot.
fn clone_for_append(
    parent: &ModelAsset,
    skip: Option<usize>,
    work: &mut Work,
) -> ModelResult<ModelAsset> {
    let mesh_slots = parent
        .meshes
        .len()
        .checked_add(usize::from(skip.is_none()))
        .ok_or_else(|| budget("max_bytes"))?;
    let mut meshes = Vec::new();
    meshes
        .try_reserve_exact(mesh_slots)
        .map_err(|_| budget("allocation"))?;
    for (index, mesh) in parent.meshes.iter().enumerate() {
        work.check()?;
        if skip == Some(index) {
            meshes.push(Mesh {
                id: String::new(),
                positions: Vec::new(),
                triangles: Vec::new(),
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: Vec::new(),
            });
            continue;
        }
        meshes.push(Mesh {
            id: mesh.id.clone(),
            positions: clone_slice(&mesh.positions, work)?,
            triangles: clone_slice(&mesh.triangles, work)?,
            corner_normals: clone_optional(&mesh.corner_normals, work)?,
            corner_uv0: clone_optional(&mesh.corner_uv0, work)?,
            corner_colours: clone_optional(&mesh.corner_colours, work)?,
            face_materials: clone_slice(&mesh.face_materials, work)?,
        });
    }
    let mut materials = Vec::new();
    materials
        .try_reserve_exact(parent.materials.len())
        .map_err(|_| budget("allocation"))?;
    for material in &parent.materials {
        work.step(1)?;
        materials.push(material.clone());
    }
    let mut textures = Vec::new();
    textures
        .try_reserve_exact(parent.textures.len())
        .map_err(|_| budget("allocation"))?;
    for texture in &parent.textures {
        work.check()?;
        textures.push(super::mesh::Texture {
            name: texture.name.clone(),
            mime_type: texture.mime_type.clone(),
            bytes: clone_slice(&texture.bytes, work)?,
        });
    }
    Ok(ModelAsset {
        meshes,
        objects: clone_slice(&parent.objects, work)?,
        materials,
        textures,
        source_to_mm_z_up: parent.source_to_mm_z_up,
        normalization: parent.normalization,
        diagnostics: clone_slice(&parent.diagnostics, work)?,
    })
}

/// Whether the selected object's mesh is shared, and the mesh index its output will occupy:
/// an appended slot when shared, otherwise its own slot. It is refused before any kernel
/// runs.
pub(crate) fn placement(
    parent: &ModelAsset,
    object_index: usize,
    parent_mesh_index: usize,
    work: &mut Work,
) -> ModelResult<(bool, usize)> {
    work.step(parent.objects.len() as u64)?;
    let shared = parent
        .objects
        .iter()
        .enumerate()
        .any(|(index, object)| index != object_index && object.mesh == parent_mesh_index);
    if shared && work.limits().max_realized_meshes == 0 {
        return Err(budget("max_realized_meshes"));
    }
    Ok((
        shared,
        if shared {
            parent.meshes.len()
        } else {
            parent_mesh_index
        },
    ))
}

/// A pure kernel's output for one object, related to its ORIGINAL parent mesh: one
/// `FaceOrigin` per output triangle (`Unchanged` with exact rows, `Split` with one corner
/// trace per split output in order, or `Generated`). A parent face with no relation is
/// removed. The kernel admits its own output buffers to `Work`.
pub(crate) struct LocalOutput {
    pub mesh: Mesh,
    pub faces: Vec<FaceOrigin>,
    pub split_corners: Vec<SplitCornerTrace>,
}

/// Relation counts over the parent mesh. The class slice passed to a caller check is per
/// parent face: 0 has no output (removed), 1 is unchanged, 2 is split.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub unchanged: u64,
    pub split_parents: u64,
    pub removed: u64,
    pub split_outputs: u64,
    pub generated: u64,
}

pub(crate) struct Installed {
    pub asset: ModelAsset,
    pub mapping: CutMembershipMap,
    pub faces: Vec<FaceOrigin>,
    pub split_corners: Vec<SplitCornerTrace>,
    pub summary: CutCandidateSummary,
}

/// Classify, check, protect and install one kernel output. This is the kernel-independent
/// part of `prepare_cut`, in the same order and with the same admissions.
///
/// `check` sees the relation counts and the per-parent class before the corner traces,
/// protection and the clone. The cut checks its report; a repair checks its approved set.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install_local(
    kind: Kind,
    parent: &ModelAsset,
    protected: &FaceSet,
    object_index: usize,
    parent_mesh_index: usize,
    (shared, current_mesh_index): (bool, usize),
    parent_bytes: u64,
    output: LocalOutput,
    check: impl FnOnce(&Counts, &[u8], &mut Work) -> ModelResult<()>,
    work: &mut Work,
) -> ModelResult<Installed> {
    let LocalOutput {
        mut mesh,
        faces,
        split_corners,
    } = output;
    let parent_mesh = &parent.meshes[parent_mesh_index];
    let faces_field = format!("{}.faces", kind.field);
    if faces.len() != mesh.triangles.len() {
        return Err(refused_by(
            kind,
            &faces_field,
            format!(
                "{} face relations do not cover every output triangle",
                kind.noun
            ),
        ));
    }

    let mut domains = work.vec::<ObjectDomain>(parent.objects.len())?;
    for object in &parent.objects {
        work.step(1)?;
        let parent_faces = parent
            .meshes
            .get(object.mesh)
            .ok_or_else(|| {
                refused_by(
                    kind,
                    "parent.objects",
                    "An object references a missing mesh",
                )
            })?
            .triangles
            .len();
        domains.push(ObjectDomain {
            parent_mesh: object.mesh,
            parent_faces,
        });
    }
    let mut direct = work.vec::<Option<u32>>(parent_mesh.triangles.len())?;
    direct.resize(parent_mesh.triangles.len(), None);
    let mut class = work.vec::<u8>(parent_mesh.triangles.len())?;
    class.resize(parent_mesh.triangles.len(), 0);
    let mut split_outputs = 0_u64;
    let mut generated = 0_u64;
    for (output, relation) in faces.iter().enumerate() {
        work.step(1)?;
        match *relation {
            FaceOrigin::Unchanged { parent: source } => {
                let index = source as usize;
                let Some(state) = class.get_mut(index) else {
                    return Err(refused_by(
                        kind,
                        &faces_field,
                        "Unchanged parent face is out of range",
                    ));
                };
                if *state != 0 || output > u32::MAX as usize {
                    return Err(refused_by(
                        kind,
                        &faces_field,
                        "Duplicate or unrepresentable unchanged face",
                    ));
                }
                if !exact_face(parent_mesh, index, &mesh, output) {
                    return Err(refused_by(
                        kind,
                        &faces_field,
                        format!("Unchanged parent face {index} lost exact corner or row data"),
                    ));
                }
                *state = 1;
                direct[index] = Some(output as u32);
            }
            FaceOrigin::Split { parent: source } => {
                let Some(state) = class.get_mut(source as usize) else {
                    return Err(refused_by(
                        kind,
                        &faces_field,
                        "Split parent face is out of range",
                    ));
                };
                if *state == 1 {
                    return Err(refused_by(
                        kind,
                        &faces_field,
                        "A parent face is both split and unchanged",
                    ));
                }
                *state = 2;
                split_outputs += 1;
            }
            FaceOrigin::Generated { .. } => generated += 1,
        }
    }
    work.step((class.len() as u64).saturating_mul(3))?;
    let counts = Counts {
        unchanged: class.iter().filter(|&&state| state == 1).count() as u64,
        split_parents: class.iter().filter(|&&state| state == 2).count() as u64,
        removed: class.iter().filter(|&&state| state == 0).count() as u64,
        split_outputs,
        generated,
    };
    check(&counts, &class, work)?;
    let traces_field = format!("{}.split_corners", kind.field);
    if split_corners.len() as u64 != split_outputs {
        return Err(refused_by(
            kind,
            &traces_field,
            format!(
                "{} corner traces do not cover every split output face",
                kind.noun
            ),
        ));
    }
    for (trace, (face, _)) in split_corners.iter().zip(
        faces
            .iter()
            .enumerate()
            .filter(|(_, relation)| matches!(relation, FaceOrigin::Split { .. })),
    ) {
        work.step(1)?;
        if trace.face as usize != face
            || trace.weights.iter().any(|weights| {
                weights
                    .iter()
                    .any(|weight| !weight.is_finite() || *weight < 0.0)
                    || (weights.iter().sum::<f64>() - 1.0).abs() > 1e-12
            })
        {
            return Err(refused_by(
                kind,
                &traces_field,
                format!("Split corner trace for output face {face} is invalid"),
            ));
        }
    }
    work.release((parent_mesh.triangles.len() as u64).saturating_mul(size_of::<u8>() as u64));
    drop(class);

    // A protected face on this object must be a direct unchanged relation; other protected
    // objects retain their original mesh and transform exactly through the bounded clone.
    for &source in protected.faces() {
        work.step(1)?;
        if source.object == object_index {
            let Some(output) = direct[source.face] else {
                return Err(refused_by(
                    kind,
                    "protected",
                    format!(
                        "Protected object {} face {} is split or removed by this {}",
                        source.object, source.face, kind.field
                    ),
                ));
            };
            if !exact_face(parent_mesh, source.face, &mesh, output as usize) {
                return Err(refused_by(
                    kind,
                    "protected",
                    format!(
                        "Protected object {} face {} changed",
                        source.object, source.face
                    ),
                ));
            }
        }
    }
    work.check()?;

    // An unshared mesh is replaced in its slot. A shared mesh is retained for the
    // other instances and the output moves into one appended slot.
    let candidate_clone_bytes = parent_bytes
        .checked_add(size_of::<Mesh>() as u64)
        .ok_or_else(|| budget("max_bytes"))?;
    work.admit(candidate_clone_bytes)?;
    if shared {
        // Admit the suffix and new ID before formatting; no duplicate mesh ID.
        work.admit(64)?;
        let suffix = format!(
            "~{}-object{object_index}-mesh{current_mesh_index}",
            kind.field
        );
        let new_id_len = mesh
            .id
            .len()
            .checked_add(suffix.len())
            .ok_or_else(|| budget("max_bytes"))?;
        work.admit(new_id_len as u64)?;
        let new_id = format!("{}{}", mesh.id, suffix);
        work.step(parent.meshes.len() as u64)?;
        if parent.meshes.iter().any(|mesh| mesh.id == new_id) {
            return Err(refused_by(
                kind,
                "mesh.id",
                format!(
                    "The generated {} mesh ID {new_id:?} already exists",
                    kind.field
                ),
            ));
        }
        mesh.id = new_id;
    }
    let output_faces = faces.len() as u64;
    let mut asset = clone_for_append(parent, (!shared).then_some(parent_mesh_index), work)?;
    if shared {
        asset.meshes.push(mesh);
        asset.objects[object_index].mesh = current_mesh_index;
    } else {
        asset.meshes[parent_mesh_index] = mesh;
    }
    work.check()?;

    let mapping = CutMembershipMap {
        selected_object: object_index,
        selected_mesh: current_mesh_index,
        domains,
        selected_direct: direct,
    };
    let summary = CutCandidateSummary {
        selected_object: object_index,
        parent_mesh: parent_mesh_index,
        current_mesh: current_mesh_index,
        parent_faces: parent_mesh.triangles.len() as u64,
        output_faces,
        unchanged_faces: counts.unchanged,
        split_parent_faces: counts.split_parents,
        split_output_faces: counts.split_outputs,
        removed_parent_faces: counts.removed,
        generated_faces: counts.generated,
        protected_faces_exact: protected.len() as u64,
        protected_corners_exact: (protected.len() as u64).saturating_mul(3),
        parent_admitted_bytes: parent_bytes,
        candidate_clone_admitted_bytes: candidate_clone_bytes,
        work_steps: work.steps(),
        peak_bytes: work.peak_bytes(),
        resident_bytes: work.resident_bytes(),
        semantic_transfer: "direct unchanged faces only; split or removed direct membership is unresolved, not proof that split faces vanished",
    };
    Ok(Installed {
        asset,
        mapping,
        faces,
        split_corners,
        summary,
    })
}

/// Prepare one whole-object cut without mutating or publishing the parent. The supplied
/// `Work` accounts for the already-live parent and borrowed face sets as well as this output.
pub fn prepare_cut(
    parent: &ModelAsset,
    whole_object: &FaceSet,
    protected: &FaceSet,
    params: &CutParams,
    work: &mut Work,
) -> ModelResult<CutCandidate> {
    work.check()?;
    let parent_bytes = asset_resident_bytes(parent)?;
    work.admit(parent_bytes)?;
    work.admit(whole_object.allocated_bytes())?;
    work.admit(protected.allocated_bytes())?;
    validate_set(parent, whole_object, "whole_object", work)?;
    validate_set(parent, protected, "protected", work)?;
    let (object_index, parent_mesh_index) = selected_object(parent, whole_object)?;
    let place = placement(parent, object_index, parent_mesh_index, work)?;
    let parent_mesh = &parent.meshes[parent_mesh_index];
    let object = &parent.objects[object_index];

    // The kernel evaluates the canonical local mesh through exactly this world transform.
    // Its cloned mesh ID is live while the original remains borrowed.
    work.admit(parent_mesh.id.capacity() as u64)?;
    let CutResult {
        mesh,
        faces,
        split_corners,
        report,
    } = cut_mesh(
        parent_mesh,
        &object.transform,
        parent.materials.len(),
        params,
        work,
    )?;
    let installed = install_local(
        CUT,
        parent,
        protected,
        object_index,
        parent_mesh_index,
        place,
        parent_bytes,
        LocalOutput {
            mesh,
            faces,
            split_corners,
        },
        |counts, _, _| {
            if counts.unchanged != report.faces_unchanged
                || counts.split_parents != report.faces_split
                || counts.removed != report.faces_removed
                || counts.split_outputs != report.split_output_faces
                || counts.generated != report.cap_faces + report.wall_faces + report.bottom_faces
            {
                return Err(refused(
                    "cut.report",
                    "Cut relation counts disagree with the geometry",
                ));
            }
            Ok(())
        },
        work,
    )?;
    Ok(CutCandidate {
        asset: installed.asset,
        mapping: installed.mapping,
        faces: installed.faces,
        split_corners: installed.split_corners,
        report,
        summary: installed.summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Material, ModelObject, Texture};
    use crate::modeller::operations::{Closure, CutPlane, EditLimits, GeneratedStyle, KeepSide};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn cube() -> ModelAsset {
        let positions = vec![
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
            [-1.0, -1.0, 2.0],
            [1.0, -1.0, 2.0],
            [1.0, 1.0, 2.0],
            [-1.0, 1.0, 2.0],
        ];
        let triangles = vec![
            [0, 2, 1],
            [0, 3, 2], // bottom, removed
            [4, 5, 6],
            [4, 6, 7], // top, exact protected rows
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7], // sides, split
        ];
        let corner_count = triangles.len() * 3;
        let mesh = Mesh {
            id: "cube".into(),
            positions,
            triangles,
            corner_normals: Some(vec![[0.0, 0.0, 1.0]; corner_count]),
            corner_uv0: Some(
                (0..corner_count)
                    .map(|i| [i as f64 / 100.0, (i % 3) as f64 / 3.0])
                    .collect(),
            ),
            corner_colours: Some(
                (0..corner_count)
                    .map(|i| [i as f64 / 100.0, 0.2, 0.3, 1.0])
                    .collect(),
            ),
            face_materials: vec![Some(0); 12],
        };
        let mut selected_transform = IDENTITY;
        selected_transform[2][3] = 10.0;
        let mut other_transform = IDENTITY;
        other_transform[0][3] = 20.0;
        let mut provenance = IDENTITY;
        provenance[2][3] = 500.0; // Provenance only; must not move this world cut.
        ModelAsset {
            meshes: vec![mesh],
            objects: vec![
                ModelObject {
                    id: "selected".into(),
                    name: "cut me".into(),
                    mesh: 0,
                    transform: selected_transform,
                },
                ModelObject {
                    id: "other".into(),
                    name: "preserve me".into(),
                    mesh: 0,
                    transform: other_transform,
                },
            ],
            materials: vec![Material {
                name: "body".into(),
                definition: serde_json::json!({"base_colour": [0.2, 0.3, 0.4, 1.0]}),
            }],
            textures: vec![Texture {
                name: "original".into(),
                mime_type: "application/octet-stream".into(),
                bytes: vec![0, 255, 7, 9],
            }],
            source_to_mm_z_up: provenance,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    fn face(object: usize, index: usize) -> FaceRef {
        FaceRef {
            object,
            mesh: 0,
            face: index,
        }
    }

    fn whole(parent: &ModelAsset) -> FaceSet {
        FaceSet::from_faces(parent, (0..12).map(|index| face(0, index))).unwrap()
    }

    fn params() -> CutParams {
        CutParams {
            plane: CutPlane {
                point_mm: [0.0, 0.0, 11.0],
                normal: [0.0, 0.0, 1.0],
            },
            keep: KeepSide::Positive,
            snap_tolerance_mm: 1e-9,
            closure: Closure::Cap,
            style: GeneratedStyle {
                material: Some(0),
                colour: Some([0.2, 0.3, 0.4, 1.0]),
            },
            max_loop_vertices: 64,
            max_miter_ratio: 4.0,
        }
    }

    #[test]
    fn cut_realizes_only_selected_instance_and_maps_only_exact_survivors() {
        let parent = cube();
        let before = parent.clone();
        let selected = whole(&parent);
        let protected = FaceSet::from_faces(&parent, [face(0, 2), face(0, 3), face(1, 0)]).unwrap();
        let mut work = Work::new(&EditLimits::default()).unwrap();
        let candidate = prepare_cut(&parent, &selected, &protected, &params(), &mut work).unwrap();
        assert_eq!(parent, before, "the borrowed parent must remain exact");
        assert_eq!(candidate.asset.meshes.len(), 2);
        assert_eq!(candidate.asset.meshes[0], parent.meshes[0]);
        assert_eq!(candidate.asset.objects[1], parent.objects[1]);
        assert_eq!(candidate.asset.objects[0].mesh, 1);
        assert_eq!(candidate.asset.materials, parent.materials);
        assert_eq!(candidate.asset.textures, parent.textures);
        assert_eq!(candidate.asset.source_to_mm_z_up, parent.source_to_mm_z_up);
        assert_eq!(candidate.summary.protected_faces_exact, 3);
        assert_eq!(candidate.summary.removed_parent_faces, 2);
        assert!(candidate.summary.split_parent_faces > 0);
        assert!(candidate.summary.generated_faces > 0);
        let cut_start = parent.meshes[0].positions.len();
        let cut_end = cut_start + candidate.report.new_cut_vertices as usize;
        assert!(cut_end > cut_start);
        assert!(
            candidate.asset.meshes[1].positions[cut_start..cut_end]
                .iter()
                .all(|position| position[2] == 1.0)
        ); // object Z +10 => world plane Z 11
        assert_eq!(
            candidate.split_corners.len() as u64,
            candidate.summary.split_output_faces
        );
        assert_eq!(candidate.mapping.map(face(0, 0)), None);
        assert_eq!(candidate.mapping.map(face(0, 4)), None);
        let top = candidate.mapping.map(face(0, 2)).unwrap();
        assert_eq!(top.object, 0);
        assert_eq!(top.mesh, 1);
        assert!(exact_face(
            &parent.meshes[0],
            2,
            &candidate.asset.meshes[1],
            top.face
        ));
        assert_eq!(candidate.mapping.map(face(1, 0)), Some(face(1, 0)));
        assert_eq!(candidate.mapping.map(face(9, 0)), None);
        assert_eq!(candidate.summary.work_steps, work.steps());
        assert_eq!(candidate.summary.peak_bytes, work.peak_bytes());
    }

    #[test]
    fn unshared_mesh_reuses_slot_across_two_cuts_without_dead_copies() {
        let mut parent = cube();
        parent.objects.truncate(1);
        let before = parent.clone();
        let selected = whole(&parent);
        let protected = FaceSet::from_faces(&parent, [face(0, 2), face(0, 3)]).unwrap();
        let mut limits = EditLimits::default();
        limits.max_realized_meshes = 0; // no copy is needed for an unshared mesh
        let mut work = Work::new(&limits).unwrap();
        let first = prepare_cut(&parent, &selected, &protected, &params(), &mut work).unwrap();
        assert_eq!(parent, before);
        assert_eq!(first.asset.meshes.len(), 1);
        assert_eq!(first.asset.objects[0].mesh, 0);
        assert_eq!(first.asset.meshes[0].id, "cube");
        assert_eq!(first.summary.current_mesh, 0);
        let top = first.mapping.map(face(0, 2)).unwrap();
        assert!(exact_face(
            &parent.meshes[0],
            2,
            &first.asset.meshes[0],
            top.face
        ));
        let first_asset = first.asset;
        let selected = FaceSet::from_faces(
            &first_asset,
            (0..first_asset.meshes[0].triangles.len()).map(|face| FaceRef {
                object: 0,
                mesh: 0,
                face,
            }),
        )
        .unwrap();
        let mut later = params();
        later.plane.point_mm[2] = 11.5;
        let empty = FaceSet::from_faces(&first_asset, []).unwrap();
        let mut work = Work::new(&limits).unwrap();
        let second = prepare_cut(&first_asset, &selected, &empty, &later, &mut work).unwrap();
        assert_eq!(second.asset.meshes.len(), 1);
        assert_eq!(second.asset.objects[0].mesh, 0);
        assert_eq!(second.asset.meshes[0].id, "cube");
        assert_eq!(first_asset.meshes.len(), 1);
        assert!(second.summary.removed_parent_faces > 0);
    }

    #[test]
    fn partial_selection_and_protected_split_refuse_without_parent_mutation() {
        let parent = cube();
        let before = parent.clone();
        let partial = FaceSet::from_faces(&parent, [face(0, 2)]).unwrap();
        let empty = FaceSet::from_faces(&parent, []).unwrap();
        let mut work = Work::new(&EditLimits::default()).unwrap();
        let error = prepare_cut(&parent, &partial, &empty, &params(), &mut work)
            .err()
            .unwrap();
        assert_eq!(error.code, "edit_cut_refused");
        assert_eq!(error.field.as_deref(), Some("whole_object"));
        let split = FaceSet::from_faces(&parent, [face(0, 4)]).unwrap();
        let mut work = Work::new(&EditLimits::default()).unwrap();
        let error = prepare_cut(&parent, &whole(&parent), &split, &params(), &mut work)
            .err()
            .unwrap();
        assert_eq!(error.code, "edit_cut_refused");
        assert_eq!(error.field.as_deref(), Some("protected"));
        assert!(error.message.contains("face 4"));
        assert_eq!(parent, before);
    }

    #[test]
    fn parent_output_budget_and_cancellation_refuse() {
        let parent = cube();
        let selected = whole(&parent);
        let protected = FaceSet::from_faces(&parent, []).unwrap();
        let mut limits = EditLimits::default();
        limits.max_bytes = asset_resident_bytes(&parent).unwrap() + 1;
        let mut work = Work::new(&limits).unwrap();
        let error = prepare_cut(&parent, &selected, &protected, &params(), &mut work)
            .err()
            .unwrap();
        assert_eq!(error.code, "edit_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_bytes"));

        let cancelled = Arc::new(AtomicBool::new(false));
        let limits = EditLimits {
            cancellation: Some(cancelled.clone()),
            ..EditLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        cancelled.store(true, Ordering::Relaxed);
        let error = prepare_cut(&parent, &selected, &protected, &params(), &mut work)
            .err()
            .unwrap();
        assert_eq!(error.code, "edit_cancelled");
        assert_eq!(work.resident_bytes(), 0);
    }
}
