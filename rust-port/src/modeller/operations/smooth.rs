//! Bounded native Taubin smoothing: a uniform umbrella step over FREE vertex groups only.
//!
//! A group is one vertex (indexed) or all vertices at one exact mesh-local position
//! (exact_position, -0.0 == +0.0) that are corners of selected faces. It is free only if
//! every incident face is selected, unprotected and nondegenerate, every incident edge has
//! exactly two uses, those faces form one connected closed fan, and no instance places it
//! in the bed band. Everything else is pinned: coincident petals and bow-tie fans that
//! merely share a position never move and never gain invented neighbour edges. Groups are
//! per mesh, so different objects are never coupled; an instanced mesh is copied first
//! unless every instance selects the same faces. Foldover is checked in world space after
//! every half-step; displacement is measured in world mm against this operation's input
//! and refused above the limit (never clamped). Positions are written only after every
//! gate passes. Authored corner attributes are never written; moved faces that carry
//! stored normals are counted as stale.
use super::{
    Candidate, EditExample, Effect, RealizedMesh, bits, budget, edit_error, invalid, linear,
    object_span, position_identity, world,
};
use crate::modeller::mesh::{Matrix4, Mesh, ModelResult};
use crate::modeller::select::{Connectivity, FaceSet};
use crate::modeller::spatial::FaceRef;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::mem::size_of;

pub const TAUBIN_LAMBDA: f64 = 0.5;
pub const TAUBIN_MU: f64 = -0.53;
pub const MAX_ITERATIONS: u32 = 100;
/// Estimated bytes per reserved entry of the transient group hash map: a 28-byte slot plus
/// control byte, times the table's power-of-two growth over 7/8 load (at most about 2.3x).
const GROUP_ENTRY_BYTES: u64 = 96;

fn exact_position() -> Connectivity {
    Connectivity::ExactPosition
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaubinParams {
    #[serde(default = "exact_position")]
    pub connectivity: Connectivity,
    /// One lambda and one mu half-step per iteration, 1..=100.
    pub iterations: u32,
    /// World mm, finite and positive.
    pub max_displacement_mm: f64,
    /// World Z of the bed plane.
    pub bed_z_mm: f64,
    /// Groups with any instance at world z <= bed_z_mm + bed_band_mm are pinned.
    pub bed_band_mm: f64,
}

pub fn smooth(
    candidate: &mut Candidate<'_>,
    parent_faces: &FaceSet,
    params: &TaubinParams,
) -> ModelResult<Effect> {
    candidate.usable()?;
    let result = run(candidate, parent_faces, params);
    if result.is_err() {
        candidate.failed = true;
    }
    result
}

fn validate(p: &TaubinParams) -> ModelResult<()> {
    if !(1..=MAX_ITERATIONS).contains(&p.iterations) {
        return Err(invalid("iterations", "iterations must be 1..=100"));
    }
    if !(p.max_displacement_mm.is_finite() && p.max_displacement_mm > 0.0) {
        return Err(invalid(
            "max_displacement_mm",
            "max_displacement_mm must be finite and positive",
        ));
    }
    if !p.bed_z_mm.is_finite() {
        return Err(invalid("bed_z_mm", "bed_z_mm must be finite"));
    }
    if !(p.bed_band_mm.is_finite() && p.bed_band_mm >= 0.0) {
        return Err(invalid(
            "bed_band_mm",
            "bed_band_mm must be finite and nonnegative",
        ));
    }
    Ok(())
}

/// One smoothing pass over one current mesh, shared by `users` with identical selections.
struct Job {
    mesh: usize,
    users: Vec<usize>,
    faces: Vec<usize>,
}

/// Position writes staged until every job has passed every gate.
struct Staged {
    mesh: usize,
    writes: Vec<(u32, [f64; 3])>,
    /// Bytes admitted for `writes`; released only after they are applied.
    admitted: u64,
}

fn checked(a: usize, b: usize) -> ModelResult<usize> {
    a.checked_mul(b).ok_or_else(|| budget("max_bytes"))
}

fn run(c: &mut Candidate<'_>, parent_faces: &FaceSet, p: &TaubinParams) -> ModelResult<Effect> {
    validate(p)?;
    if parent_faces.is_empty() {
        return Err(invalid("faces", "smoothing needs a nonempty selection"));
    }
    let steps_before = c.work.steps();
    let current = c.map_selection(parent_faces)?;
    let mut effect = Effect::new("smooth");
    effect.selected_faces = current.len() as u64;
    effect.iterations = p.iterations;
    // Plan scratch (grouping, jobs) stays admitted until the writes are applied; meshes
    // realized during planning are retained candidate data and are never released here.
    let (jobs, plan_scratch) = plan(c, &current, &mut effect)?;
    let mut staged = c.work.vec::<Staged>(jobs.len())?;
    let staged_header = checked(jobs.len(), size_of::<Staged>())? as u64;
    for job in &jobs {
        c.work.check()?;
        staged.push(run_job(c, job, p, &mut effect)?);
    }
    if effect.moved_groups == 0 {
        return Err(edit_error(
            "edit_no_change",
            "faces",
            format!("smoothing moved nothing (pinned groups: {:?})", effect.pins),
            1,
        ));
    }
    let mut applied = 0_u64;
    for s in &staged {
        let positions = &mut c.asset.meshes[s.mesh].positions;
        for &(v, q) in &s.writes {
            positions[v as usize] = q;
        }
        applied = applied.saturating_add(s.admitted);
    }
    drop(staged);
    drop(jobs);
    // The mapped current set is this kernel's temporary (admitted by map_selection).
    let mapped = current.allocated_bytes();
    drop(current);
    c.work.release(
        applied
            .saturating_add(staged_header)
            .saturating_add(plan_scratch)
            .saturating_add(mapped),
    );
    effect.work_steps = c.work.steps() - steps_before;
    effect.peak_bytes = c.work.peak_bytes();
    Ok(effect)
}

/// Estimated bytes per selected object in the grouping map: map node share, the per-mesh
/// entry vector slot, the job and its one-user vector.
const PLAN_OBJECT_BYTES: u64 = 256;

/// Group the selection by current mesh; copy an instanced mesh unless every object placing
/// it selects exactly the same faces. Returns the jobs and the scratch bytes admitted for
/// them (realized meshes are admitted separately by `realize_object` and retained).
fn plan(
    c: &mut Candidate<'_>,
    current: &FaceSet,
    effect: &mut Effect,
) -> ModelResult<(Vec<Job>, u64)> {
    let faces = current.faces();
    let mut selecting_objects = 0_usize;
    let mut i = 0;
    while i < faces.len() {
        let object = faces[i].object;
        i += faces[i..].partition_point(|f| f.object == object);
        selecting_objects += 1;
    }
    c.work.step(selecting_objects as u64)?;
    let mut scratch = 0_u64;
    let object_bytes = (selecting_objects as u64).saturating_mul(PLAN_OBJECT_BYTES);
    c.work.admit(object_bytes)?;
    scratch += object_bytes;
    let mut by_mesh: BTreeMap<usize, Vec<(usize, &[FaceRef])>> = BTreeMap::new();
    let mut i = 0;
    while i < faces.len() {
        let object = faces[i].object;
        let end = i + faces[i..].partition_point(|f| f.object == object);
        let entries = by_mesh.entry(faces[i].mesh).or_default();
        entries
            .try_reserve_exact(1)
            .map_err(|_| budget("allocation"))?;
        entries.push((object, &faces[i..end]));
        i = end;
    }
    let mut jobs = Vec::new();
    jobs.try_reserve_exact(selecting_objects)
        .map_err(|_| budget("allocation"))?;
    for (mesh, entries) in by_mesh {
        c.work.check()?;
        let placements = c.asset.objects.iter().filter(|o| o.mesh == mesh).count();
        c.work.step(c.asset.objects.len() as u64)?;
        let mut users = c.work.vec::<usize>(placements)?;
        scratch += checked(placements, size_of::<usize>())? as u64;
        users.extend(
            c.asset
                .objects
                .iter()
                .enumerate()
                .filter(|(_, o)| o.mesh == mesh)
                .map(|(u, _)| u),
        );
        let mut selecting = c.work.vec::<usize>(entries.len())?;
        scratch += checked(entries.len(), size_of::<usize>())? as u64;
        selecting.extend(entries.iter().map(|e| e.0));
        let same = selecting == users
            && entries.windows(2).all(|w| {
                w[0].1.len() == w[1].1.len()
                    && w[0].1.iter().zip(w[1].1).all(|(a, b)| a.face == b.face)
            });
        let indices = |slice: &[FaceRef],
                       work: &mut super::Work,
                       scratch: &mut u64|
         -> ModelResult<Vec<usize>> {
            let mut v = work.vec::<usize>(slice.len())?;
            *scratch += checked(slice.len(), size_of::<usize>())? as u64;
            v.extend(slice.iter().map(|f| f.face));
            Ok(v)
        };
        if same {
            let faces = indices(entries[0].1, &mut c.work, &mut scratch)?;
            jobs.push(Job {
                mesh,
                users: selecting,
                faces,
            });
            continue;
        }
        for (object, slice) in entries {
            let target = match c.realize_object(object)? {
                Some(to) => {
                    let entry = size_of::<RealizedMesh>() as u64;
                    c.work.admit(entry)?;
                    scratch += entry;
                    effect
                        .realized_meshes
                        .try_reserve_exact(1)
                        .map_err(|_| budget("allocation"))?;
                    effect.realized_meshes.push(RealizedMesh {
                        object,
                        from_mesh: mesh,
                        to_mesh: to,
                    });
                    to
                }
                None => mesh,
            };
            let faces = indices(slice, &mut c.work, &mut scratch)?;
            // The one-user vector is covered by PLAN_OBJECT_BYTES.
            let mut users = Vec::new();
            users
                .try_reserve_exact(1)
                .map_err(|_| budget("allocation"))?;
            users.push(object);
            jobs.push(Job {
                mesh: target,
                users,
                faces,
            });
        }
    }
    Ok((jobs, scratch))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Free,
    Pinned,
}

fn key(mesh: &Mesh, connectivity: Connectivity, v: u32) -> [u64; 3] {
    match connectivity {
        Connectivity::ExactPosition => position_identity(mesh.positions[v as usize]),
        // Finite positions never carry these NaN bit patterns, so keys cannot collide.
        Connectivity::Indexed => [u64::from(v), u64::MAX, u64::MAX],
    }
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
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
fn finite_nonzero(n: [f64; 3]) -> bool {
    n.iter().all(|x| x.is_finite()) && dot(n, n) > 0.0 && dot(n, n).is_finite()
}
fn world_normal(t: &Matrix4, p: [[f64; 3]; 3]) -> [f64; 3] {
    let w = p.map(|q| world(t, q));
    cross(sub(w[1], w[0]), sub(w[2], w[0]))
}

/// Union-find root with path halving.
fn root(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        parent[x as usize] = parent[parent[x as usize] as usize];
        x = parent[x as usize];
    }
    x
}

/// The parent face a current face came from (removed parent faces are skipped).
fn parent_face(mapping: &super::FaceMapping, object: usize, current_face: usize) -> FaceRef {
    let m = &mapping.objects[object];
    let mut face = current_face;
    for &r in &m.removed {
        if r <= face {
            face += 1;
        } else {
            break;
        }
    }
    FaceRef {
        object,
        mesh: m.parent_mesh,
        face,
    }
}

fn run_job(
    c: &mut Candidate<'_>,
    job: &Job,
    p: &TaubinParams,
    effect: &mut Effect,
) -> ModelResult<Staged> {
    let mesh = &c.asset.meshes[job.mesh];
    let work = &mut c.work;
    let resident_before = work.resident_bytes();
    let face_count = mesh.triangles.len();
    if face_count > u32::MAX as usize {
        return Err(budget("max_bytes"));
    }
    let mut transforms = work.vec::<Matrix4>(job.users.len())?;
    transforms.extend(job.users.iter().map(|&u| c.asset.objects[u].transform));
    let selected = |f: usize| job.faces.binary_search(&f).is_ok();

    // Protected faces of this mesh, in current indices, over every user (exact upper bound).
    let bound = job
        .users
        .iter()
        .map(|&u| object_span(c.protected.faces(), u).len())
        .sum();
    let mut protected = work.vec::<usize>(bound)?;
    for &u in &job.users {
        for &f in object_span(c.protected.faces(), u) {
            work.step(1)?;
            if let Some(cf) = c.mapping.try_map(f)? {
                protected.push(cf.face);
            }
        }
    }
    protected.sort_unstable();
    protected.dedup();
    let is_protected = |f: usize| protected.binary_search(&f).is_ok();

    // 1. Groups: the keys of every corner of every selected face.
    work.admit((job.faces.len() as u64).saturating_mul(3 * GROUP_ENTRY_BYTES))?;
    let mut gid: HashMap<[u64; 3], u32> = HashMap::new();
    gid.try_reserve(job.faces.len().saturating_mul(3))
        .map_err(|_| budget("allocation"))?;
    for &f in &job.faces {
        work.step(1)?;
        for &v in &mesh.triangles[f] {
            let next = gid.len() as u32;
            gid.entry(key(mesh, p.connectivity, v)).or_insert(next);
        }
    }
    let groups = gid.len();

    // 2. Incidence: every corner of EVERY face of the mesh whose key is a group, so edge
    // uses and unselected neighbours are complete.
    let mut start = work.vec::<usize>(groups + 1)?;
    start.resize(groups + 1, 0);
    for t in &mesh.triangles {
        work.step(1)?;
        for &v in t {
            if let Some(&g) = gid.get(&key(mesh, p.connectivity, v)) {
                start[g as usize + 1] += 1;
            }
        }
    }
    for g in 0..groups {
        start[g + 1] += start[g];
    }
    let total = start[groups];
    let mut incidence = work.vec::<(u32, u8)>(total)?;
    incidence.resize(total, (0, 0));
    let mut fill = work.vec::<usize>(groups)?;
    fill.extend_from_slice(&start[..groups]);
    for (f, t) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        for (k, &v) in t.iter().enumerate() {
            if let Some(&g) = gid.get(&key(mesh, p.connectivity, v)) {
                incidence[fill[g as usize]] = (f as u32, k as u8);
                fill[g as usize] += 1;
            }
        }
    }
    let corner_group = |f: usize, k: usize| {
        gid.get(&key(mesh, p.connectivity, mesh.triangles[f][k]))
            .copied()
    };
    let degenerate = |f: usize| {
        let t = mesh.triangles[f];
        let keys = t.map(|v| key(mesh, p.connectivity, v));
        if keys[0] == keys[1] || keys[1] == keys[2] || keys[0] == keys[2] {
            return true;
        }
        let q = t.map(|v| mesh.positions[v as usize]);
        !finite_nonzero(cross(sub(q[1], q[0]), sub(q[2], q[0])))
    };

    // 3. Classify every group; record neighbour lists of free groups.
    let max_degree = (0..groups)
        .map(|g| start[g + 1] - start[g])
        .max()
        .unwrap_or(0);
    let mut edges = work.vec::<(u32, u32)>(checked(2, max_degree)?)?;
    let mut uses = work.vec::<(usize, usize)>(checked(2, max_degree)?)?;
    let mut fan = work.vec::<u32>(max_degree)?;
    let mut members = work.vec::<u32>(max_degree)?;
    let mut state = work.vec::<State>(groups)?;
    let mut nbr_start = work.vec::<usize>(groups + 1)?;
    let mut nbrs = work.vec::<u32>(total)?;
    let mut initial = work.vec::<[f64; 3]>(groups)?;
    nbr_start.push(0);
    for g in 0..groups {
        let incident = &incidence[start[g]..start[g + 1]];
        work.step(incident.len() as u64 + 1)?;
        let (f0, k0) = incident[0];
        initial.push(mesh.positions[mesh.triangles[f0 as usize][k0 as usize] as usize]);
        let mut reason = if incident.iter().any(|&(f, _)| is_protected(f as usize)) {
            Some("protected")
        } else if incident.iter().any(|&(f, _)| !selected(f as usize)) {
            Some("unselected")
        } else if incident.iter().any(|&(f, _)| degenerate(f as usize)) {
            Some("degenerate")
        } else {
            None
        };
        if reason.is_none() {
            // Every incident face is selected and nondegenerate, so all its corners are groups.
            edges.clear();
            for (i, &(f, k)) in incident.iter().enumerate() {
                let (f, k) = (f as usize, k as usize);
                for other in [(k + 1) % 3, (k + 2) % 3] {
                    let n = corner_group(f, other).expect("selected face corners are groups");
                    edges.push((n, i as u32));
                }
            }
            edges.sort_unstable();
            uses.clear();
            let mut j = 0;
            while j < edges.len() {
                let mut e = j + 1;
                while e < edges.len() && edges[e].0 == edges[j].0 {
                    e += 1;
                }
                uses.push((j, e - j));
                j = e;
            }
            if uses.iter().any(|&(_, n)| n > 2) {
                reason = Some("nonmanifold");
            } else if uses.iter().any(|&(_, n)| n < 2) {
                reason = Some("boundary");
            } else {
                // Link graph: faces joined across each shared edge; one closed fan = one component.
                fan.clear();
                fan.extend(0..incident.len() as u32);
                for &(j, _) in &uses {
                    let (a, b) = (root(&mut fan, edges[j].1), root(&mut fan, edges[j + 1].1));
                    if a != b {
                        fan[a.max(b) as usize] = a.min(b);
                    }
                }
                let components = (0..incident.len() as u32)
                    .filter(|&x| root(&mut fan, x) == x)
                    .count();
                if components != 1 {
                    reason = Some("multi_fan");
                } else if transforms
                    .iter()
                    .any(|t| world(t, initial[g])[2] <= p.bed_z_mm + p.bed_band_mm)
                {
                    reason = Some("bed");
                } else {
                    nbrs.extend(uses.iter().map(|&(j, _)| edges[j].0));
                }
            }
        }
        match reason {
            Some(r) => {
                effect.pin(r, 1);
                state.push(State::Pinned);
            }
            None => state.push(State::Free),
        }
        nbr_start.push(nbrs.len());
    }
    if p.connectivity == Connectivity::Indexed {
        // Indexed groups are single vertices, so a separate vertex of an unselected or
        // protected face can sit at the same position. That position must stay byte-exact.
        let mut positions = work.vec::<([u64; 3], u32)>(groups)?;
        positions.extend(
            (0..groups)
                .filter(|&g| state[g] == State::Free)
                .map(|g| (position_identity(initial[g]), g as u32)),
        );
        positions.sort_unstable();
        if !positions.is_empty() {
            for (f, t) in mesh.triangles.iter().enumerate() {
                work.step(1)?;
                if selected(f) && !is_protected(f) {
                    continue;
                }
                for &v in t {
                    let id = position_identity(mesh.positions[v as usize]);
                    let lo = positions.partition_point(|e| e.0 < id);
                    for &(_, g) in positions[lo..].iter().take_while(|e| e.0 == id) {
                        if state[g as usize] == State::Free {
                            state[g as usize] = State::Pinned;
                            effect.pin("coincident_fixed", 1);
                        }
                    }
                }
            }
        }
    }
    let mut free = work.vec::<usize>(groups)?;
    free.extend((0..groups).filter(|&g| state[g] == State::Free));
    if free.is_empty() {
        work.release(work.resident_bytes() - resident_before);
        return Ok(Staged {
            mesh: job.mesh,
            writes: Vec::new(),
            admitted: 0,
        });
    }

    // 4. Faces whose shape can change, their groups, and their world normals before.
    let mut affected = work.vec::<u32>(free.iter().map(|&g| start[g + 1] - start[g]).sum())?;
    for &g in &free {
        affected.extend(incidence[start[g]..start[g + 1]].iter().map(|&(f, _)| f));
    }
    affected.sort_unstable();
    affected.dedup();
    let mut face_groups = work.vec::<[u32; 3]>(affected.len())?;
    for &f in &affected {
        let f = f as usize;
        face_groups.push(std::array::from_fn(|k| {
            corner_group(f, k).expect("affected faces are selected")
        }));
    }
    let mut before = work.vec::<[f64; 3]>(checked(affected.len(), transforms.len())?)?;
    for (a, fg) in face_groups.iter().enumerate() {
        for (ui, t) in transforms.iter().enumerate() {
            let n = world_normal(t, fg.map(|g| initial[g as usize]));
            if !finite_nonzero(n) {
                return Err(invalid(
                    "objects",
                    format!(
                        "object {} face {} has no finite nonzero world area under its transform",
                        job.users[ui], affected[a]
                    ),
                ));
            }
            before.push(n);
        }
    }

    // 5. Uniform Taubin half-steps with a world foldover gate after each.
    let mut pos = work.vec::<[f64; 3]>(groups)?;
    pos.extend_from_slice(&initial);
    let mut next = work.vec::<[f64; 3]>(groups)?;
    next.extend_from_slice(&initial);
    for iteration in 0..p.iterations {
        for (half, factor) in [("lambda", TAUBIN_LAMBDA), ("mu", TAUBIN_MU)] {
            work.step((free.len() as u64).saturating_add(before.len() as u64))?;
            next.copy_from_slice(&pos);
            for &g in &free {
                let ring = &nbrs[nbr_start[g]..nbr_start[g + 1]];
                let mut avg = [0.0; 3];
                for &n in ring {
                    for k in 0..3 {
                        avg[k] += pos[n as usize][k];
                    }
                }
                let count = ring.len() as f64;
                next[g] =
                    std::array::from_fn(|k| pos[g][k] + factor * (avg[k] / count - pos[g][k]));
            }
            std::mem::swap(&mut pos, &mut next);
            for (a, fg) in face_groups.iter().enumerate() {
                for (ui, t) in transforms.iter().enumerate() {
                    let n = world_normal(t, fg.map(|g| pos[g as usize]));
                    let ok = finite_nonzero(n) && dot(n, before[a * transforms.len() + ui]) > 0.0;
                    if !ok {
                        let object = job.users[ui];
                        let face = FaceRef {
                            object,
                            mesh: job.mesh,
                            face: affected[a] as usize,
                        };
                        return Err(edit_error(
                            "edit_local_foldover",
                            "faces",
                            format!(
                                "object {object} face {} (parent face {}) folds over or degenerates after iteration {} {half} half-step",
                                face.face,
                                parent_face(&c.mapping, object, face.face).face,
                                iteration + 1
                            ),
                            1,
                        ));
                    }
                }
            }
        }
    }

    // 6. World displacement against this operation's input; refused, never clamped.
    let mut worst = (0.0_f64, 0_usize, 0_usize);
    for &g in &free {
        let d = sub(pos[g], initial[g]);
        for (ui, t) in transforms.iter().enumerate() {
            let w = linear(t, d);
            let length = dot(w, w).sqrt();
            if !(length <= worst.0) {
                worst = (length, g, ui);
            }
        }
    }
    if !(worst.0 <= p.max_displacement_mm) {
        let (length, g, ui) = worst;
        let (f, _) = incidence[start[g]];
        let object = job.users[ui];
        return Err(edit_error(
            "edit_displacement_exceeded",
            "max_displacement_mm",
            format!(
                "measured displacement {length:.6} mm exceeds max_displacement_mm {:.6} at object {object} near face {} (parent face {})",
                p.max_displacement_mm,
                f,
                parent_face(&c.mapping, object, f as usize).face
            ),
            1,
        ));
    }
    effect.max_world_displacement_mm = effect.max_world_displacement_mm.max(worst.0);

    // Changed free geometry may not end below the declared bed plane in any instance. Bed
    // pinning was decided from the initial positions; entering the band from above is allowed.
    for &g in &free {
        if bits(pos[g]) == bits(initial[g]) {
            continue;
        }
        for (ui, t) in transforms.iter().enumerate() {
            let z = world(t, pos[g])[2];
            if !(z >= p.bed_z_mm) {
                let (f, _) = incidence[start[g]];
                let object = job.users[ui];
                return Err(edit_error(
                    "edit_below_bed",
                    "bed_z_mm",
                    format!(
                        "smoothed position reaches world z {z:.6} mm, below bed_z_mm {:.6}, at object {object} near face {} (parent face {})",
                        p.bed_z_mm,
                        f,
                        parent_face(&c.mapping, object, f as usize).face
                    ),
                    1,
                ));
            }
        }
    }

    // 7. Stage writes for every group whose bytes changed; count stale authored normals.
    let mut moved = work.vec::<usize>(free.len())?;
    moved.extend(
        free.iter()
            .copied()
            .filter(|&g| bits(pos[g]) != bits(initial[g])),
    );
    // Staged writes: one exact upper-bound buffer (members <= incident corners), admitted
    // once here and released by `run` only after the writes are applied.
    let write_bound: usize = moved.iter().map(|&g| start[g + 1] - start[g]).sum();
    let staged_admitted = checked(write_bound, size_of::<(u32, [f64; 3])>())? as u64;
    let mut writes = work.vec::<(u32, [f64; 3])>(write_bound)?;
    for &g in &moved {
        members.clear();
        for &(f, k) in &incidence[start[g]..start[g + 1]] {
            members.push(mesh.triangles[f as usize][k as usize]);
        }
        members.sort_unstable();
        members.dedup();
        writes.extend(members.iter().map(|&v| (v, pos[g])));
    }
    let moved_set = |g: u32| moved.binary_search(&(g as usize)).is_ok();
    if mesh.corner_normals.is_some() {
        let stale = face_groups
            .iter()
            .filter(|fg| fg.iter().any(|&g| moved_set(g)))
            .count() as u64;
        effect.stale_authored_normals += stale * job.users.len() as u64;
    }
    effect.moved_groups += moved.len() as u64;
    effect.moved_vertices += writes.len() as u64;
    for &u in &job.users {
        effect.add_object(u);
    }
    if !moved.is_empty() {
        let max_examples = work.limits().max_examples;
        let (f, _) = incidence[start[moved[0]]];
        effect.note(
            max_examples,
            EditExample {
                kind: "moved_group".into(),
                parent_face: Some(parent_face(&c.mapping, job.users[0], f as usize)),
                face: Some(FaceRef {
                    object: job.users[0],
                    mesh: job.mesh,
                    face: f as usize,
                }),
                detail: format!("{} free groups, {} moved", free.len(), moved.len()),
            },
        );
    }
    // Release this job's scratch only; the staged writes stay admitted (see `run`).
    let scratch = work.resident_bytes() - resident_before - staged_admitted;
    work.release(scratch);
    Ok(Staged {
        mesh: job.mesh,
        writes,
        admitted: staged_admitted,
    })
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::super::{Candidate, EditLimits, FaceSet};
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Material, ModelAsset};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn params(iterations: u32, max_displacement_mm: f64) -> TaubinParams {
        TaubinParams {
            connectivity: Connectivity::ExactPosition,
            iterations,
            max_displacement_mm,
            bed_z_mm: -100.0,
            bed_band_mm: 0.0,
        }
    }
    fn all_faces(a: &ModelAsset, object: usize) -> FaceSet {
        let mesh = a.objects[object].mesh;
        FaceSet::from_faces(
            a,
            (0..a.meshes[mesh].triangles.len()).map(|i| f(object, mesh, i)),
        )
        .unwrap()
    }
    fn smoothed(
        a: &ModelAsset,
        sel: &FaceSet,
        p: &TaubinParams,
    ) -> (ModelResult<Effect>, ModelAsset, bool) {
        let mut c = Candidate::new(a, FaceSet::default(), &EditLimits::default()).unwrap();
        let r = smooth(&mut c, sel, p);
        (r, c.asset().clone(), c.is_failed())
    }
    /// Apex height after `n` uniform Taubin iterations when the ring is fixed at z = ring_z.
    fn apex(mut z: f64, ring_z: f64, n: u32) -> f64 {
        for _ in 0..n {
            z += TAUBIN_LAMBDA * (ring_z - z);
            z += TAUBIN_MU * (ring_z - z);
        }
        z
    }

    #[test]
    fn one_uniform_iteration_moves_only_the_free_apex() {
        let a = asset(vec![square_fan()], &[(0, IDENTITY)]);
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let e = smooth(&mut c, &all_faces(&a, 0), &params(1, 1.0)).unwrap();
        let q = c.asset().meshes[0].positions.clone();
        // Hand value: 1 -> 1 + 0.5 (0 - 1) = 0.5 -> 0.5 - 0.53 (0 - 0.5) = 0.765.
        assert!((q[0][2] - 0.765).abs() < 1e-12, "{}", q[0][2]);
        assert_eq!(
            (q[0][0].to_bits(), q[0][1].to_bits()),
            (0.0f64.to_bits(), 0.0f64.to_bits())
        );
        assert_eq!(&q[1..], &a.meshes[0].positions[1..]);
        assert_eq!(
            (e.moved_groups, e.moved_vertices, e.selected_faces),
            (1, 1, 4)
        );
        assert_eq!(e.pins.get("boundary"), Some(&4));
        assert!((e.max_world_displacement_mm - 0.235).abs() < 1e-12);
        assert_eq!(
            (
                e.intersections.as_str(),
                e.stale_authored_normals,
                e.objects.as_slice()
            ),
            ("unchecked", 0, &[0][..])
        );
        let r = c.verify_preservation().unwrap();
        assert_eq!(r.changed_corners, 4);
        // Three iterations follow the same uniform rule.
        let (r, out, _) = smoothed(&a, &all_faces(&a, 0), &params(3, 1.0));
        r.unwrap();
        assert!((out.meshes[0].positions[0][2] - apex(1.0, 0.0, 3)).abs() < 1e-12);
    }

    #[test]
    fn stl_soup_moves_every_coincident_copy_together_only_under_exact_position() {
        let a = asset(vec![square_fan_soup()], &[(0, IDENTITY)]);
        let (r, out, _) = smoothed(&a, &all_faces(&a, 0), &params(1, 1.0));
        let e = r.unwrap();
        let q = &out.meshes[0].positions;
        for v in [0, 3, 6, 9] {
            assert!((q[v][2] - 0.765).abs() < 1e-12);
            assert_eq!(bits(q[v]), bits(q[0]));
        }
        for v in [1, 2, 4, 5, 7, 8, 10, 11] {
            assert_eq!(bits(q[v]), bits(a.meshes[0].positions[v]));
        }
        assert_eq!((e.moved_groups, e.moved_vertices), (1, 4));
        // Indexed soup: every edge has one use, nothing is free, nothing moves.
        let indexed = TaubinParams {
            connectivity: Connectivity::Indexed,
            ..params(1, 1.0)
        };
        let (r, out, failed) = smoothed(&a, &all_faces(&a, 0), &indexed);
        let e = r.unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("edit_no_change", 1));
        assert!(e.message.contains("boundary") && failed);
        assert_eq!(out.meshes[0].positions, a.meshes[0].positions);
    }

    #[test]
    fn coincident_petals_and_bow_ties_are_pinned_not_coupled() {
        // Two fans whose apexes are distinct vertices at one position; the second ring lies above.
        let mut m = square_fan();
        m.positions.extend([
            [0., 0., 1.],
            [1., 0., 2.],
            [0., 1., 2.],
            [-1., 0., 2.],
            [0., -1., 2.],
        ]);
        m.triangles
            .extend([[5, 6, 7], [5, 7, 8], [5, 8, 9], [5, 9, 6]]);
        m.face_materials = vec![None; 8];
        let a = asset(vec![m.clone()], &[(0, IDENTITY)]);
        let (r, out, _) = smoothed(&a, &all_faces(&a, 0), &params(1, 1.0));
        let e = r.unwrap_err();
        assert_eq!(e.code, "edit_no_change");
        assert!(e.message.contains("multi_fan"), "{}", e.message);
        assert_eq!(out.meshes[0].positions, a.meshes[0].positions);
        // Indexed keeps the apexes separate: each fan smooths toward its own ring.
        let indexed = TaubinParams {
            connectivity: Connectivity::Indexed,
            ..params(1, 1.0)
        };
        let (r, out, _) = smoothed(&a, &all_faces(&a, 0), &indexed);
        assert_eq!(r.unwrap().moved_groups, 2);
        assert!((out.meshes[0].positions[0][2] - apex(1.0, 0.0, 1)).abs() < 1e-12);
        assert!((out.meshes[0].positions[5][2] - apex(1.0, 2.0, 1)).abs() < 1e-12);
        // Only the first petal selected: its apex position is shared with the unselected
        // petal's apex, so it stays byte-exact under either connectivity.
        let first = FaceSet::from_faces(&a, (0..4).map(|i| f(0, 0, i))).unwrap();
        let e = smoothed(&a, &first, &indexed).0.unwrap_err();
        assert!(e.message.contains("coincident_fixed"), "{}", e.message);
        let e = smoothed(&a, &first, &params(1, 1.0)).0.unwrap_err();
        assert!(e.message.contains("unselected"), "{}", e.message);
        // A bow-tie: both fans share vertex 0 itself.
        let mut bow = m;
        for t in &mut bow.triangles[4..] {
            t[0] = 0;
        }
        let b = asset(vec![bow], &[(0, IDENTITY)]);
        let (r, _, _) = smoothed(&b, &all_faces(&b, 0), &indexed);
        assert!(r.unwrap_err().message.contains("multi_fan"));
    }

    #[test]
    fn unselected_protected_bed_nonmanifold_and_degenerate_neighbours_pin_the_apex() {
        let a = asset(vec![square_fan()], &[(0, IDENTITY)]);
        let half = FaceSet::from_faces(&a, [f(0, 0, 0), f(0, 0, 1)]).unwrap();
        let (r, _, _) = smoothed(&a, &half, &params(1, 1.0));
        assert!(r.unwrap_err().message.contains("unselected"));
        let protected = FaceSet::from_faces(&a, [f(0, 0, 2)]).unwrap();
        let mut c = Candidate::new(&a, protected, &EditLimits::default()).unwrap();
        let e = smooth(&mut c, &all_faces(&a, 0), &params(1, 1.0)).unwrap_err();
        assert!(e.message.contains("protected"), "{}", e.message);
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);
        // The apex sits at world z = 1: a band reaching it pins it; a band just short frees it.
        let bed = |band: f64| TaubinParams {
            bed_z_mm: 0.0,
            bed_band_mm: band,
            ..params(1, 1.0)
        };
        assert!(
            smoothed(&a, &all_faces(&a, 0), &bed(1.0))
                .0
                .unwrap_err()
                .message
                .contains("bed")
        );
        assert_eq!(
            smoothed(&a, &all_faces(&a, 0), &bed(0.99))
                .0
                .unwrap()
                .moved_groups,
            1
        );
        // That free apex ended at 0.765, inside the band: entering the band is allowed. With
        // the bed plane at 0.8 the apex starts free (1 > 0.8) but would end below the bed:
        // refused with the measured height, nothing written. At 0.7 it stays above and passes.
        let plane = |z: f64| TaubinParams {
            bed_z_mm: z,
            bed_band_mm: 0.0,
            ..params(1, 1.0)
        };
        let (r, out, failed) = smoothed(&a, &all_faces(&a, 0), &plane(0.8));
        let e = r.unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("edit_below_bed", 1));
        assert!(e.message.contains("0.765000"), "{}", e.message);
        assert!(failed);
        assert_eq!(out.meshes[0].positions, a.meshes[0].positions);
        assert!(smoothed(&a, &all_faces(&a, 0), &plane(0.7)).0.is_ok());
        // A third face on edge (apex, ring 0).
        let mut fin = square_fan();
        fin.positions.push([1., 0., 1.]);
        fin.triangles.push([0, 1, 5]);
        fin.face_materials.push(None);
        let b = asset(vec![fin], &[(0, IDENTITY)]);
        assert!(
            smoothed(&b, &all_faces(&b, 0), &params(1, 1.0))
                .0
                .unwrap_err()
                .message
                .contains("nonmanifold")
        );
        // A repeated-vertex face at the apex.
        let mut sliver = square_fan();
        sliver.triangles.push([0, 1, 1]);
        sliver.face_materials.push(None);
        let d = asset(vec![sliver], &[(0, IDENTITY)]);
        assert!(
            smoothed(&d, &all_faces(&d, 0), &params(1, 1.0))
                .0
                .unwrap_err()
                .message
                .contains("degenerate")
        );
    }

    #[test]
    fn world_displacement_is_measured_under_the_object_transform_and_refused_not_clamped() {
        let a = asset(vec![square_fan()], &[(0, scale(2.0))]);
        let e = smoothed(&a, &all_faces(&a, 0), &params(1, 0.46))
            .0
            .unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("edit_displacement_exceeded", 1)
        );
        assert!(e.message.contains("0.470000"), "{}", e.message);
        let (r, out, _) = smoothed(&a, &all_faces(&a, 0), &params(1, 0.48));
        assert!((r.unwrap().max_world_displacement_mm - 0.47).abs() < 1e-12);
        assert!((out.meshes[0].positions[0][2] - 0.765).abs() < 1e-12);
        // A mirrored but nonsingular placement smooths identically in local coordinates.
        let mirror = [
            [-1., 0., 0., 0.],
            [0., 1., 0., 0.],
            [0., 0., 1., 0.],
            [0., 0., 0., 1.],
        ];
        let m = asset(vec![square_fan()], &[(0, mirror)]);
        let (r, out, _) = smoothed(&m, &all_faces(&m, 0), &params(1, 1.0));
        r.unwrap();
        assert!((out.meshes[0].positions[0][2] - 0.765).abs() < 1e-12);
    }

    #[test]
    fn a_half_step_foldover_refuses_and_writes_nothing() {
        // Flat star around the origin; the notch N = (0,-0.5) lets the umbrella step pull the
        // centre to (0, -1.464..), past N, flipping face (C, B1, N) in the lambda half-step.
        let ring = [
            [2., -2., 0.],
            [2., 2., 0.],
            [-2., 2., 0.],
            [-2., -2., 0.],
            [-1., -10., 0.],
            [0., -0.5, 0.],
            [1., -10., 0.],
        ];
        let mut positions = vec![[0., 0., 0.]];
        positions.extend(ring);
        let triangles = (0..7u32).map(|i| [0, 1 + i, 1 + (i + 1) % 7]).collect();
        let a = asset(vec![mesh("star", positions, triangles)], &[(0, IDENTITY)]);
        let (r, out, failed) = smoothed(&a, &all_faces(&a, 0), &params(1, 100.0));
        let e = r.unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("edit_local_foldover", 1));
        assert!(e.message.contains("iteration 1 lambda"), "{}", e.message);
        assert!(failed);
        assert_eq!(out.meshes[0].positions, a.meshes[0].positions);
    }

    #[test]
    fn authored_attributes_stay_exact_and_stale_normals_are_counted_honestly() {
        let mut m = square_fan();
        // A separate selected triangle whose corners are all boundary-pinned.
        m.positions
            .extend([[10., 0., 0.], [11., 0., 0.], [10., 1., 0.]]);
        m.triangles.push([5, 6, 7]);
        m.corner_normals = Some((0..15).map(|i| [0., (i as f64) / 15., 1.]).collect());
        m.corner_uv0 = Some((0..15).map(|i| [i as f64, 0.5]).collect());
        m.corner_colours = Some(vec![[1., 0., 0., 1.]; 15]);
        m.face_materials = vec![Some(0); 5];
        let mut a = asset(vec![m], &[(0, IDENTITY)]);
        a.materials.push(Material {
            name: "clay".into(),
            definition: serde_json::json!({"base": [1, 0, 0]}),
        });
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let e = smooth(&mut c, &all_faces(&a, 0), &params(1, 1.0)).unwrap();
        // Four fan faces moved; the separate triangle did not, so it is not stale.
        assert_eq!((e.moved_groups, e.stale_authored_normals), (1, 4));
        let (before, after) = (&a.meshes[0], &c.asset().meshes[0]);
        assert_eq!(before.corner_normals, after.corner_normals);
        assert_eq!(before.corner_uv0, after.corner_uv0);
        assert_eq!(before.corner_colours, after.corner_colours);
        assert_eq!(
            (&before.face_materials, &before.triangles),
            (&after.face_materials, &after.triangles)
        );
        assert_eq!(c.asset().materials, a.materials);
        c.verify_preservation().unwrap();
    }

    #[test]
    fn kernel_scratch_and_staged_writes_are_released_but_retained_data_is_not() {
        // The borrowed input set is the caller's; the mapped set, grouping, jobs and staged
        // writes are released. Retained: the allowed union (+ a realized mesh). Repeated
        // operations therefore do not accumulate kernel residency.
        let a = asset(vec![square_fan()], &[(0, IDENTITY)]);
        let sel = all_faces(&a, 0);
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let base = c.work().resident_bytes();
        for round in 1..=3 {
            smooth(&mut c, &sel, &params(1, 1.0)).unwrap();
            assert_eq!(
                c.work().resident_bytes(),
                base + c.allowed().allocated_bytes(),
                "round {round}"
            );
            assert!(c.work().peak_bytes() > c.work().resident_bytes());
        }
        // Each round smoothed the apex further toward the fixed ring.
        assert!((c.asset().meshes[0].positions[0][2] - apex(1.0, 0.0, 3)).abs() < 1e-12);
        let two = asset(vec![square_fan()], &[(0, IDENTITY), (0, IDENTITY)]);
        let sel = all_faces(&two, 0);
        let mut c = Candidate::new(&two, FaceSet::default(), &EditLimits::default()).unwrap();
        let base = c.work().resident_bytes();
        smooth(&mut c, &sel, &params(1, 1.0)).unwrap();
        // Charged on the candidate's source mesh (unchanged object-1 mesh) before copying.
        let realized = super::super::realized_mesh_bytes(&c.asset().meshes[0]).unwrap();
        assert_eq!(
            c.work().resident_bytes(),
            base + c.allowed().allocated_bytes() + realized
        );
    }

    #[test]
    fn instances_copy_on_write_unless_every_instance_selects_the_same_faces() {
        let a = asset(vec![square_fan()], &[(0, IDENTITY), (0, scale(2.0))]);
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let e = smooth(&mut c, &all_faces(&a, 0), &params(1, 1.0)).unwrap();
        assert_eq!(
            e.realized_meshes,
            vec![RealizedMesh {
                object: 0,
                from_mesh: 0,
                to_mesh: 1
            }]
        );
        assert_eq!(c.asset().objects[1].mesh, 0);
        assert_eq!(c.asset().meshes[0].positions, a.meshes[0].positions);
        assert!((c.asset().meshes[1].positions[0][2] - 0.765).abs() < 1e-12);
        c.verify_preservation().unwrap();
        // Both instances, identical faces: one shared edit; world displacement of the scaled one governs.
        let both = all_faces(&a, 0).union(&all_faces(&a, 1)).unwrap();
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let e = smooth(&mut c, &both, &params(1, 1.0)).unwrap();
        assert!(e.realized_meshes.is_empty());
        assert_eq!((e.objects.as_slice(), e.objects_total), (&[0, 1][..], 2));
        assert!((e.max_world_displacement_mm - 0.47).abs() < 1e-12);
        assert_eq!(c.asset().meshes.len(), 1);
        c.verify_preservation().unwrap();
    }

    #[test]
    fn parameters_cancellation_budget_and_removed_targets_refuse() {
        let a = asset(vec![square_fan()], &[(0, IDENTITY)]);
        let sel = all_faces(&a, 0);
        for bad in [
            params(0, 1.0),
            params(101, 1.0),
            params(1, 0.0),
            params(1, f64::NAN),
            TaubinParams {
                bed_band_mm: -1.0,
                ..params(1, 1.0)
            },
            TaubinParams {
                bed_z_mm: f64::INFINITY,
                ..params(1, 1.0)
            },
        ] {
            assert_eq!(smoothed(&a, &sel, &bad).0.unwrap_err().code, "edit_invalid");
        }
        assert!(serde_json::from_str::<TaubinParams>(r#"{"iterations":1,"max_displacement_mm":1,"bed_z_mm":0,"bed_band_mm":0,"lambda":0.6}"#).is_err());
        let p: TaubinParams = serde_json::from_str(
            r#"{"iterations":1,"max_displacement_mm":1,"bed_z_mm":0,"bed_band_mm":0}"#,
        )
        .unwrap();
        assert_eq!(p.connectivity, Connectivity::ExactPosition);
        // Cancellation after the candidate exists.
        let flag = Arc::new(AtomicBool::new(false));
        let mut c = Candidate::new(
            &a,
            FaceSet::default(),
            &EditLimits {
                cancellation: Some(flag.clone()),
                ..EditLimits::default()
            },
        )
        .unwrap();
        flag.store(true, Ordering::Relaxed);
        let e = smooth(&mut c, &sel, &params(1, 1.0)).unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("edit_cancelled", 130));
        assert!(c.is_failed());
        assert_eq!(
            smooth(&mut c, &sel, &params(1, 1.0)).unwrap_err().code,
            "edit_candidate_failed"
        );
        // Exactly the resident candidate, no room for kernel scratch.
        let resident = Candidate::new(&a, FaceSet::default(), &EditLimits::default())
            .unwrap()
            .work()
            .resident_bytes();
        let mut c = Candidate::new(
            &a,
            FaceSet::default(),
            &EditLimits {
                max_bytes: resident,
                ..EditLimits::default()
            },
        )
        .unwrap();
        assert_eq!(
            smooth(&mut c, &sel, &params(1, 1.0))
                .unwrap_err()
                .field
                .as_deref(),
            Some("max_bytes")
        );
        // A face removed by an earlier operation cannot be targeted again.
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        c.mapping.record_removed(0, &[3]).unwrap();
        c.asset.meshes[0].triangles.pop();
        c.asset.meshes[0].face_materials.pop();
        assert_eq!(
            smooth(&mut c, &sel, &params(1, 1.0)).unwrap_err().code,
            "edit_selection_removed"
        );
    }
}
