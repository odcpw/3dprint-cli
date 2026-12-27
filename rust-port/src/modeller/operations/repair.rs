//! Selected exact cleanup for one already-realized mesh. This kernel does not infer an
//! opening, stitch a seam, move a vertex, or repair an intersection. The caller binds the
//! selected/protected parent faces to a revision and handles object instances and world checks.
use super::{Work, budget, edit_error, invalid};
use crate::modeller::mesh::{Mesh, ModelResult};
use crate::modeller::select::FaceSet;
use serde::{Deserialize, Serialize};
use std::mem::size_of;

type PositionKey = [u64; 3];
type TriangleKey = [PositionKey; 3];
type IndexedFace = (TriangleKey, u32);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RepairParams {
    ExactCleanup,
    LocalStitch {
        stitches: Vec<super::repair_stitch::StitchRequest>,
        #[serde(default)]
        flaps: Vec<crate::modeller::spatial::FaceRef>,
        #[serde(default)]
        protected_edges: Vec<super::repair_stitch::ProtectedEdge>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "relation", rename_all = "snake_case")]
pub enum RepairFaceOrigin {
    /// Exact parent triangle row, face material and all three corner rows. Exact cleanup
    /// only removes faces, so this is the only relation it emits.
    Unchanged { parent: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum RemovedReason {
    ExactZeroArea,
    /// Explanation only: removal is NOT a lineage edge or feature transfer to survivor.
    ExactDuplicate {
        survivor: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct RemovedFace {
    pub parent: u32,
    pub reason: RemovedReason,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RepairEffect {
    pub kind: &'static str,
    pub frame: &'static str,
    pub input_faces: u64,
    pub selected_faces: u64,
    pub output_faces: u64,
    pub removed_zero_area: u64,
    pub removed_exact_duplicates: u64,
    pub generated_faces: u64,
    pub positions_retained: u64,
    pub max_displacement_mm: f64,
    pub work_steps: u64,
    pub peak_admitted_bytes: u64,
    pub does_not_establish: &'static [&'static str],
}

#[derive(Clone, Debug, PartialEq)]
pub struct RepairResult {
    pub mesh: Mesh,
    /// One exact parent relation for each output face, in output order.
    pub faces: Vec<RepairFaceOrigin>,
    /// Selected parent faces not in the output. Never mapped onto the duplicate survivor.
    pub removed_parent_faces: Vec<RemovedFace>,
    pub effect: RepairEffect,
}

const DOES_NOT_ESTABLISH: &[&str] = &[
    "manifoldness, winding coherence or absence of intersection (run all FM04 checks)",
    "semantic feature survival for a removed parent face",
    "repair of gaps, nonzero-area slivers, near duplicates or authored openings",
];

fn refused(face: u32, reason: &str) -> crate::modeller::mesh::ModelError {
    edit_error(
        "edit_repair_refused",
        "faces",
        format!("selected parent face {face}: {reason}"),
        1,
    )
}

fn checked_bytes(n: usize, width: u64) -> ModelResult<u64> {
    (n as u64)
        .checked_mul(width)
        .ok_or_else(|| budget("max_bytes"))
}

fn sort_steps(n: usize) -> ModelResult<u64> {
    let levels = (usize::BITS - n.saturating_sub(1).leading_zeros()) as u64;
    checked_bytes(n, 2 * levels + 8)
}

fn position_key(p: [f64; 3]) -> PositionKey {
    p.map(|v| (v + 0.0).to_bits()) // canonicalize -0.0, as native exact-position topology does
}

fn keys(mesh: &Mesh, face: usize) -> [PositionKey; 3] {
    mesh.triangles[face].map(|i| position_key(mesh.positions[i as usize]))
}

fn sorted_key(mut corners: [PositionKey; 3]) -> TriangleKey {
    corners.sort_unstable();
    corners
}

/// `robust::orient2d` uses subtraction tails as well as rounded differences. Bound every
/// ORIGINAL nonzero coordinate, including a tiny lost operand: [2^-400, 2^400] ensures the
/// expansion's products and tails cannot underflow or overflow. This is a representability
/// refusal, never a cleanup distance tolerance.
fn exact_zero_area(corners: [[f64; 3]; 3], face: u32) -> ModelResult<bool> {
    let lo = 2.0_f64.powi(-400);
    let hi = 2.0_f64.powi(400);
    for &coordinate in corners.iter().flatten() {
        if !coordinate.is_finite() || (coordinate != 0.0 && !(lo..=hi).contains(&coordinate.abs()))
        {
            return Err(refused(
                face,
                "coordinate range prevents exact area classification",
            ));
        }
    }
    let k = corners.map(position_key);
    if k[0] == k[1] || k[1] == k[2] || k[0] == k[2] {
        return Ok(true);
    }
    for drop in 0..3 {
        let c = |p: [f64; 3]| robust::Coord {
            x: p[(drop + 1) % 3],
            y: p[(drop + 2) % 3],
        };
        let orientation = robust::orient2d(c(corners[0]), c(corners[1]), c(corners[2]));
        if !orientation.is_finite() {
            return Err(refused(
                face,
                "exact area predicate was numerically unrepresentable",
            ));
        }
        if orientation != 0.0 {
            return Ok(false);
        }
    }
    Ok(true)
}

#[derive(Clone, Copy, Debug)]
enum Conflict {
    Winding,
    Material,
    CornerNormal,
    CornerUv,
    CornerColour,
}

impl Conflict {
    fn message(self) -> &'static str {
        match self {
            Self::Winding => "opposite or incompatible corner winding",
            Self::Material => "different face material",
            Self::CornerNormal => "different authored corner normal",
            Self::CornerUv => "different authored corner UV",
            Self::CornerColour => "different authored corner colour",
        }
    }
}

fn same_bits<const N: usize>(a: [f64; N], b: [f64; N]) -> bool {
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| x.to_bits() == y.to_bits())
}

fn conflict(mesh: &Mesh, reference: usize, other: usize) -> Option<Conflict> {
    let a = keys(mesh, reference);
    let b = keys(mesh, other);
    let Some(rotation) = (0..3).find(|&r| (0..3).all(|i| b[i] == a[(i + r) % 3])) else {
        return Some(Conflict::Winding);
    };
    if mesh.face_materials[reference] != mesh.face_materials[other] {
        return Some(Conflict::Material);
    }
    for i in 0..3 {
        let left = 3 * reference + (i + rotation) % 3;
        let right = 3 * other + i;
        if mesh
            .corner_normals
            .as_ref()
            .is_some_and(|v| !same_bits(v[left], v[right]))
        {
            return Some(Conflict::CornerNormal);
        }
        if mesh
            .corner_uv0
            .as_ref()
            .is_some_and(|v| !same_bits(v[left], v[right]))
        {
            return Some(Conflict::CornerUv);
        }
        if mesh
            .corner_colours
            .as_ref()
            .is_some_and(|v| !same_bits(v[left], v[right]))
        {
            return Some(Conflict::CornerColour);
        }
    }
    None
}

fn validate(
    mesh: &Mesh,
    object: usize,
    selected: &[u32],
    protected: &FaceSet,
    work: &mut Work,
) -> ModelResult<()> {
    work.check()?;
    let n = mesh.triangles.len();
    let corners = n.checked_mul(3).ok_or_else(|| budget("max_bytes"))?;
    if selected.is_empty() {
        return Err(invalid(
            "selected",
            "Require nonempty sorted unique parent face IDs in range",
        ));
    }
    for (i, &face) in selected.iter().enumerate() {
        work.step(1)?;
        if face as usize >= n || (i > 0 && selected[i - 1] >= face) {
            return Err(invalid(
                "selected",
                "Require nonempty sorted unique parent face IDs in range",
            ));
        }
    }
    if n > u32::MAX as usize || mesh.positions.len() > u32::MAX as usize {
        return Err(budget("max_bytes"));
    }
    if mesh.face_materials.len() != n
        || mesh
            .corner_normals
            .as_ref()
            .is_some_and(|v| v.len() != corners)
        || mesh.corner_uv0.as_ref().is_some_and(|v| v.len() != corners)
        || mesh
            .corner_colours
            .as_ref()
            .is_some_and(|v| v.len() != corners)
    {
        return Err(invalid(
            "mesh",
            "Face/corner attribute tables disagree with triangles",
        ));
    }
    for p in &mesh.positions {
        work.step(1)?;
        if p.iter().any(|x| !x.is_finite()) {
            return Err(invalid("mesh.positions", "Nonfinite source coordinate"));
        }
    }
    for triangle in &mesh.triangles {
        work.step(1)?;
        if triangle.iter().any(|&i| i as usize >= mesh.positions.len()) {
            return Err(invalid(
                "mesh.triangles",
                "Source triangle has an invalid position index",
            ));
        }
    }
    // The parent's FaceSet is sorted object/mesh/face. Same-object references to multiple
    // meshes are stale for this already-realized object and cannot be silently filtered.
    let refs = protected.faces();
    let start = refs.partition_point(|f| f.object < object);
    let rest = &refs[start..];
    let end = rest.partition_point(|f| f.object == object);
    let local = &rest[..end];
    for (i, pair) in local.windows(2).enumerate() {
        work.step(1)?;
        if i % 4096 == 0 {
            work.check()?;
        }
        if pair[0].mesh != pair[1].mesh {
            return Err(invalid(
                "protected",
                "Same-object protected faces name multiple meshes",
            ));
        }
    }
    let mut p = 0;
    for &face in selected {
        work.step(1)?;
        while p < local.len() && local[p].face < face as usize {
            work.step(1)?;
            p += 1;
        }
        if p < local.len() && local[p].face == face as usize {
            return Err(refused(
                face,
                "selected face belongs to a protected feature",
            ));
        }
    }
    Ok(())
}

fn repair_inner(
    mesh: &Mesh,
    object: usize,
    selected: &[u32],
    protected: &FaceSet,
    params: &RepairParams,
    work: &mut Work,
) -> ModelResult<RepairResult> {
    let start_steps = work.steps();
    validate(mesh, object, selected, protected, work)?;
    match params {
        RepairParams::ExactCleanup => {}
        RepairParams::LocalStitch { .. } => {
            return Err(invalid(
                "parameters.kind",
                "Local stitching requires the topology-changing repair candidate.",
            ));
        }
    }
    let n = mesh.triangles.len();
    // One admitted 80-byte tuple per parent face. In-place sorting avoids the sparse-node
    // allocation uncertainty of an ordered map. The key groups are deterministic.
    let index_charge = checked_bytes(n, size_of::<IndexedFace>() as u64)?;
    let mut index = work.vec::<IndexedFace>(n)?;
    for face in 0..n {
        work.step(1)?;
        index.push((sorted_key(keys(mesh, face)), face as u32));
    }
    work.step(sort_steps(n)?)?;
    work.check()?;
    index.sort_unstable();
    work.check()?;

    let mut removed = work.vec::<RemovedFace>(selected.len())?;
    let mut zero = 0_u64;
    let mut duplicate = 0_u64;
    let selected_lookup_steps =
        (usize::BITS - selected.len().saturating_sub(1).leading_zeros()) as u64 + 1;
    let mut begin = 0;
    while begin < index.len() {
        work.check()?;
        let mut end = begin + 1;
        while end < index.len() && index[end].0 == index[begin].0 {
            work.step(1)?;
            end += 1;
        }
        let group = &index[begin..end];
        // Within one key the tuple sort orders parent IDs, so first is stable lowest.
        let mut first_selected = None;
        let mut first_unselected = None;
        for &(_, face) in group {
            work.step(selected_lookup_steps)?;
            if selected.binary_search(&face).is_ok() {
                first_selected.get_or_insert(face);
            } else {
                first_unselected.get_or_insert(face);
            }
        }
        if let Some(first) = first_selected {
            let p = mesh.triangles[first as usize].map(|i| mesh.positions[i as usize]);
            if exact_zero_area(p, first)? {
                // A zero-area face needs no duplicate survivor. Winding/corner assignments
                // among zero-area copies cannot change the validity of deleting it.
                for &(_, face) in group {
                    work.step(selected_lookup_steps)?;
                    if selected.binary_search(&face).is_ok() {
                        removed.push(RemovedFace {
                            parent: face,
                            reason: RemovedReason::ExactZeroArea,
                        });
                        zero += 1;
                    }
                }
            } else if group.len() > 1 {
                let reference = group[0].1;
                for &(_, other) in &group[1..] {
                    work.step(1)?;
                    if let Some(issue) = conflict(mesh, reference as usize, other as usize) {
                        return Err(refused(
                            first,
                            &format!(
                                "exact-coordinate duplicate conflicts with parent face {other}: {}",
                                issue.message()
                            ),
                        ));
                    }
                }
                let survivor = first_unselected.unwrap_or(first);
                for &(_, face) in group {
                    work.step(selected_lookup_steps)?;
                    if face != survivor && selected.binary_search(&face).is_ok() {
                        removed.push(RemovedFace {
                            parent: face,
                            reason: RemovedReason::ExactDuplicate { survivor },
                        });
                        duplicate += 1;
                    }
                }
            }
        }
        begin = end;
    }
    work.step(sort_steps(removed.len())?)?;
    work.check()?;
    removed.sort_unstable_by_key(|entry| entry.parent);
    drop(index);
    work.release(index_charge);
    work.check()?;
    if removed.is_empty() {
        return Err(edit_error(
            "edit_repair_no_effect",
            "selected",
            "No selected parent face is an exact zero-area or compatible exact-coordinate duplicate",
            1,
        ));
    }
    let kept = n - removed.len();
    let mut positions = work.vec::<[f64; 3]>(mesh.positions.len())?;
    positions.extend_from_slice(&mesh.positions);
    work.step(mesh.positions.len() as u64)?;
    let mut triangles = work.vec::<[u32; 3]>(kept)?;
    let mut materials = work.vec::<Option<u32>>(kept)?;
    let corner_count = kept.checked_mul(3).ok_or_else(|| budget("max_bytes"))?;
    let mut normals = mesh
        .corner_normals
        .as_ref()
        .map(|_| work.vec::<[f64; 3]>(corner_count))
        .transpose()?;
    let mut uvs = mesh
        .corner_uv0
        .as_ref()
        .map(|_| work.vec::<[f64; 2]>(corner_count))
        .transpose()?;
    let mut colours = mesh
        .corner_colours
        .as_ref()
        .map(|_| work.vec::<[f64; 4]>(corner_count))
        .transpose()?;
    let mut origins = work.vec::<RepairFaceOrigin>(kept)?;
    let mut removed_i = 0;
    for face in 0..n {
        work.step(4)?;
        if removed_i < removed.len() && removed[removed_i].parent as usize == face {
            removed_i += 1;
            continue;
        }
        triangles.push(mesh.triangles[face]);
        materials.push(mesh.face_materials[face]);
        origins.push(RepairFaceOrigin::Unchanged {
            parent: face as u32,
        });
        let range = 3 * face..3 * face + 3;
        if let (Some(out), Some(input)) = (&mut normals, &mesh.corner_normals) {
            out.extend_from_slice(&input[range.clone()]);
        }
        if let (Some(out), Some(input)) = (&mut uvs, &mesh.corner_uv0) {
            out.extend_from_slice(&input[range.clone()]);
        }
        if let (Some(out), Some(input)) = (&mut colours, &mesh.corner_colours) {
            out.extend_from_slice(&input[range]);
        }
    }
    work.admit(mesh.id.capacity() as u64)?;
    let out = Mesh {
        id: mesh.id.clone(),
        positions,
        triangles,
        corner_normals: normals,
        corner_uv0: uvs,
        corner_colours: colours,
        face_materials: materials,
    };
    work.check()?;
    let effect = RepairEffect {
        kind: "exact_cleanup",
        frame: "mesh_local_exact_coordinates",
        input_faces: n as u64,
        selected_faces: selected.len() as u64,
        output_faces: kept as u64,
        removed_zero_area: zero,
        removed_exact_duplicates: duplicate,
        generated_faces: 0,
        positions_retained: mesh.positions.len() as u64,
        max_displacement_mm: 0.0,
        work_steps: work.steps() - start_steps,
        peak_admitted_bytes: work.peak_bytes(),
        does_not_establish: DOES_NOT_ESTABLISH,
    };
    Ok(RepairResult {
        mesh: out,
        faces: origins,
        removed_parent_faces: removed,
        effect,
    })
}

/// Exact-only removal. `selected` is sorted unique parent face IDs. `protected` is the
/// caller's verified parent FaceSet; any selected protected face refuses. The caller must
/// realize the selected object if its mesh is shared, then validate output lineage and all
/// required world checks before publication. Input parent memory is admitted by the caller;
/// returned mesh/relation/removal buffers stay charged to `work` on success.
pub fn repair_mesh(
    mesh: &Mesh,
    object: usize,
    selected: &[u32],
    protected: &FaceSet,
    params: &RepairParams,
    work: &mut Work,
) -> ModelResult<RepairResult> {
    let before = work.resident_bytes();
    let result = repair_inner(mesh, object, selected, protected, params, work);
    if result.is_err() {
        work.release(work.resident_bytes().saturating_sub(before));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{IDENTITY, ModelAsset, ModelObject};
    use crate::modeller::operations::EditLimits;
    use crate::modeller::spatial::FaceRef;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn mesh() -> Mesh {
        let a = [0., 0., 0.];
        let b = [1., 0., 0.];
        let c = [0., 1., 0.];
        let positions = vec![
            a,
            b,
            c,
            b,
            c,
            a,
            [0., 0., 0.],
            [1., 0., 0.],
            [2., 0., 0.],
            [0., 0., 1.],
            [1., 0., 1.],
            [0., 1., 1.],
        ];
        let uv_a = [0., 0.];
        let uv_b = [1., 0.];
        let uv_c = [0., 1.];
        Mesh {
            id: "analytic".into(),
            positions,
            triangles: vec![[0, 1, 2], [3, 4, 5], [6, 7, 8], [9, 10, 11]],
            corner_normals: Some(vec![[0., 0., 1.]; 12]),
            corner_uv0: Some(vec![
                uv_a,
                uv_b,
                uv_c,
                uv_b,
                uv_c,
                uv_a,
                [0., 0.],
                [0.5, 0.],
                [1., 0.],
                [0., 0.],
                [1., 0.],
                [0., 1.],
            ]),
            corner_colours: Some(vec![[1., 0., 0., 1.]; 12]),
            face_materials: vec![Some(1), Some(1), None, Some(2)],
        }
    }

    fn protected(mesh: &Mesh, faces: &[usize]) -> FaceSet {
        let asset = ModelAsset {
            meshes: vec![mesh.clone()],
            objects: vec![ModelObject {
                id: "o".into(),
                name: "o".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        };
        FaceSet::from_faces(
            &asset,
            faces.iter().map(|&face| FaceRef {
                object: 0,
                mesh: 0,
                face,
            }),
        )
        .unwrap()
    }

    fn work() -> Work {
        Work::new(&EditLimits::default()).unwrap()
    }

    fn cleanup(
        mesh: &Mesh,
        chosen: &[u32],
        protected_faces: &[usize],
    ) -> ModelResult<RepairResult> {
        repair_mesh(
            mesh,
            0,
            chosen,
            &protected(mesh, protected_faces),
            &RepairParams::ExactCleanup,
            &mut work(),
        )
    }

    #[test]
    fn exact_soup_duplicate_and_collinear_face_delete_with_exact_kept_rows() {
        let source = mesh();
        let result = cleanup(&source, &[1, 2], &[]).unwrap();
        assert_eq!(result.mesh.positions, source.positions); // no vertex compaction
        assert_eq!(
            result.mesh.triangles,
            vec![source.triangles[0], source.triangles[3]]
        );
        assert_eq!(result.mesh.face_materials, vec![Some(1), Some(2)]);
        for (output, parent) in [0, 3].into_iter().enumerate() {
            let out = output * 3..output * 3 + 3;
            let old = parent * 3..parent * 3 + 3;
            assert_eq!(
                result.mesh.corner_normals.as_ref().unwrap()[out.clone()],
                source.corner_normals.as_ref().unwrap()[old.clone()]
            );
            assert_eq!(
                result.mesh.corner_uv0.as_ref().unwrap()[out.clone()],
                source.corner_uv0.as_ref().unwrap()[old.clone()]
            );
            assert_eq!(
                result.mesh.corner_colours.as_ref().unwrap()[out],
                source.corner_colours.as_ref().unwrap()[old]
            );
        }
        assert_eq!(
            result.faces,
            vec![
                RepairFaceOrigin::Unchanged { parent: 0 },
                RepairFaceOrigin::Unchanged { parent: 3 }
            ]
        );
        assert_eq!(
            result.removed_parent_faces,
            vec![
                RemovedFace {
                    parent: 1,
                    reason: RemovedReason::ExactDuplicate { survivor: 0 }
                },
                RemovedFace {
                    parent: 2,
                    reason: RemovedReason::ExactZeroArea
                },
            ]
        );
        assert_eq!(
            (
                result.effect.removed_exact_duplicates,
                result.effect.removed_zero_area,
                result.effect.generated_faces,
                result.effect.max_displacement_mm
            ),
            (1, 1, 0, 0.)
        );
    }

    #[test]
    fn selected_only_duplicates_keep_lowest_selected_parent() {
        let source = mesh();
        let result = cleanup(&source, &[0, 1], &[]).unwrap();
        assert_eq!(
            result.removed_parent_faces,
            vec![RemovedFace {
                parent: 1,
                reason: RemovedReason::ExactDuplicate { survivor: 0 },
            }]
        );
        assert_eq!(result.faces[0], RepairFaceOrigin::Unchanged { parent: 0 });
    }

    #[test]
    fn unselected_survivor_wins_even_when_its_parent_id_is_higher() {
        let source = mesh();
        let result = cleanup(&source, &[0], &[]).unwrap();
        assert_eq!(
            result.removed_parent_faces,
            vec![RemovedFace {
                parent: 0,
                reason: RemovedReason::ExactDuplicate { survivor: 1 },
            }]
        );
        assert_eq!(result.faces[0], RepairFaceOrigin::Unchanged { parent: 1 });
        assert_eq!(result.mesh.triangles[0], source.triangles[1]);
    }

    #[test]
    fn protected_unselected_survivor_stays_exact_while_selected_copy_is_removed() {
        let source = mesh();
        let result = cleanup(&source, &[1], &[0]).unwrap();
        assert_eq!(result.faces[0], RepairFaceOrigin::Unchanged { parent: 0 });
        assert_eq!(result.mesh.triangles[0], source.triangles[0]);
        assert_eq!(
            result.removed_parent_faces,
            vec![RemovedFace {
                parent: 1,
                reason: RemovedReason::ExactDuplicate { survivor: 0 },
            }]
        );
    }

    #[test]
    fn zero_area_deletion_does_not_choose_among_conflicting_duplicate_attributes() {
        let mut source = mesh();
        source.positions[9..12].copy_from_slice(&[[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]]);
        // Parent faces 2 and 3 now have the same zero-area coordinates but different
        // material and UV rows. Deleting 2 needs no survivor and leaves 3 bit-exact.
        let result = cleanup(&source, &[2], &[]).unwrap();
        assert_eq!(
            result.removed_parent_faces,
            vec![RemovedFace {
                parent: 2,
                reason: RemovedReason::ExactZeroArea,
            }]
        );
        assert_eq!(result.mesh.triangles[2], source.triangles[3]);
        assert_eq!(result.mesh.face_materials[2], source.face_materials[3]);
        assert_eq!(
            &result.mesh.corner_uv0.as_ref().unwrap()[6..9],
            &source.corner_uv0.as_ref().unwrap()[9..12]
        );
    }

    #[test]
    fn opposite_winding_material_and_uv_seam_each_refuse_without_choosing_a_survivor() {
        let mut opposite = mesh();
        opposite.triangles[1] = [3, 5, 4];
        let error = cleanup(&opposite, &[1], &[]).unwrap_err();
        assert_eq!(error.code, "edit_repair_refused");
        assert!(error.message.contains("winding"), "{error:?}");

        let mut material = mesh();
        material.face_materials[1] = Some(2);
        let error = cleanup(&material, &[1], &[]).unwrap_err();
        assert_eq!(error.code, "edit_repair_refused");
        assert!(error.message.contains("material"), "{error:?}");

        let mut seam = mesh();
        seam.corner_uv0.as_mut().unwrap()[3] = [0.25, 0.];
        let error = cleanup(&seam, &[1], &[]).unwrap_err();
        assert_eq!(error.code, "edit_repair_refused");
        assert!(error.message.contains("UV"), "{error:?}");
    }

    #[test]
    fn protected_duplicate_refuses_before_any_copy_and_unselected_rows_remain_untouched() {
        let source = mesh();
        let mut work = work();
        let error = repair_mesh(
            &source,
            0,
            &[1],
            &protected(&source, &[1]),
            &RepairParams::ExactCleanup,
            &mut work,
        )
        .unwrap_err();
        assert_eq!(error.code, "edit_repair_refused");
        assert!(error.message.contains("protected"), "{error:?}");
        assert_eq!(work.resident_bytes(), 0);
        assert_eq!(source, mesh());
    }

    #[test]
    fn near_duplicate_is_not_exact_and_extreme_area_refuses_instead_of_deleting() {
        let mut near = mesh();
        near.positions[3][0] += f64::EPSILON;
        let error = cleanup(&near, &[1], &[]).unwrap_err();
        assert_eq!(error.code, "edit_repair_no_effect");

        let mut tiny = mesh();
        tiny.positions[6..9].copy_from_slice(&[
            [0., 0., 0.],
            [2.0_f64.powi(-600), 0., 0.],
            [0., 2.0_f64.powi(-600), 0.],
        ]);
        let error = cleanup(&tiny, &[2], &[]).unwrap_err();
        assert_eq!(error.code, "edit_repair_refused");
        assert!(error.message.contains("coordinate range"), "{error:?}");

        // The exact XY determinant is -2^-1100, nonzero. Rounded differences pass the
        // old guard, but the 2^-600 ORIGINAL x coordinate makes robust's tail product
        // underflow; this face must be refused rather than classified zero-area.
        let mut hidden = mesh();
        hidden.positions[6..9].copy_from_slice(&[
            [1., 2.0_f64.powi(-500), 0.],
            [2., 2.0_f64.powi(-499), 0.],
            [2.0_f64.powi(-600), 0., 0.],
        ]);
        let error = cleanup(&hidden, &[2], &[]).unwrap_err();
        assert_eq!(error.code, "edit_repair_refused");
        assert!(error.message.contains("coordinate range"), "{error:?}");
    }

    #[test]
    fn shared_byte_work_and_cancellation_limits_refuse_without_retained_charge() {
        let source = mesh();
        let mut limits = EditLimits {
            max_bytes: 1,
            ..EditLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        let error = repair_mesh(
            &source,
            0,
            &[1],
            &protected(&source, &[]),
            &RepairParams::ExactCleanup,
            &mut work,
        )
        .unwrap_err();
        assert_eq!(error.code, "edit_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_bytes"));
        assert_eq!(work.resident_bytes(), 0);

        let cancelled = Arc::new(AtomicBool::new(true));
        limits.cancellation = Some(cancelled.clone());
        let error = Work::new(&limits).err().unwrap();
        assert_eq!(error.code, "edit_cancelled");
        cancelled.store(false, Ordering::Relaxed);
        limits.max_bytes = EditLimits::default().max_bytes;
        let mut work = Work::new(&limits).unwrap();
        cancelled.store(true, Ordering::Relaxed);
        let error = repair_mesh(
            &source,
            0,
            &[1],
            &protected(&source, &[]),
            &RepairParams::ExactCleanup,
            &mut work,
        )
        .unwrap_err();
        assert_eq!(error.code, "edit_cancelled");
        assert_eq!(work.resident_bytes(), 0);
    }
}
