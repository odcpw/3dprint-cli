//! First local thickening primitive: a directed, topology-preserving offset of a selected
//! interior patch. This does not infer the material side or certify a wall/gap minimum.
use super::{
    Candidate, EditExample, Effect, RealizedMesh, bits, budget, edit_error, invalid, linear, world,
};
use crate::modeller::mesh::{Matrix4, ModelResult};
use crate::modeller::select::FaceSet;
use crate::modeller::spatial::FaceRef;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::mem::size_of;

/// The author's declared moving surface. The direction vector, not this label, defines motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MovingSide {
    Interior,
    Exterior,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OffsetParams {
    pub moving_side: MovingSide,
    /// World-mm direction; normalized before use. No inward/outward inference from winding.
    pub direction_world: [f64; 3],
    pub displacement_mm: f64,
    /// Edge-graph transition width from fixed vertices, 1..=64.
    pub transition_rings: u32,
    /// Exact permitted maximum world travel in mm. This does not bound gap clearance; the
    /// transaction needs actual post-edit gap measurement and global collision checks.
    pub max_displacement_mm: f64,
}

#[derive(Clone, Debug)]
pub struct OffsetResult {
    pub effect: Effect,
    /// Exact parent-indexed faces with one or more moved corners.
    pub moved_parent_faces: FaceSet,
    /// Declared graph-edge transition width used for this offset.
    pub transition_rings: u32,
}

#[derive(Clone, Copy)]
struct Group {
    position: [f64; 3],
    fixed: bool,
    ring: u32,
}

#[derive(Clone, Copy)]
struct Corner {
    group: usize,
    face: usize,
    vertex: u32,
}

#[derive(Clone, Copy)]
struct Edge {
    a: usize,
    b: usize,
    face: usize,
}

struct Staged {
    mesh: usize,
    writes: Vec<(u32, [f64; 3])>,
    charged: u64,
}

fn key(p: [f64; 3]) -> [u64; 3] {
    super::position_identity(p)
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}
fn normal(t: &Matrix4, p: [[f64; 3]; 3]) -> [f64; 3] {
    let w = p.map(|q| world(t, q));
    cross(sub(w[1], w[0]), sub(w[2], w[0]))
}
fn mul_bytes(n: usize, element: usize) -> ModelResult<u64> {
    (n as u64)
        .checked_mul(element as u64)
        .ok_or_else(|| budget("max_bytes"))
}
fn count3(n: usize) -> ModelResult<usize> {
    n.checked_mul(3).ok_or_else(|| budget("max_bytes"))
}
/// Pre-admit a conservative comparison budget for the library's in-place unstable sort.
/// Four comparisons per element per binary partition level plus a linear pass covers the
/// introspective fallback without leaving an unmetered n log n region.
fn charge_sort(work: &mut super::Work, len: usize) -> ModelResult<()> {
    let n = u64::try_from(len).map_err(|_| budget("max_work_steps"))?;
    let levels = if n <= 1 {
        1
    } else {
        u64::from((n - 1).ilog2()) + 1
    };
    let per_element = levels
        .checked_mul(4)
        .and_then(|v| v.checked_add(1))
        .ok_or_else(|| budget("max_work_steps"))?;
    let cost = n
        .checked_mul(per_element)
        .ok_or_else(|| budget("max_work_steps"))?;
    work.step(cost)?;
    work.check()
}
fn root(parent: &mut [usize], mut n: usize) -> usize {
    while parent[n] != n {
        parent[n] = parent[parent[n]];
        n = parent[n];
    }
    n
}
fn join(parent: &mut [usize], a: usize, b: usize) {
    let (a, b) = (root(parent, a), root(parent, b));
    if a != b {
        parent[a.max(b)] = a.min(b);
    }
}
fn corner_index(corners: &[Corner], group: usize, face: usize) -> ModelResult<usize> {
    corners
        .binary_search_by(|c| (c.group, c.face).cmp(&(group, face)))
        .map_err(|_| invalid("faces", "selected fan has an inconsistent corner incidence"))
}

pub(super) fn inverse_linear(t: &Matrix4, d: [f64; 3]) -> ModelResult<[f64; 3]> {
    let a = [t[0][0], t[0][1], t[0][2]];
    let b = [t[1][0], t[1][1], t[1][2]];
    let c = [t[2][0], t[2][1], t[2][2]];
    let bc = cross(b, c);
    let ca = cross(c, a);
    let ab = cross(a, b);
    let det = dot(a, bc);
    let scale = norm(a) * norm(b) * norm(c);
    if !(scale.is_finite() && scale > 0.0 && det.is_finite() && det.abs() > scale * 1e-12) {
        return Err(invalid(
            "objects.transform",
            "selected object has a singular or ill-conditioned linear transform",
        ));
    }
    // These cross products are the COLUMNS of A^{-1}, because a/b/c are the ROWS
    // of the object transform. Combining their components with world d is essential
    // for rotations and shears; dot(bc, d) would apply the inverse transpose.
    let local = std::array::from_fn(|k| (bc[k] * d[0] + ca[k] * d[1] + ab[k] * d[2]) / det);
    let roundtrip = linear(t, local);
    let error = norm(sub(roundtrip, d));
    if !local.iter().all(|v| v.is_finite()) || !(error <= norm(d) * 1e-9) {
        return Err(invalid(
            "objects.transform",
            "world offset cannot be represented under selected object transform",
        ));
    }
    Ok(local)
}

fn validate(p: &OffsetParams) -> ModelResult<[f64; 3]> {
    if !(p.displacement_mm.is_finite() && p.displacement_mm > 0.0) {
        return Err(invalid("displacement_mm", "must be finite and positive"));
    }
    if !(1..=64).contains(&p.transition_rings) {
        return Err(invalid("transition_rings", "must be 1..=64"));
    }
    if !(p.max_displacement_mm.is_finite() && p.max_displacement_mm > 0.0) {
        return Err(invalid(
            "max_displacement_mm",
            "must be finite and positive",
        ));
    }
    if p.displacement_mm > p.max_displacement_mm {
        return Err(edit_error(
            "edit_displacement_exceeded",
            "max_displacement_mm",
            "declared displacement exceeds the maximum world travel",
            1,
        ));
    }
    let length = norm(p.direction_world);
    if !(length.is_finite() && length > 0.0) {
        return Err(invalid("direction_world", "must be finite and nonzero"));
    }
    let unit = p.direction_world.map(|v| v / length);
    if !unit.iter().all(|v| v.is_finite()) {
        return Err(invalid("direction_world", "cannot normalize direction"));
    }
    Ok(unit)
}

/// Offset only fully supported selected interior vertex groups. Fixed appearance and
/// candidate-protected faces stay byte-exact; every unselected face also fixes its vertices.
/// Failure poisons the candidate, so no caller can accidentally publish a partial edit.
pub fn local_offset(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    appearance_faces: &FaceSet,
    params: &OffsetParams,
) -> ModelResult<OffsetResult> {
    candidate.usable()?;
    let result = run(candidate, parent_faces, appearance_faces, params);
    if result.is_err() {
        candidate.failed = true;
    }
    result
}

fn run(
    c: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    appearance_faces: &FaceSet,
    p: &OffsetParams,
) -> ModelResult<OffsetResult> {
    let unit = validate(p)?;
    if parent_faces.is_empty() || appearance_faces.is_empty() {
        return Err(invalid(
            "faces",
            "local offset needs selected moving faces and explicit pinned appearance faces",
        ));
    }
    // Appearance and protection remain outside the candidate's allowed-to-change set.
    for &f in appearance_faces.faces() {
        c.work.step(1)?;
        c.mapping
            .try_map(f)?
            .ok_or_else(|| invalid("appearance_faces", "face was removed"))?;
    }
    for &f in parent_faces.faces() {
        c.work.step(1)?;
        if appearance_faces.contains(f) || c.protected.contains(f) {
            return Err(edit_error(
                "edit_protected_overlap",
                "faces",
                format!(
                    "moving selection includes fixed object {} face {}",
                    f.object, f.face
                ),
                1,
            ));
        }
    }
    let steps_before = c.work.steps();
    let selected = c.map_selection(parent_faces)?;
    let mut effect = Effect::new("local_offset");
    effect.selected_faces = selected.len() as u64;
    effect.iterations = 1;
    let mut moved = c.work.vec::<FaceRef>(parent_faces.len())?;
    let stage_capacity = c.asset.objects.len().min(parent_faces.len());
    let mut staged = c.work.vec::<Staged>(stage_capacity)?;
    let staged_charge = mul_bytes(stage_capacity, size_of::<Staged>())?;
    let mut i = 0;
    while i < parent_faces.len() {
        c.work.check()?;
        let object = parent_faces.faces()[i].object;
        let end = i + parent_faces.faces()[i..].partition_point(|f| f.object == object);
        if c.realize_object(object)?.is_some() {
            let realized = *c.realized.last().expect("realization recorded");
            c.work.admit(size_of::<RealizedMesh>() as u64)?;
            effect
                .realized_meshes
                .try_reserve_exact(1)
                .map_err(|_| budget("allocation"))?;
            effect.realized_meshes.push(realized);
        }
        staged.push(run_object(
            c,
            object,
            &parent_faces.faces()[i..end],
            unit,
            p,
            &mut effect,
            &mut moved,
        )?);
        i = end;
    }
    if moved.is_empty() {
        return Err(edit_error(
            "edit_no_change",
            "faces",
            "all selected groups are fixed or the transition has no interior",
            1,
        ));
    }
    c.work.step(moved.len() as u64)?;
    c.work.check()?;
    let moved_parent_faces = FaceSet::from_sorted_unique(c.parent, moved)?;
    c.work.check()?;
    let staged_writes_charge: u64 = staged.iter().map(|s| s.charged).sum();
    for s in &staged {
        for &(v, q) in &s.writes {
            c.asset.meshes[s.mesh].positions[v as usize] = q;
        }
    }
    drop(staged);
    let selected_charge = selected.allocated_bytes();
    drop(selected);
    c.work
        .release(staged_writes_charge + staged_charge + selected_charge);
    effect.work_steps = c.work.steps() - steps_before;
    effect.peak_bytes = c.work.peak_bytes();
    Ok(OffsetResult {
        effect,
        moved_parent_faces,
        transition_rings: p.transition_rings,
    })
}

fn run_object(
    c: &mut Candidate<'_>,
    object: usize,
    parents: &[FaceRef],
    unit: [f64; 3],
    p: &OffsetParams,
    effect: &mut Effect,
    moved: &mut Vec<FaceRef>,
) -> ModelResult<Staged> {
    let mesh_id = c.asset.objects[object].mesh;
    let transform = c.asset.objects[object].transform;
    let mesh = &c.asset.meshes[mesh_id];
    let work = &mut c.work;
    let resident_before = work.resident_bytes();
    let bound = count3(parents.len())?;
    if bound > u32::MAX as usize {
        return Err(budget("max_bytes"));
    }
    let mut faces = work.vec::<usize>(parents.len())?;
    for &parent in parents {
        work.step(1)?;
        faces.push(
            c.mapping
                .try_map(parent)?
                .ok_or_else(|| invalid("faces", "face was removed"))?
                .face,
        );
    }
    if faces.windows(2).any(|w| w[0] >= w[1]) {
        return Err(invalid(
            "faces",
            "mapped selected faces are not strictly ordered",
        ));
    }
    let delta = inverse_linear(&transform, unit.map(|v| v * p.displacement_mm))?;
    // Hash-table admission includes load factor, growth slack and buckets. Group and incidence
    // buffers are admitted separately before their respective allocations.
    work.admit(mul_bytes(bound, 128)?)?;
    let mut ids: HashMap<[u64; 3], usize> = HashMap::new();
    ids.try_reserve(bound).map_err(|_| budget("allocation"))?;
    let mut groups = work.vec::<Group>(bound)?;
    let mut corners = work.vec::<Corner>(bound)?;
    let mut edges = work.vec::<Edge>(bound)?;
    for &face in &faces {
        work.step(4)?;
        let tri = *mesh
            .triangles
            .get(face)
            .ok_or_else(|| invalid("faces", "face is out of range"))?;
        let mut g = [0; 3];
        for k in 0..3 {
            let position = *mesh
                .positions
                .get(tri[k] as usize)
                .ok_or_else(|| invalid("faces", "vertex is out of range"))?;
            if !position.iter().all(|x| x.is_finite()) {
                return Err(invalid("faces", "selected position is nonfinite"));
            }
            let id = *ids.entry(key(position)).or_insert_with(|| {
                let id = groups.len();
                groups.push(Group {
                    position,
                    fixed: false,
                    ring: u32::MAX,
                });
                id
            });
            g[k] = id;
            corners.push(Corner {
                group: id,
                face,
                vertex: tri[k],
            });
        }
        if g[0] == g[1] || g[1] == g[2] || g[0] == g[2] {
            return Err(invalid("faces", "selected face has a collapsed edge"));
        }
        for (a, b) in [(g[0], g[1]), (g[1], g[2]), (g[2], g[0])] {
            edges.push(Edge {
                a: a.min(b),
                b: a.max(b),
                face,
            });
        }
    }
    charge_sort(work, corners.len())?;
    corners.sort_unstable_by(|a, b| (a.group, a.face).cmp(&(b.group, b.face)));
    work.check()?;
    charge_sort(work, edges.len())?;
    edges.sort_unstable_by(|a, b| (a.a, a.b, a.face).cmp(&(b.a, b.b, b.face)));
    work.check()?;
    // A same-position copy belonging to an unselected face fixes every selected copy. This
    // is necessary for STL soup, where indexed adjacency alone would move a seam apart.
    for (face, tri) in mesh.triangles.iter().enumerate() {
        work.step(4)?;
        if faces.binary_search(&face).is_ok() {
            continue;
        }
        for &v in tri {
            let pos = *mesh
                .positions
                .get(v as usize)
                .ok_or_else(|| invalid("faces", "vertex is out of range"))?;
            if let Some(&g) = ids.get(&key(pos)) {
                groups[g].fixed = true;
            }
        }
    }
    // Edge multiplicity is measured by exact-position identity, including duplicated STL
    // corners. A selected boundary fixes its endpoints; more than two uses is unsuitable.
    let mut fan = work.vec::<usize>(corners.len())?;
    fan.extend(0..corners.len());
    let mut component = work.vec::<usize>(groups.len())?;
    component.extend(0..groups.len());
    let mut e = 0;
    while e < edges.len() {
        work.step(1)?;
        let first = e;
        while e < edges.len() && (edges[e].a, edges[e].b) == (edges[first].a, edges[first].b) {
            work.step(1)?;
            e += 1;
        }
        let (a, b) = (edges[first].a, edges[first].b);
        join(&mut component, a, b);
        match e - first {
            1 => {
                groups[a].fixed = true;
                groups[b].fixed = true;
            }
            2 => {
                for g in [a, b] {
                    let x = corner_index(&corners, g, edges[first].face)?;
                    let y = corner_index(&corners, g, edges[first + 1].face)?;
                    join(&mut fan, x, y);
                }
            }
            _ => {
                return Err(edit_error(
                    "edit_invalid_fan",
                    "faces",
                    "selected edge has more than two uses",
                    1,
                ));
            }
        }
    }
    let mut fixed_component = work.vec::<bool>(groups.len())?;
    fixed_component.resize(groups.len(), false);
    for g in 0..groups.len() {
        work.step(1)?;
        if groups[g].fixed {
            let r = root(&mut component, g);
            fixed_component[r] = true;
            groups[g].ring = 0;
        }
    }
    for g in 0..groups.len() {
        work.step(1)?;
        if !fixed_component[root(&mut component, g)] {
            return Err(edit_error(
                "edit_unanchored_patch",
                "faces",
                "selected component has no fixed transition boundary",
                1,
            ));
        }
        if groups[g].fixed {
            continue;
        }
        let lo = corners.partition_point(|c| c.group < g);
        let hi = corners.partition_point(|c| c.group <= g);
        let expected = root(&mut fan, lo);
        for i in lo + 1..hi {
            work.step(1)?;
            if root(&mut fan, i) != expected {
                return Err(edit_error(
                    "edit_invalid_fan",
                    "faces",
                    format!("object {object} has disconnected fan at selected position"),
                    1,
                ));
            }
        }
    }
    // One edge-ring sweep per requested transition ring; newly assigned ring r cannot be
    // propagated until the next sweep. Work and cancellation are charged per inspected edge.
    for r in 1..=p.transition_rings {
        for edge in &edges {
            work.step(1)?;
            if groups[edge.a].ring == r - 1 && groups[edge.b].ring == u32::MAX {
                groups[edge.b].ring = r;
            }
            if groups[edge.b].ring == r - 1 && groups[edge.a].ring == u32::MAX {
                groups[edge.a].ring = r;
            }
        }
    }
    let mut next = work.vec::<[f64; 3]>(groups.len())?;
    for group in &groups {
        work.step(1)?;
        let weight = if group.fixed {
            0.0
        } else {
            f64::from(group.ring.min(p.transition_rings)) / f64::from(p.transition_rings)
        };
        // Preserve every pinned coordinate bit, including -0.0. Even adding zero can
        // canonicalize a sign and would violate protected/unselected preservation.
        let q = if weight == 0.0 {
            group.position
        } else {
            std::array::from_fn(|k| group.position[k] + weight * delta[k])
        };
        if !q.iter().all(|v| v.is_finite()) {
            return Err(edit_error(
                "edit_nonfinite_offset",
                "displacement_mm",
                "offset produces nonfinite position",
                1,
            ));
        }
        next.push(q);
    }
    let mut changed_faces = 0_u64;
    let mut first_changed = None;
    for (&face, &parent) in faces.iter().zip(parents) {
        work.step(1)?;
        let tri = mesh.triangles[face];
        let gs = tri.map(|v| {
            *ids.get(&key(mesh.positions[v as usize]))
                .expect("selected group")
        });
        let initial = gs.map(|g| groups[g].position);
        let after = gs.map(|g| next[g]);
        let before_n = normal(&transform, initial);
        let after_n = normal(&transform, after);
        let before_len = norm(before_n);
        let after_len = norm(after_n);
        if !(before_len.is_finite() && before_len > 0.0) {
            return Err(invalid(
                "faces",
                format!("object {object} face {face} has zero or nonfinite world area"),
            ));
        }
        if !(after_len.is_finite() && after_len > before_len * 1e-6 && dot(before_n, after_n) > 0.0)
        {
            return Err(edit_error(
                "edit_local_foldover",
                "faces",
                format!("object {object} face {face} degenerates or reverses under offset"),
                1,
            ));
        }
        if gs
            .iter()
            .any(|&g| bits(next[g]) != bits(groups[g].position))
        {
            moved.push(parent);
            changed_faces += 1;
            first_changed.get_or_insert((parent, face));
        }
    }
    let mut writes = work.vec::<(u32, [f64; 3])>(corners.len())?;
    let charged = mul_bytes(corners.len(), size_of::<(u32, [f64; 3])>())?;
    for corner in &corners {
        if bits(next[corner.group]) != bits(groups[corner.group].position) {
            writes.push((corner.vertex, next[corner.group]));
        }
    }
    charge_sort(work, writes.len())?;
    writes.sort_unstable_by_key(|w| w.0);
    work.check()?;
    writes.dedup_by(|a, b| a.0 == b.0);
    let mut actual_max = 0.0_f64;
    for (g, group) in groups.iter().enumerate() {
        work.step(1)?;
        let distance = norm(linear(&transform, sub(next[g], group.position)));
        if !distance.is_finite() {
            return Err(edit_error(
                "edit_nonfinite_offset",
                "displacement_mm",
                "world displacement is nonfinite",
                1,
            ));
        }
        actual_max = actual_max.max(distance);
    }
    if !(actual_max.is_finite() && actual_max <= p.max_displacement_mm) {
        return Err(edit_error(
            "edit_displacement_exceeded",
            "max_displacement_mm",
            format!(
                "object {object} actually moves {actual_max:.9} mm, beyond the declared world travel cap"
            ),
            1,
        ));
    }
    if changed_faces > 0 {
        effect.add_object(object);
        effect.moved_groups += groups
            .iter()
            .enumerate()
            .filter(|(g, group)| bits(next[*g]) != bits(group.position))
            .count() as u64;
        effect.moved_vertices += writes.len() as u64;
        effect.max_world_displacement_mm = effect.max_world_displacement_mm.max(actual_max);
        if mesh.corner_normals.is_some() {
            effect.stale_authored_normals += changed_faces;
        }
        let max_examples = work.limits().max_examples;
        let (first_parent, first_face) = first_changed.expect("changed face counted");
        effect.note(max_examples, EditExample {
            kind: "moved_patch".into(), parent_face: Some(first_parent),
            face: Some(FaceRef { object, mesh: mesh_id, face: first_face }),
            detail: format!("{} faces changed on declared {:?} side over {} edge rings; thickness and global clearance unchecked", changed_faces, p.moving_side, p.transition_rings),
        });
    }
    work.release(work.resident_bytes() - resident_before - charged);
    Ok(Staged {
        mesh: mesh_id,
        writes,
        charged,
    })
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::{asset, mesh};
    use super::super::{Candidate, EditLimits};
    use super::*;
    use crate::modeller::mesh::IDENTITY;

    fn f(n: usize) -> FaceRef {
        FaceRef {
            object: 0,
            mesh: 0,
            face: n,
        }
    }
    fn set(a: &crate::modeller::mesh::ModelAsset, faces: &[usize]) -> FaceSet {
        FaceSet::from_faces(a, faces.iter().copied().map(f)).unwrap()
    }
    fn params() -> OffsetParams {
        OffsetParams {
            moving_side: MovingSide::Interior,
            direction_world: [0.0, 0.0, -1.0],
            displacement_mm: 0.2,
            transition_rings: 2,
            max_displacement_mm: 0.25,
        }
    }
    // Two concentric rings around an apex, with fixed exterior faces on the outer ring.
    // The inner ring is half-offset, while the apex receives the full offset.
    fn patch() -> crate::modeller::mesh::ModelAsset {
        let mut p = vec![[0.0, 0.0, 0.0]];
        for r in [1.0, 2.0] {
            for (x, y) in [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)] {
                p.push([r * x, r * y, 0.0]);
            }
        }
        let mut t = Vec::new();
        for i in 0..4 {
            t.push([0, 1 + i, 1 + (i + 1) % 4]);
        }
        for i in 0..4 {
            let j = (i + 1) % 4;
            t.push([1 + i, 5 + i, 5 + j]);
            t.push([1 + i, 5 + j, 1 + j]);
        }
        // Unselected outside ring pins the outer selected boundary.
        for i in 0..4 {
            let j = (i + 1) % 4;
            t.push([5 + i, 9 + i, 9 + j]);
            t.push([5 + i, 9 + j, 5 + j]);
        }
        for (x, y) in [(3.0, 0.0), (0.0, 3.0), (-3.0, 0.0), (0.0, -3.0)] {
            p.push([x, y, 0.0]);
        }
        asset(vec![mesh("patch", p, t)], &[(0, IDENTITY)])
    }

    #[test]
    fn offset_moves_only_interior_with_declared_transition_and_exact_scope() {
        let mut a = patch();
        a.meshes[0].positions[5][1] = -0.0;
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let out = local_offset(
            &mut c,
            &set(&a, &(0..12).collect::<Vec<_>>()),
            &set(&a, &[12, 13, 14, 15, 16, 17, 18, 19]),
            &params(),
        )
        .unwrap();
        assert!((c.asset().meshes[0].positions[0][2] + 0.2).abs() < 1e-12);
        for i in 1..5 {
            assert!((c.asset().meshes[0].positions[i][2] + 0.1).abs() < 1e-12);
        }
        assert_eq!(
            &c.asset().meshes[0].positions[5..],
            &a.meshes[0].positions[5..]
        );
        assert_eq!(out.effect.moved_groups, 5);
        assert_eq!(out.transition_rings, 2);
        assert_eq!(out.moved_parent_faces.len(), 12);
        assert_eq!(out.effect.intersections, "unchecked");
        assert_eq!(
            c.asset().meshes[0].positions[5][1].to_bits(),
            (-0.0f64).to_bits()
        );
        c.verify_preservation().unwrap();
    }

    #[test]
    fn rejects_overlap_travel_cap_and_cancel_without_writing_parent() {
        let a = patch();
        let moving = set(&a, &(0..12).collect::<Vec<_>>());
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let err = local_offset(&mut c, &moving, &set(&a, &[0]), &params()).unwrap_err();
        assert_eq!(err.code, "edit_protected_overlap");
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let mut p = params();
        p.max_displacement_mm = 0.1;
        assert_eq!(
            local_offset(&mut c, &moving, &set(&a, &[12]), &p)
                .unwrap_err()
                .code,
            "edit_displacement_exceeded"
        );
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let limits = EditLimits {
            cancellation: Some(flag),
            ..EditLimits::default()
        };
        assert_eq!(
            Candidate::new(&a, FaceSet::default(), &limits)
                .err()
                .unwrap()
                .exit_code,
            130
        );
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let limits = EditLimits {
            cancellation: Some(flag.clone()),
            ..EditLimits::default()
        };
        let mut c = Candidate::new(&a, FaceSet::default(), &limits).unwrap();
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            local_offset(&mut c, &moving, &set(&a, &[12]), &params())
                .unwrap_err()
                .exit_code,
            130
        );
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);
    }

    #[test]
    fn closed_unanchored_shell_and_fully_fixed_patch_cannot_fake_thickening() {
        let a = asset(
            vec![mesh(
                "tetra-plus-pin",
                vec![
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    [0.0, 0.0, 1.0],
                    [10.0, 0.0, 0.0],
                    [11.0, 0.0, 0.0],
                    [10.0, 1.0, 0.0],
                ],
                vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3], [4, 5, 6]],
            )],
            &[(0, IDENTITY)],
        );
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        assert_eq!(
            local_offset(&mut c, &set(&a, &[0, 1, 2, 3]), &set(&a, &[4]), &params())
                .unwrap_err()
                .code,
            "edit_unanchored_patch"
        );
        let a = patch();
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        assert_eq!(
            local_offset(&mut c, &set(&a, &[0]), &set(&a, &[12]), &params())
                .unwrap_err()
                .code,
            "edit_no_change"
        );
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);
    }

    #[test]
    fn local_foldover_refuses_before_any_position_write() {
        let a = patch();
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let mut p = params();
        p.direction_world = [1.0, 0.0, 0.0];
        p.displacement_mm = 3.0;
        p.max_displacement_mm = 3.1;
        assert_eq!(
            local_offset(
                &mut c,
                &set(&a, &(0..12).collect::<Vec<_>>()),
                &set(&a, &[12]),
                &p
            )
            .unwrap_err()
            .code,
            "edit_local_foldover"
        );
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);
    }

    #[test]
    fn disconnected_coincident_fans_refuse_and_tight_work_stops_before_writes() {
        let a = asset(
            vec![mesh(
                "two-fans",
                vec![
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    [-1.0, 0.0, 0.0],
                    [0.0, -1.0, 0.0],
                    [2.0, 0.0, 0.0],
                    [0.0, 2.0, 0.0],
                    [-2.0, 0.0, 0.0],
                    [0.0, -2.0, 0.0],
                    [10.0, 0.0, 0.0],
                    [11.0, 0.0, 0.0],
                    [10.0, 1.0, 0.0],
                ],
                vec![
                    [0, 1, 2],
                    [0, 2, 3],
                    [0, 3, 4],
                    [0, 4, 1],
                    [0, 5, 6],
                    [0, 6, 7],
                    [0, 7, 8],
                    [0, 8, 5],
                    [9, 10, 11],
                ],
            )],
            &[(0, IDENTITY)],
        );
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        assert_eq!(
            local_offset(
                &mut c,
                &set(&a, &(0..8).collect::<Vec<_>>()),
                &set(&a, &[8]),
                &params()
            )
            .unwrap_err()
            .code,
            "edit_invalid_fan"
        );
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);

        let a = patch();
        let baseline = Candidate::new(&a, FaceSet::default(), &EditLimits::default())
            .unwrap()
            .work()
            .steps();
        let limits = EditLimits {
            max_work_steps: baseline + 2,
            ..EditLimits::default()
        };
        let mut c = Candidate::new(&a, FaceSet::default(), &limits).unwrap();
        assert_eq!(
            local_offset(
                &mut c,
                &set(&a, &(0..12).collect::<Vec<_>>()),
                &set(&a, &[12]),
                &params()
            )
            .unwrap_err()
            .code,
            "edit_budget_exceeded"
        );
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);
    }

    #[test]
    fn selected_patch_sort_work_refuses_after_geometry_scan_without_partial_edit() {
        let a = patch();
        let baseline = Candidate::new(&a, FaceSet::default(), &EditLimits::default())
            .unwrap()
            .work()
            .steps();
        // Allows the selection checkpoint and selected-face scan, but is too tight for
        // the first topology sort. This exercises a real selected patch rather than the
        // sort-charge arithmetic in isolation.
        let limits = EditLimits {
            max_work_steps: baseline + 4_500,
            ..EditLimits::default()
        };
        let mut c = Candidate::new(&a, FaceSet::default(), &limits).unwrap();
        let err = local_offset(
            &mut c,
            &set(&a, &(0..12).collect::<Vec<_>>()),
            &set(&a, &[12]),
            &params(),
        )
        .unwrap_err();
        assert_eq!(err.code, "edit_budget_exceeded");
        assert_eq!(err.field.as_deref(), Some("max_work_steps"));
        assert!(c.work().steps() > baseline + 4_140);
        assert!(c.is_failed());
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);
    }

    #[test]
    fn stl_copies_and_nonuniform_world_transform_keep_exact_identity() {
        let original = patch();
        let src = &original.meshes[0];
        let mut positions = Vec::new();
        let mut triangles = Vec::new();
        for tri in &src.triangles {
            let base = u32::try_from(positions.len()).unwrap();
            positions.extend(tri.map(|v| src.positions[v as usize]));
            triangles.push([base, base + 1, base + 2]);
        }
        let mut a = asset(
            vec![mesh("stl-soup", positions, triangles)],
            &[(0, IDENTITY)],
        );
        a.objects[0].transform[2][2] = 2.0;
        a.meshes[0].corner_normals = Some(vec![[0.0, 0.0, 1.0]; 3 * a.meshes[0].triangles.len()]);
        let before_normals = a.meshes[0].corner_normals.clone();
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let out = local_offset(
            &mut c,
            &set(&a, &(0..12).collect::<Vec<_>>()),
            &set(&a, &(12..20).collect::<Vec<_>>()),
            &params(),
        )
        .unwrap();
        for (i, tri) in c.asset().meshes[0].triangles[..4].iter().enumerate() {
            assert_eq!(tri[0], (i * 3) as u32);
            assert!((c.asset().meshes[0].positions[tri[0] as usize][2] + 0.1).abs() < 1e-12);
        }
        assert!((out.effect.max_world_displacement_mm - 0.2).abs() < 1e-12);
        assert_eq!(out.effect.stale_authored_normals, 12);
        assert_eq!(c.asset().meshes[0].corner_normals, before_normals);
        c.verify_preservation().unwrap();
    }

    #[test]
    fn selected_instance_is_realized_without_moving_its_peer() {
        let source = patch();
        let mut peer = IDENTITY;
        peer[0][3] = 20.0;
        let a = asset(vec![source.meshes[0].clone()], &[(0, IDENTITY), (0, peer)]);
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let out = local_offset(
            &mut c,
            &set(&a, &(0..12).collect::<Vec<_>>()),
            &set(&a, &[12]),
            &params(),
        )
        .unwrap();
        assert_eq!(out.effect.realized_meshes.len(), 1);
        assert_eq!(c.asset().objects[1].mesh, 0);
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);
        assert!((c.asset().meshes[c.asset().objects[0].mesh].positions[0][2] + 0.2).abs() < 1e-12);
        c.verify_preservation().unwrap();
    }

    #[test]
    fn rotated_nonuniform_and_mirrored_transforms_follow_world_delta_exactly() {
        for z_scale in [3.0, -3.0] {
            let mut a = patch();
            // Rotated in XY, nonuniformly scaled, and optionally mirrored in Z.
            a.objects[0].transform = [
                [0.0, -2.0, 0.0, 0.0],
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 0.0, z_scale, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ];
            let mut p = params();
            p.direction_world = [3.0, 4.0, 12.0];
            p.displacement_mm = 0.26;
            p.max_displacement_mm = 0.3;
            let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
            let out = local_offset(
                &mut c,
                &set(&a, &(0..12).collect::<Vec<_>>()),
                &set(&a, &[12]),
                &p,
            )
            .unwrap();
            let local_delta = sub(c.asset().meshes[0].positions[0], a.meshes[0].positions[0]);
            let actual_world_delta = linear(&a.objects[0].transform, local_delta);
            for (actual, expected) in actual_world_delta.into_iter().zip([0.06, 0.08, 0.24]) {
                assert!(
                    (actual - expected).abs() < 1e-12,
                    "{z_scale}: {actual} != {expected}"
                );
            }
            assert!((out.effect.max_world_displacement_mm - 0.26).abs() < 1e-12);
            assert_eq!(
                &c.asset().meshes[0].positions[5..],
                &a.meshes[0].positions[5..]
            );
            c.verify_preservation().unwrap();
        }
    }

    #[test]
    fn analytic_opposing_and_gap_surfaces_stay_pinned_for_postmeasurement() {
        let mut a = patch();
        let m = &mut a.meshes[0];
        let base = m.positions.len() as u32;
        m.positions.extend([
            [-1.0, -1.0, 0.8],
            [1.0, -1.0, 0.8],
            [0.0, 1.0, 0.8],
            [-1.0, -1.0, -0.6],
            [1.0, -1.0, -0.6],
            [0.0, 1.0, -0.6],
        ]);
        m.triangles
            .extend([[base, base + 1, base + 2], [base + 3, base + 4, base + 5]]);
        m.face_materials.extend([None, None]);
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let out = local_offset(
            &mut c,
            &set(&a, &(0..12).collect::<Vec<_>>()),
            &set(&a, &[20, 21]),
            &params(),
        )
        .unwrap();
        let q = &c.asset().meshes[0].positions;
        assert!((q[base as usize][2] - q[0][2] - 1.0).abs() < 1e-12);
        assert!((q[0][2] - q[base as usize + 3][2] - 0.4).abs() < 1e-12);
        assert_eq!(&q[base as usize..], &a.meshes[0].positions[base as usize..]);
        assert_eq!(out.effect.intersections, "unchecked");
        c.verify_preservation().unwrap();
    }
}
