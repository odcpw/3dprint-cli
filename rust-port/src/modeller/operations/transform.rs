//! Affine transforms of whole objects or complete, disconnected components.
use super::{
    Candidate, DeclaredMapping, EDIT_EFFECT_SCHEMA, Effect, MappingStore, Work, similarity_scale,
};
use crate::modeller::mesh::{IDENTITY, Matrix4, Mesh, ModelError, ModelResult};
use crate::modeller::select::{Connectivity, FaceSet};
use crate::modeller::spatial::FaceRef;
use serde::{Deserialize, Serialize};

fn exact_position() -> Connectivity {
    Connectivity::ExactPosition
}

/// A world-space affine edit. The selected faces must cover entire objects or complete
/// disconnected components; attached partial patches are refused rather than torn.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransformParams {
    Translate {
        delta_mm: [f64; 3],
        #[serde(default = "exact_position")]
        connectivity: Connectivity,
    },
    Rotate {
        axis: [f64; 3],
        degrees: f64,
        pivot_mm: [f64; 3],
        #[serde(default = "exact_position")]
        connectivity: Connectivity,
    },
    Scale {
        factors: [f64; 3],
        pivot_mm: [f64; 3],
        #[serde(default = "exact_position")]
        connectivity: Connectivity,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceParams {
    pub plane_z_mm: f64,
    #[serde(default)]
    pub center_xy_mm: Option<[f64; 2]>,
    #[serde(default = "exact_position")]
    pub connectivity: Connectivity,
}

/// Where a declared whole-object similarity is stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimilarityStore {
    /// Bake the total transform into mesh-local positions (identity object transform after),
    /// as constructive edits and blends require. Needs a pure uniform-scale total transform.
    #[default]
    Bake,
    /// Change only the object transform; local bytes stay identical.
    Instance,
}

/// One declared whole-object similarity: uniform scale about `pivot_mm`, then translation.
/// It is the single transform through which protected faces may move (FM14): they stay
/// unchanged up to this recorded mapping, verified bit-for-bit on the candidate.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimilarityParams {
    pub uniform_scale: f64,
    pub pivot_mm: [f64; 3],
    pub translate_mm: [f64; 3],
    #[serde(default)]
    pub store: SimilarityStore,
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new("edit_invalid", message, 2);
    error.field = Some(field.into());
    error.hint =
        "Use finite millimetre coordinates, a nonzero rotation axis, and positive scales.".into();
    error
}

fn finite3(v: [f64; 3], field: &str) -> ModelResult<[f64; 3]> {
    if !v.iter().all(|x| x.is_finite()) {
        return Err(invalid(field, "all three coordinates must be finite"));
    }
    Ok(v)
}

fn vertex(mesh: &Mesh, index: u32) -> ModelResult<[f64; 3]> {
    let p = mesh
        .positions
        .get(index as usize)
        .copied()
        .ok_or_else(|| invalid("mesh.positions", format!("vertex {index} is out of range")))?;
    finite3(p, "mesh.positions")
}

fn affine(matrix: &Matrix4, field: &str) -> ModelResult<()> {
    if !matrix.iter().flatten().all(|x| x.is_finite()) || matrix[3] != [0.0, 0.0, 0.0, 1.0] {
        return Err(invalid(field, "expected a finite affine matrix"));
    }
    Ok(())
}

fn mul(a: &Matrix4, b: &Matrix4) -> ModelResult<Matrix4> {
    let mut out = IDENTITY;
    for row in 0..3 {
        for col in 0..4 {
            out[row][col] = (0..3).map(|k| a[row][k] * b[k][col]).sum::<f64>()
                + if col == 3 { a[row][3] } else { 0.0 };
            if !out[row][col].is_finite() {
                return Err(invalid("transform", "composed transform is not finite"));
            }
        }
    }
    Ok(out)
}

fn point(matrix: &Matrix4, p: [f64; 3]) -> ModelResult<[f64; 3]> {
    let mut out = [0.0; 3];
    for row in 0..3 {
        out[row] =
            matrix[row][0] * p[0] + matrix[row][1] * p[1] + matrix[row][2] * p[2] + matrix[row][3];
    }
    finite3(out, "transform")
}

fn translate(delta: [f64; 3]) -> ModelResult<Matrix4> {
    finite3(delta, "delta_mm")?;
    let mut matrix = IDENTITY;
    for i in 0..3 {
        matrix[i][3] = delta[i];
    }
    Ok(matrix)
}

fn around_pivot(linear: [[f64; 3]; 3], pivot: [f64; 3]) -> ModelResult<Matrix4> {
    finite3(pivot, "pivot_mm")?;
    let mut matrix = IDENTITY;
    for i in 0..3 {
        matrix[i][..3].copy_from_slice(&linear[i]);
        matrix[i][3] = pivot[i] - (0..3).map(|j| linear[i][j] * pivot[j]).sum::<f64>();
    }
    affine(&matrix, "transform")?;
    Ok(matrix)
}

fn rotate(axis: [f64; 3], degrees: f64, pivot: [f64; 3]) -> ModelResult<Matrix4> {
    finite3(axis, "axis")?;
    if !degrees.is_finite() {
        return Err(invalid("degrees", "rotation angle must be finite"));
    }
    let magnitude = axis.iter().map(|x| x.abs()).fold(0.0_f64, f64::max);
    if magnitude == 0.0 {
        return Err(invalid(
            "axis",
            "rotation axis must have a finite, nonzero length",
        ));
    }
    let reduced = axis.map(|v| v / magnitude);
    let norm = reduced.iter().map(|x| x * x).sum::<f64>().sqrt();
    let [x, y, z] = reduced.map(|v| v / norm);
    let angle = degrees.to_radians();
    let (s, c) = angle.sin_cos();
    let d = 1.0 - c;
    around_pivot(
        [
            [c + x * x * d, x * y * d - z * s, x * z * d + y * s],
            [y * x * d + z * s, c + y * y * d, y * z * d - x * s],
            [z * x * d - y * s, z * y * d + x * s, c + z * z * d],
        ],
        pivot,
    )
}

fn scale(factors: [f64; 3], pivot: [f64; 3]) -> ModelResult<Matrix4> {
    if !factors.iter().all(|x| x.is_finite() && *x > 0.0) {
        return Err(invalid(
            "factors",
            "each scale factor must be finite and positive",
        ));
    }
    around_pivot(
        [
            [factors[0], 0.0, 0.0],
            [0.0, factors[1], 0.0],
            [0.0, 0.0, factors[2]],
        ],
        pivot,
    )
}

/// Inverse of a finite affine instance transform. An existing reflection is valid.
fn inverse(matrix: &Matrix4) -> ModelResult<Matrix4> {
    affine(matrix, "object.transform")?;
    let mut rows = [[0.0_f64; 6]; 3];
    for i in 0..3 {
        rows[i][..3].copy_from_slice(&matrix[i][..3]);
        rows[i][i + 3] = 1.0;
    }
    for col in 0..3 {
        let pivot = (col..3)
            .max_by(|&a, &b| rows[a][col].abs().total_cmp(&rows[b][col].abs()))
            .expect("nonempty pivot range");
        if rows[pivot][col] == 0.0 {
            return Err(invalid("object.transform", "object transform is singular"));
        }
        rows.swap(col, pivot);
        let factor = rows[col][col];
        for j in 0..6 {
            rows[col][j] /= factor;
        }
        for i in 0..3 {
            if i != col {
                let factor = rows[i][col];
                for j in 0..6 {
                    rows[i][j] -= factor * rows[col][j];
                }
            }
        }
    }
    let mut out = IDENTITY;
    for i in 0..3 {
        out[i][..3].copy_from_slice(&rows[i][3..]);
        out[i][3] = -(0..3).map(|j| out[i][j] * matrix[j][3]).sum::<f64>();
    }
    affine(&out, "object.transform")?;
    Ok(out)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Edge {
    a: [u64; 3],
    b: [u64; 3],
    face: usize,
}

pub(super) struct ComponentPlan {
    pub(super) selected: Vec<bool>,
    pub(super) selected_components: u64,
    /// The returned vector remains resident until the caller releases it.
    pub(super) resident_bytes: u64,
}

fn edge_identity(mesh: &Mesh, index: u32, policy: Connectivity) -> ModelResult<[u64; 3]> {
    match policy {
        Connectivity::Indexed => {
            vertex(mesh, index)?;
            Ok([index as u64, 0, 0])
        }
        Connectivity::ExactPosition => {
            let p = vertex(mesh, index)?;
            Ok(p.map(|v| (v + 0.0).to_bits()))
        }
    }
}

fn root_of(parents: &mut [usize], face: usize, work: &mut Work) -> ModelResult<usize> {
    let mut root = face;
    while parents[root] != root {
        work.step(1)?;
        root = parents[root];
    }
    let mut path = face;
    while parents[path] != root {
        work.step(1)?;
        let next = parents[path];
        parents[path] = root;
        path = next;
    }
    Ok(root)
}

/// Same edge definition as `select::graph`: only exactly two uses of an edge join
/// faces, with explicit indexed or exact-position identity. This labels all faces
/// in one object's current mesh, then rejects a selected/unselected mixed component.
pub(super) fn complete_components(
    mesh: &Mesh,
    selected_faces: &[FaceRef],
    policy: Connectivity,
    work: &mut Work,
) -> ModelResult<ComponentPlan> {
    let n = mesh.triangles.len();
    let edge_capacity = n
        .checked_mul(3)
        .ok_or_else(|| invalid("faces", "too many face edges"))?;
    let mut parents: Vec<usize> = work.vec(n)?;
    parents.extend(0..n);
    let mut sizes: Vec<usize> = work.vec(n)?;
    sizes.resize(n, 1);
    let mut selected: Vec<bool> = work.vec(n)?;
    selected.resize(n, false);
    let mut states: Vec<u8> = work.vec(n)?;
    states.resize(n, 0);
    let mut edges: Vec<Edge> = work.vec(edge_capacity)?;
    let resident_bytes = (n as u64).saturating_mul(std::mem::size_of::<bool>() as u64);
    let temporary_bytes = (n as u64)
        .saturating_mul((2 * std::mem::size_of::<usize>() + std::mem::size_of::<u8>()) as u64)
        .saturating_add((edge_capacity as u64).saturating_mul(std::mem::size_of::<Edge>() as u64));

    for face in selected_faces {
        if face.face >= n || selected[face.face] {
            return Err(invalid(
                "faces",
                "selected face is out of range or repeated",
            ));
        }
        selected[face.face] = true;
        work.step(1)?;
    }
    for (face, triangle) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        let ids = [
            edge_identity(mesh, triangle[0], policy)?,
            edge_identity(mesh, triangle[1], policy)?,
            edge_identity(mesh, triangle[2], policy)?,
        ];
        if ids[0] == ids[1] || ids[1] == ids[2] || ids[0] == ids[2] {
            continue;
        }
        for k in 0..3 {
            let (a, b) = (ids[k], ids[(k + 1) % 3]);
            edges.push(Edge {
                a: a.min(b),
                b: a.max(b),
                face,
            });
        }
    }
    work.check()?;
    let sort_passes = usize::BITS - edges.len().max(1).leading_zeros();
    work.step((edges.len() as u64).saturating_mul(sort_passes as u64))?;
    edges.sort_unstable();
    work.check()?;
    let mut start = 0;
    while start < edges.len() {
        work.step(1)?;
        let mut end = start + 1;
        while end < edges.len() && edges[end].a == edges[start].a && edges[end].b == edges[start].b
        {
            work.step(1)?;
            end += 1;
        }
        if end - start == 2 {
            let left = root_of(&mut parents, edges[start].face, work)?;
            let right = root_of(&mut parents, edges[start + 1].face, work)?;
            if left != right {
                let (large, small) = if sizes[left] >= sizes[right] {
                    (left, right)
                } else {
                    (right, left)
                };
                parents[small] = large;
                sizes[large] += sizes[small];
            }
        }
        start = end;
    }
    let mut selected_components = 0;
    for face in 0..n {
        let root = root_of(&mut parents, face, work)?;
        parents[face] = root;
        let state = if selected[face] { 1 } else { 2 };
        if states[root] != 0 && states[root] != state {
            return Err(invalid(
                "faces",
                format!(
                    "selected face {} belongs to an attached component containing unselected faces",
                    face
                ),
            ));
        }
        if states[root] == 0 && state == 1 {
            selected_components += 1;
        }
        states[root] = state;
        work.step(1)?;
    }
    drop(edges);
    drop(sizes);
    drop(states);
    drop(parents);
    work.release(temporary_bytes);
    Ok(ComponentPlan {
        selected,
        selected_components,
        resident_bytes,
    })
}

fn changed(a: [f64; 3], b: [f64; 3]) -> bool {
    a.iter().zip(b).any(|(&x, y)| x != y)
}

fn displacement(a: [f64; 3], b: [f64; 3]) -> ModelResult<f64> {
    let d = (0..3).map(|i| (b[i] - a[i]).powi(2)).sum::<f64>().sqrt();
    if !d.is_finite() {
        return Err(invalid(
            "transform",
            "world displacement is not representable",
        ));
    }
    Ok(d)
}

fn selected_object_count(faces: &[FaceRef]) -> usize {
    faces
        .iter()
        .enumerate()
        .filter(|(i, face)| *i == 0 || faces[*i - 1].object != face.object)
        .count()
}

/// Protected faces may move only as part of a whole-object similarity (rigid motion and/or
/// uniform scale); the mapping is then recorded and re-verified. Anything else refuses.
fn protected_similarity_or_refuse(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    world: &Matrix4,
) -> ModelResult<()> {
    let faces = parent_faces.faces();
    let first_protected = faces.iter().find(|&&f| candidate.protected.contains(f)).copied();
    let Some(face) = first_protected else {
        candidate.work.step(faces.len() as u64)?;
        return Ok(());
    };
    candidate.work.step(faces.len() as u64)?;
    let whole = whole_objects(candidate, faces);
    if !whole {
        return Err(invalid(
            "faces",
            format!(
                "protected parent face {face:?} cannot be changed: only a selection of every face of its object may move it, by a whole-object similarity"
            ),
        ));
    }
    if similarity_scale(world).is_none() {
        return Err(invalid(
            "faces",
            format!(
                "protected parent face {face:?} cannot be changed: a protected object may only be translated, rotated or uniformly scaled"
            ),
        ));
    }
    Ok(())
}

/// Whether the sorted parent selection covers every face of each object it touches.
fn whole_objects(candidate: &Candidate<'_>, faces: &[FaceRef]) -> bool {
    let mut begin = 0;
    while begin < faces.len() {
        let object = faces[begin].object;
        let mut end = begin + 1;
        while end < faces.len() && faces[end].object == object {
            end += 1;
        }
        let total = candidate.parent.meshes[candidate.parent.objects[object].mesh]
            .triangles
            .len();
        if end - begin != total {
            return false;
        }
        begin = end;
    }
    true
}

pub(super) fn protected_refusal(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
) -> ModelResult<()> {
    for &face in parent_faces.faces() {
        candidate.work.step(1)?;
        if candidate.protected.contains(face) {
            return Err(invalid(
                "faces",
                format!("protected parent face {face:?} cannot be changed"),
            ));
        }
    }
    Ok(())
}

pub(super) fn initial_effect(
    candidate: &mut Candidate<'_>,
    operation: &str,
    faces: &[FaceRef],
) -> ModelResult<Effect> {
    candidate.work.step(faces.len() as u64)?;
    let mut effect = Effect {
        schema: EDIT_EFFECT_SCHEMA.into(),
        operation: operation.into(),
        selected_faces: faces.len() as u64,
        intersections: "unchecked".into(),
        ..Effect::default()
    };
    effect.objects = candidate.work.vec(selected_object_count(faces).min(64))?;
    Ok(effect)
}

fn finish_effect(
    candidate: &mut Candidate<'_>,
    effect: &mut Effect,
    start_steps: u64,
    start_realized: usize,
) -> ModelResult<()> {
    if effect.moved_vertices == 0 {
        return Err(ModelError::new(
            "edit_no_change",
            "transform moved no selected surface vertex",
            1,
        ));
    }
    let realized = &candidate.realized[start_realized..];
    effect.realized_meshes = candidate.work.vec(realized.len())?;
    effect.realized_meshes.extend_from_slice(realized);
    effect.work_steps = candidate.work.steps().saturating_sub(start_steps);
    effect.peak_bytes = candidate.work.peak_bytes();
    Ok(())
}

fn apply_world_transform(
    candidate: &mut Candidate<'_>,
    mapped: &FaceSet,
    world: &Matrix4,
    connectivity: Connectivity,
    operation: &str,
    normal_change: bool,
    start_steps: u64,
    start_realized: usize,
) -> ModelResult<Effect> {
    affine(world, "transform")?;
    let faces = mapped.faces();
    let mut effect = initial_effect(candidate, operation, faces)?;
    let mut begin = 0;
    while begin < faces.len() {
        let object = faces[begin].object;
        let mut end = begin + 1;
        while end < faces.len() && faces[end].object == object {
            end += 1;
        }
        let selected = &faces[begin..end];
        let mesh_index = candidate.asset.objects[object].mesh;
        let old_transform = candidate.asset.objects[object].transform;
        affine(&old_transform, "object.transform")?;
        let inverse_object = inverse(&old_transform)?;
        let whole_object = selected.len() == candidate.asset.meshes[mesh_index].triangles.len();
        let position_count = candidate.asset.meshes[mesh_index].positions.len();
        let mut selected_vertices: Vec<bool> = candidate.work.vec(position_count)?;
        selected_vertices.resize(position_count, false);
        let mark_bytes = position_count as u64;
        let mut groups = 1;
        if whole_object {
            for triangle in &candidate.asset.meshes[mesh_index].triangles {
                candidate.work.step(1)?;
                for &vertex in triangle {
                    let slot = selected_vertices.get_mut(vertex as usize).ok_or_else(|| {
                        invalid("mesh.positions", format!("vertex {vertex} is out of range"))
                    })?;
                    *slot = true;
                }
            }
            let next_transform = mul(world, &old_transform)?;
            candidate.work.step(position_count as u64)?;
            for (vertex, &selected_vertex) in selected_vertices.iter().enumerate() {
                if !selected_vertex {
                    continue;
                }
                candidate.work.step(1)?;
                let p = candidate.asset.meshes[mesh_index].positions[vertex];
                let old = point(&old_transform, p)?;
                let new = point(&next_transform, p)?;
                if changed(old, new) {
                    effect.moved_vertices += 1;
                    effect.max_world_displacement_mm = effect
                        .max_world_displacement_mm
                        .max(displacement(old, new)?);
                }
            }
            candidate.asset.objects[object].transform = next_transform;
            if let Some(scale) = similarity_scale(world) {
                // Compose with an earlier declared similarity of this batch, if any.
                let (world_total, parent_transform) = match candidate.declared_for(object) {
                    Some(d) if d.store == MappingStore::Instance => {
                        (mul(world, &d.world_mm)?, d.parent_transform)
                    }
                    Some(_) => {
                        return Err(invalid(
                            "faces",
                            "an object baked by a similarity in this batch cannot be transformed again in the same batch",
                        ));
                    }
                    None => (*world, candidate.parent.objects[object].transform),
                };
                let mapping = DeclaredMapping {
                    object,
                    store: MappingStore::Instance,
                    world_mm: world_total,
                    uniform_scale: similarity_scale(&world_total).unwrap_or(scale),
                    parent_transform,
                    child_transform: next_transform,
                    baked_matrix: None,
                };
                candidate.declare(mapping.clone());
                effect.mappings.push(mapping);
            }
        } else {
            let plan = complete_components(
                &candidate.asset.meshes[mesh_index],
                selected,
                connectivity,
                &mut candidate.work,
            )?;
            groups = plan.selected_components;
            let mut unselected_vertices: Vec<bool> = candidate.work.vec(position_count)?;
            unselected_vertices.resize(position_count, false);
            let mut unselected_points: Vec<[u64; 3]> = candidate.work.vec(position_count)?;
            let boundary_bytes = (position_count as u64).saturating_mul(
                (std::mem::size_of::<bool>() + std::mem::size_of::<[u64; 3]>()) as u64,
            );
            for (face, triangle) in candidate.asset.meshes[mesh_index]
                .triangles
                .iter()
                .enumerate()
            {
                candidate.work.step(1)?;
                for &vertex in triangle {
                    if vertex as usize >= position_count {
                        return Err(invalid(
                            "mesh.positions",
                            format!("vertex {vertex} is out of range"),
                        ));
                    }
                    if plan.selected[face] {
                        selected_vertices[vertex as usize] = true;
                    } else {
                        unselected_vertices[vertex as usize] = true;
                    }
                }
            }
            candidate.work.step(position_count as u64)?;
            for (vertex, &used) in unselected_vertices.iter().enumerate() {
                if used {
                    candidate.work.step(1)?;
                    let p = finite3(
                        candidate.asset.meshes[mesh_index].positions[vertex],
                        "mesh.positions",
                    )?;
                    unselected_points.push(p.map(|v| (v + 0.0).to_bits()));
                }
            }
            let point_sort_passes = usize::BITS - unselected_points.len().max(1).leading_zeros();
            candidate
                .work
                .step((unselected_points.len() as u64).saturating_mul(point_sort_passes as u64))?;
            unselected_points.sort_unstable();
            unselected_points.dedup();
            candidate.work.step(position_count as u64)?;
            for (vertex, &used) in selected_vertices.iter().enumerate() {
                if !used {
                    continue;
                }
                candidate.work.step(1)?;
                candidate.work.step(point_sort_passes as u64)?;
                let p = finite3(
                    candidate.asset.meshes[mesh_index].positions[vertex],
                    "mesh.positions",
                )?;
                let key = p.map(|v| (v + 0.0).to_bits());
                if unselected_vertices[vertex] || unselected_points.binary_search(&key).is_ok() {
                    return Err(invalid(
                        "faces",
                        format!(
                            "selected component touches an unselected surface at vertex {vertex}"
                        ),
                    ));
                }
            }
            candidate.realize_object(object)?;
            let edit_mesh = candidate.asset.objects[object].mesh;
            let mesh = &mut candidate.asset.meshes[edit_mesh];
            candidate.work.step(position_count as u64)?;
            for (vertex, &used) in selected_vertices.iter().enumerate() {
                if !used {
                    continue;
                }
                candidate.work.step(1)?;
                let original = mesh.positions[vertex];
                let old = point(&old_transform, original)?;
                let new = point(world, old)?;
                let local = point(&inverse_object, new)?;
                let actual = point(&old_transform, local)?;
                if changed(old, actual) {
                    effect.moved_vertices += 1;
                    effect.max_world_displacement_mm = effect
                        .max_world_displacement_mm
                        .max(displacement(old, actual)?);
                }
                mesh.positions[vertex] = local;
            }
            if normal_change && mesh.corner_normals.is_some() {
                effect.stale_authored_normals += selected.len() as u64;
            }
            let plan_bytes = plan.resident_bytes;
            drop(plan);
            candidate.work.release(plan_bytes);
            drop(unselected_points);
            drop(unselected_vertices);
            candidate.work.release(boundary_bytes);
        }
        effect.moved_groups += groups;
        effect.objects_total += 1;
        if effect.objects.len() < 64 {
            effect.objects.push(object);
        }
        drop(selected_vertices);
        candidate.work.release(mark_bytes);
        begin = end;
    }
    finish_effect(candidate, &mut effect, start_steps, start_realized)?;
    Ok(effect)
}

fn transform_inner(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    params: &TransformParams,
) -> ModelResult<Effect> {
    candidate.work.check()?;
    if parent_faces.is_empty() {
        return Err(invalid(
            "faces",
            "transform needs at least one selected face",
        ));
    }
    let (world, connectivity, normal_change) = match params {
        TransformParams::Translate {
            delta_mm,
            connectivity,
        } => (translate(*delta_mm)?, *connectivity, false),
        TransformParams::Rotate {
            axis,
            degrees,
            pivot_mm,
            connectivity,
        } => (rotate(*axis, *degrees, *pivot_mm)?, *connectivity, true),
        TransformParams::Scale {
            factors,
            pivot_mm,
            connectivity,
        } => (scale(*factors, *pivot_mm)?, *connectivity, true),
    };
    protected_similarity_or_refuse(candidate, parent_faces, &world)?;
    let start_steps = candidate.work.steps();
    let start_realized = candidate.realized.len();
    let mapped = candidate.map_selection(parent_faces)?;
    let result = apply_world_transform(
        candidate,
        &mapped,
        &world,
        connectivity,
        "transform",
        normal_change,
        start_steps,
        start_realized,
    );
    candidate.work.release(mapped.allocated_bytes());
    result
}

pub fn transform(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    params: &TransformParams,
) -> ModelResult<Effect> {
    let result = transform_inner(candidate, parent_faces, params);
    if result.is_err() {
        candidate.failed = true;
    }
    result
}

fn place_inner(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    params: &PlaceParams,
) -> ModelResult<Effect> {
    candidate.work.check()?;
    if parent_faces.is_empty() {
        return Err(invalid(
            "faces",
            "placement needs at least one selected face",
        ));
    }
    if !params.plane_z_mm.is_finite() {
        return Err(invalid("plane_z_mm", "placement plane must be finite"));
    }
    if params
        .center_xy_mm
        .is_some_and(|p| !p.iter().all(|v| v.is_finite()))
    {
        return Err(invalid("center_xy_mm", "placement centre must be finite"));
    }
    // A translation is always a similarity; protected faces need a whole-object selection.
    protected_similarity_or_refuse(candidate, parent_faces, &IDENTITY)?;
    let start_steps = candidate.work.steps();
    let start_realized = candidate.realized.len();
    let mapped = candidate.map_selection(parent_faces)?;
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    for face in mapped.faces() {
        candidate.work.step(1)?;
        let object = &candidate.asset.objects[face.object];
        let mesh = &candidate.asset.meshes[object.mesh];
        for &vertex_index in &mesh.triangles[face.face] {
            let p = point(&object.transform, vertex(mesh, vertex_index)?)?;
            for axis in 0..3 {
                min[axis] = min[axis].min(p[axis]);
                max[axis] = max[axis].max(p[axis]);
            }
        }
    }
    let mut delta = [0.0, 0.0, params.plane_z_mm - min[2]];
    if let Some(center) = params.center_xy_mm {
        for axis in 0..2 {
            // min + (max-min)/2 avoids overflow of min+max for wide, finite bounds.
            delta[axis] = center[axis] - (min[axis] + (max[axis] - min[axis]) / 2.0);
        }
    }
    let world = translate(delta)?;
    let result = apply_world_transform(
        candidate,
        &mapped,
        &world,
        params.connectivity,
        "place",
        false,
        start_steps,
        start_realized,
    );
    candidate.work.release(mapped.allocated_bytes());
    result
}

pub fn place(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    params: &PlaceParams,
) -> ModelResult<Effect> {
    let result = place_inner(candidate, parent_faces, params);
    if result.is_err() {
        candidate.failed = true;
    }
    result
}

fn similarity_inner(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    params: &SimilarityParams,
) -> ModelResult<Effect> {
    candidate.work.check()?;
    if parent_faces.is_empty() {
        return Err(invalid("faces", "similarity needs at least one selected face"));
    }
    if !(params.uniform_scale.is_finite() && params.uniform_scale > 0.0) {
        return Err(invalid("uniform_scale", "uniform_scale must be finite and positive"));
    }
    finite3(params.translate_mm, "translate_mm")?;
    let s = params.uniform_scale;
    let scaled = scale([s, s, s], params.pivot_mm)?;
    let world = mul(&translate(params.translate_mm)?, &scaled)?;
    candidate.work.step(parent_faces.len() as u64)?;
    if !whole_objects(candidate, parent_faces.faces()) {
        return Err(invalid(
            "faces",
            "similarity applies to whole objects only: select every face of each object (query kind \"all\" or \"objects\")",
        ));
    }
    let start_steps = candidate.work.steps();
    let start_realized = candidate.realized.len();
    if params.store == SimilarityStore::Instance {
        let mapped = candidate.map_selection(parent_faces)?;
        let result = apply_world_transform(
            candidate,
            &mapped,
            &world,
            Connectivity::ExactPosition,
            "similarity",
            false,
            start_steps,
            start_realized,
        );
        candidate.work.release(mapped.allocated_bytes());
        return result;
    }
    let mapped = candidate.map_selection(parent_faces)?;
    let faces = mapped.faces();
    let mut effect = initial_effect(candidate, "similarity", faces)?;
    let mut objects: Vec<usize> = faces.iter().map(|f| f.object).collect();
    objects.dedup();
    for object in objects {
        if candidate.declared_for(object).is_some() {
            return Err(invalid(
                "faces",
                "an object can take only one declared similarity per edit batch",
            ));
        }
        let parent_transform = candidate.asset.objects[object].transform;
        affine(&parent_transform, "object.transform")?;
        let total = mul(&world, &parent_transform)?;
        // Bake keeps corner normals valid only for a pure positive uniform scale (+ translation).
        let k = total[0][0];
        let pure = k > 0.0
            && total[1][1] == k
            && total[2][2] == k
            && (0..3).all(|r| (0..3).all(|c| r == c || total[r][c] == 0.0));
        if !pure {
            return Err(invalid(
                "store",
                "bake needs a pure uniform-scale object transform (no rotation); use store \"instance\" for this object",
            ));
        }
        candidate.realize_object(object)?;
        let mesh_index = candidate.asset.objects[object].mesh;
        let count = candidate.asset.meshes[mesh_index].positions.len();
        candidate.work.step(count as u64)?;
        let mesh = &mut candidate.asset.meshes[mesh_index];
        for p in mesh.positions.iter_mut() {
            let old = point(&parent_transform, *p)?;
            let new = super::world(&total, *p);
            finite3(new, "transform")?;
            if changed(old, new) {
                effect.moved_vertices += 1;
                effect.max_world_displacement_mm =
                    effect.max_world_displacement_mm.max(displacement(old, new)?);
            }
            *p = new;
        }
        candidate.asset.objects[object].transform = IDENTITY;
        let mapping = DeclaredMapping {
            object,
            store: MappingStore::Bake,
            world_mm: world,
            uniform_scale: s,
            parent_transform,
            child_transform: IDENTITY,
            baked_matrix: Some(total),
        };
        candidate.declare(mapping.clone());
        effect.mappings.push(mapping);
        effect.moved_groups += 1;
        effect.objects_total += 1;
        if effect.objects.len() < 64 {
            effect.objects.push(object);
        }
    }
    candidate.work.release(mapped.allocated_bytes());
    finish_effect(candidate, &mut effect, start_steps, start_realized)?;
    Ok(effect)
}

/// A declared whole-object similarity (uniform scale about a pivot, then translation), baked
/// into the mesh by default. Protected faces move only through this recorded mapping.
pub fn similarity(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    params: &SimilarityParams,
) -> ModelResult<Effect> {
    let result = similarity_inner(candidate, parent_faces, params);
    if result.is_err() {
        candidate.failed = true;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::super::EditLimits;
    use super::*;
    use crate::modeller::mesh::{Mesh, ModelAsset, ModelObject};

    fn asset(two_instances: bool, connected: bool) -> ModelAsset {
        let mesh = Mesh {
            id: "surface".into(),
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [10.0, 0.0, 0.0],
                [11.0, 0.0, 0.0],
                [10.0, 1.0, 0.0],
            ],
            triangles: if connected {
                vec![[0, 1, 2], [1, 3, 2]]
            } else {
                vec![[0, 1, 2], [3, 4, 5]]
            },
            face_materials: vec![None, None],
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
        };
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
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    fn selection(asset: &ModelAsset, object: usize, faces: &[usize]) -> FaceSet {
        FaceSet::from_faces(
            asset,
            faces.iter().map(|&face| FaceRef {
                object,
                mesh: 0,
                face,
            }),
        )
        .unwrap()
    }

    fn candidate(parent: &ModelAsset, protected: FaceSet) -> Candidate<'_> {
        Candidate::new(parent, protected, &EditLimits::default()).unwrap()
    }

    fn close(actual: [f64; 3], expected: [f64; 3]) {
        for i in 0..3 {
            assert!(
                (actual[i] - expected[i]).abs() < 1e-10,
                "axis {i}: {actual:?}"
            );
        }
    }

    #[test]
    fn rotated_about_world_pivot_and_scaled_about_world_pivot() {
        close(
            point(
                &rotate([0.0, 0.0, 2.0], 90.0, [10.0, 0.0, 0.0]).unwrap(),
                [11.0, 0.0, 0.0],
            )
            .unwrap(),
            [10.0, 1.0, 0.0],
        );
        close(
            point(
                &scale([2.0, 3.0, 4.0], [10.0, 0.0, 0.0]).unwrap(),
                [11.0, 2.0, 1.0],
            )
            .unwrap(),
            [12.0, 6.0, 4.0],
        );
    }

    #[test]
    fn reflected_instance_inverse_and_world_composition() {
        let instance = [
            [-2.0, 0.0, 0.0, 10.0],
            [0.0, 3.0, 0.0, 20.0],
            [0.0, 0.0, 4.0, 30.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let local = [1.0, 2.0, 3.0];
        close(
            point(
                &inverse(&instance).unwrap(),
                point(&instance, local).unwrap(),
            )
            .unwrap(),
            local,
        );
        let moved = mul(&translate([0.0, 0.0, 7.0]).unwrap(), &instance).unwrap();
        close(point(&moved, local).unwrap(), [8.0, 26.0, 49.0]);
    }

    #[test]
    fn invalid_inputs_refuse_without_panic() {
        assert_eq!(
            rotate([0.0; 3], 30.0, [0.0; 3])
                .unwrap_err()
                .field
                .as_deref(),
            Some("axis")
        );
        assert_eq!(
            scale([1.0, -1.0, 1.0], [0.0; 3])
                .unwrap_err()
                .field
                .as_deref(),
            Some("factors")
        );
        assert_eq!(
            translate([f64::INFINITY, 0.0, 0.0])
                .unwrap_err()
                .field
                .as_deref(),
            Some("delta_mm")
        );
        let mut singular = IDENTITY;
        singular[2][2] = 0.0;
        assert_eq!(
            inverse(&singular).unwrap_err().field.as_deref(),
            Some("object.transform")
        );
        close(
            point(
                &rotate([0.0, 0.0, 1e300], 90.0, [0.0; 3]).unwrap(),
                [1.0, 0.0, 0.0],
            )
            .unwrap(),
            [0.0, 1.0, 0.0],
        );
    }

    #[test]
    fn detached_component_translation_realizes_shared_mesh_without_moving_other_instance() {
        let parent = asset(true, false);
        let chosen = selection(&parent, 0, &[0]);
        let mut candidate = candidate(&parent, selection(&parent, 0, &[]));
        let effect = transform(
            &mut candidate,
            &chosen,
            &TransformParams::Translate {
                delta_mm: [0.0, 0.0, 2.0],
                connectivity: Connectivity::Indexed,
            },
        )
        .unwrap();
        assert_eq!(effect.moved_vertices, 3);
        assert_eq!(effect.moved_groups, 1);
        let first = candidate.asset.objects[0].mesh;
        assert_ne!(first, candidate.asset.objects[1].mesh);
        assert_eq!(candidate.asset.meshes[first].positions[0], [0.0, 0.0, 2.0]);
        assert_eq!(candidate.asset.meshes[first].positions[3], [10.0, 0.0, 0.0]);
        assert_eq!(candidate.asset.meshes[0], parent.meshes[0]);
        candidate.verify_preservation().unwrap();
    }

    #[test]
    fn protected_whole_object_moves_only_by_a_recorded_similarity() {
        // FM14 (a): a whole-object rigid/uniform-scale edit moves a protected object; local
        // bytes stay identical and the mapping is recorded and re-verified.
        let parent = asset(false, true);
        let all = selection(&parent, 0, &[0, 1]);
        for params in [
            TransformParams::Translate { delta_mm: [0.0, 0.0, 2.5], connectivity: Connectivity::ExactPosition },
            TransformParams::Rotate { axis: [0.0, 0.0, 1.0], degrees: 37.0, pivot_mm: [1.0, 2.0, 0.0], connectivity: Connectivity::ExactPosition },
            TransformParams::Scale { factors: [1.25, 1.25, 1.25], pivot_mm: [0.0, 0.0, 0.0], connectivity: Connectivity::ExactPosition },
        ] {
            let mut c = candidate(&parent, all.clone());
            let effect = transform(&mut c, &all, &params).unwrap();
            assert_eq!(effect.mappings.len(), 1);
            assert_eq!(effect.mappings[0].store, MappingStore::Instance);
            assert_eq!(c.asset().meshes[0].positions, parent.meshes[0].positions);
            c.verify_preservation().unwrap();
        }
        // Placement of a protected whole object (the before-state trap) now works.
        let mut c = candidate(&parent, all.clone());
        place(&mut c, &all, &PlaceParams { plane_z_mm: -3.0, center_xy_mm: Some([0.0, 0.0]), connectivity: Connectivity::ExactPosition }).unwrap();
        assert_eq!(c.declared_mappings().len(), 1);
        c.verify_preservation().unwrap();
        // A non-uniform scale would change the protected shape: refused.
        let mut c = candidate(&parent, all.clone());
        let e = transform(&mut c, &all, &TransformParams::Scale { factors: [1.0, 2.0, 1.0], pivot_mm: [0.0; 3], connectivity: Connectivity::ExactPosition }).unwrap_err();
        assert!(e.message.contains("uniformly scaled"), "{}", e.message);
        // Tampering with the recorded mapping is caught by the independent preservation check.
        let mut c = candidate(&parent, all.clone());
        transform(&mut c, &all, &TransformParams::Translate { delta_mm: [1.0, 0.0, 0.0], connectivity: Connectivity::ExactPosition }).unwrap();
        c.asset.objects[0].transform[0][3] += 1e-9;
        assert!(c.verify_preservation().unwrap_err().message.contains("declared whole-object similarity"));
    }

    #[test]
    fn baked_similarity_is_bit_exact_and_refuses_tampering_and_rotation() {
        let mut parent = asset(false, true);
        parent.objects[0].transform = [[2.0, 0.0, 0.0, 1.0], [0.0, 2.0, 0.0, 0.0], [0.0, 0.0, 2.0, 0.5], [0.0, 0.0, 0.0, 1.0]];
        let all = selection(&parent, 0, &[0, 1]);
        let params = SimilarityParams { uniform_scale: 1.0028, pivot_mm: [3.0, 1.0, 0.5], translate_mm: [-1.0, 0.0, -0.25], store: SimilarityStore::Bake };
        let mut c = candidate(&parent, all.clone());
        let effect = similarity(&mut c, &all, &params).unwrap();
        let m = &effect.mappings[0];
        assert_eq!(c.asset().objects[0].transform, IDENTITY);
        let total = m.baked_matrix.unwrap();
        // Expected values computed independently here: s*(2*p + t0 - pivot) + pivot + translate.
        for (p, q) in parent.meshes[0].positions.iter().zip(&c.asset().meshes[0].positions) {
            let w = [2.0 * p[0] + 1.0, 2.0 * p[1], 2.0 * p[2] + 0.5];
            for k in 0..3 {
                let expect = 1.0028 * (w[k] - [3.0, 1.0, 0.5][k]) + [3.0, 1.0, 0.5][k] + [-1.0, 0.0, -0.25][k];
                assert!((q[k] - expect).abs() < 1e-12, "{q:?} vs {expect}");
            }
            assert_eq!(*q, crate::modeller::operations::world(&total, *p));
        }
        c.verify_preservation().unwrap();
        // One ulp on a protected baked corner is a violation.
        let mut c = candidate(&parent, all.clone());
        similarity(&mut c, &all, &params).unwrap();
        let x = c.asset.meshes[0].positions[0][0];
        c.asset.meshes[0].positions[0][0] = f64::from_bits(x.to_bits() + 1);
        assert!(c.verify_preservation().is_err());
        // A rotated object transform cannot be baked without rewriting normals: refused.
        let mut rotated = asset(false, true);
        rotated.objects[0].transform = [[0.0, -1.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        let all_r = selection(&rotated, 0, &[0, 1]);
        let mut c = candidate(&rotated, FaceSet::default());
        assert_eq!(similarity(&mut c, &all_r, &params).unwrap_err().field.as_deref(), Some("store"));
        // ...but the instance store keeps local bytes and works.
        let mut c = candidate(&rotated, all_r.clone());
        similarity(&mut c, &all_r, &SimilarityParams { store: SimilarityStore::Instance, ..params.clone() }).unwrap();
        c.verify_preservation().unwrap();
        // A partial selection is refused.
        let one = selection(&parent, 0, &[0]);
        let mut c = candidate(&parent, FaceSet::default());
        assert!(similarity(&mut c, &one, &params).unwrap_err().message.contains("whole objects"));
    }

    #[test]
    fn attached_patch_and_protected_face_refuse_without_a_successful_candidate() {
        let parent = asset(false, true);
        let chosen = selection(&parent, 0, &[0]);
        let mut attached = candidate(&parent, selection(&parent, 0, &[]));
        let params = TransformParams::Translate {
            delta_mm: [0.0, 0.0, 1.0],
            connectivity: Connectivity::Indexed,
        };
        assert_eq!(
            transform(&mut attached, &chosen, &params).unwrap_err().code,
            "edit_invalid"
        );
        assert!(attached.is_failed());
        let mut protected = candidate(&parent, chosen.clone());
        assert_eq!(
            transform(&mut protected, &chosen, &params)
                .unwrap_err()
                .field
                .as_deref(),
            Some("faces")
        );
        assert!(protected.is_failed());
    }

    #[test]
    fn placement_uses_current_world_bounds_after_prior_transform() {
        let parent = asset(false, false);
        let chosen = selection(&parent, 0, &[0, 1]);
        let mut candidate = candidate(&parent, selection(&parent, 0, &[]));
        transform(
            &mut candidate,
            &chosen,
            &TransformParams::Translate {
                delta_mm: [0.0, 0.0, 5.0],
                connectivity: Connectivity::ExactPosition,
            },
        )
        .unwrap();
        let effect = place(
            &mut candidate,
            &chosen,
            &PlaceParams {
                plane_z_mm: 0.0,
                center_xy_mm: Some([0.0, 0.0]),
                connectivity: Connectivity::ExactPosition,
            },
        )
        .unwrap();
        assert_eq!(effect.operation, "place");
        assert_eq!(candidate.asset.objects[0].transform[2][3], 0.0);
        assert_eq!(candidate.asset.objects[0].transform[0][3], -5.5);
        assert_eq!(candidate.asset.objects[0].transform[1][3], -0.5);
        candidate.verify_preservation().unwrap();
    }

    #[test]
    fn repeated_whole_object_edits_release_mapped_temporary_residency() {
        let parent = asset(false, false);
        let chosen = selection(&parent, 0, &[0, 1]);
        let mut candidate = candidate(&parent, selection(&parent, 0, &[]));
        let first = transform(
            &mut candidate,
            &chosen,
            &TransformParams::Translate {
                delta_mm: [0.0, 0.0, 1.0],
                connectivity: Connectivity::Indexed,
            },
        )
        .unwrap();
        let after_first = candidate.work().resident_bytes();
        let allowed_after_first = candidate.allowed().allocated_bytes();
        let second = transform(
            &mut candidate,
            &chosen,
            &TransformParams::Translate {
                delta_mm: [0.0, 0.0, 2.0],
                connectivity: Connectivity::Indexed,
            },
        )
        .unwrap();
        let after_second = candidate.work().resident_bytes();
        assert_eq!(candidate.allowed().allocated_bytes(), allowed_after_first);
        assert_eq!(candidate.realized().len(), 0);
        // Both compact effects remain alive. The second one is the only new retained
        // vector: the mapped FaceSet is temporary and the allowed set did not grow.
        let second_effect_bytes = (second.objects.capacity() * std::mem::size_of::<usize>()
            + second.realized_meshes.capacity() * std::mem::size_of::<super::super::RealizedMesh>())
            as u64;
        assert_eq!(after_second, after_first + second_effect_bytes);
        assert_eq!(first.objects, vec![0]);
        assert_eq!(second.objects, vec![0]);
        candidate.verify_preservation().unwrap();
    }

    #[test]
    fn mirrored_instance_component_translation_uses_actual_inverse() {
        let mut parent = asset(false, false);
        parent.objects[0].transform[0][0] = -2.0;
        parent.objects[0].transform[0][3] = 10.0;
        let chosen = selection(&parent, 0, &[0]);
        let mut candidate = candidate(&parent, selection(&parent, 0, &[]));
        transform(
            &mut candidate,
            &chosen,
            &TransformParams::Translate {
                delta_mm: [2.0, 0.0, 0.0],
                connectivity: Connectivity::Indexed,
            },
        )
        .unwrap();
        let mesh = &candidate.asset.meshes[candidate.asset.objects[0].mesh];
        assert_eq!(mesh.positions[0], [-1.0, 0.0, 0.0]);
        assert_eq!(mesh.positions[3], [10.0, 0.0, 0.0]);
        candidate.verify_preservation().unwrap();
    }

    #[test]
    fn indexed_component_with_duplicate_position_seam_refuses_to_tear() {
        let mut parent = asset(false, false);
        parent.meshes[0].positions[3] = [1.0, 0.0, 0.0];
        parent.meshes[0].positions[4] = [0.0, 1.0, 0.0];
        parent.meshes[0].positions[5] = [1.0, 1.0, 0.0];
        let chosen = selection(&parent, 0, &[0]);
        let mut candidate = candidate(&parent, selection(&parent, 0, &[]));
        let error = transform(
            &mut candidate,
            &chosen,
            &TransformParams::Translate {
                delta_mm: [0.0, 0.0, 1.0],
                connectivity: Connectivity::Indexed,
            },
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("faces"));
        assert_eq!(candidate.asset.meshes[0], parent.meshes[0]);
        assert!(candidate.is_failed());
    }

    #[test]
    fn singular_existing_instance_refuses_even_a_whole_object_move() {
        let mut parent = asset(false, false);
        parent.objects[0].transform[0][0] = 0.0;
        let chosen = selection(&parent, 0, &[0, 1]);
        let mut candidate = candidate(&parent, selection(&parent, 0, &[]));
        let error = transform(
            &mut candidate,
            &chosen,
            &TransformParams::Translate {
                delta_mm: [0.0, 0.0, 1.0],
                connectivity: Connectivity::Indexed,
            },
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("object.transform"));
        assert!(candidate.is_failed());
        assert_eq!(
            candidate.asset.objects[0].transform,
            parent.objects[0].transform
        );
    }
}
