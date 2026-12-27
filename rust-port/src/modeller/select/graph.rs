//! Face adjacency of one mesh under an explicit connectivity policy.
//!
//! A graph is built per mesh and used only for faces of one object at a time, so it can
//! never connect different objects or instances. Faces connect only through an edge with
//! exactly two face uses; vertex-only contacts, boundary edges, non-manifold edges and
//! repeated-vertex faces never connect. Nothing in the stored mesh is modified.
use super::{Budget, budget_error, try_filled};
use crate::modeller::mesh::{Mesh, ModelResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Connectivity {
    /// Edges match only by shared vertex indices within the mesh.
    Indexed,
    /// Edge endpoints match by exact mesh-local position equality (-0.0 == +0.0);
    /// query identity only, never a weld of stored geometry.
    ExactPosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    /// The edge is used by exactly this one other face (a manifold edge).
    Shared(u32),
    /// The edge is used by this face only.
    Boundary,
    /// The edge is used by three or more faces; never traversed.
    Nonmanifold,
    /// The face has two corners with one identity; none of its edges is traversed.
    Degenerate,
}

pub(super) struct Graph {
    pub slots: Vec<[Slot; 3]>,
    pub shared_edges: u64,
    pub boundary_edges: u64,
    pub nonmanifold_edges: u64,
    pub degenerate_faces: u64,
}

/// Estimated (not measured) working bytes per face, charged once per cached (mesh, policy)
/// graph before allocation: identity map entry, identities, three edge uses and slots.
/// Per-query visited/distance/list tables are charged separately by each caller.
pub(super) const GRAPH_BYTES_PER_FACE: u64 = 256;

fn identity_key(p: [f64; 3]) -> [u64; 3] {
    // +0.0 maps -0.0 to +0.0, so signed zero cannot separate equal positions.
    p.map(|v| (v + 0.0).to_bits())
}

pub(super) fn identities(
    mesh: &Mesh,
    policy: Connectivity,
    budget: &mut Budget,
) -> ModelResult<Vec<[u32; 3]>> {
    let n = mesh.triangles.len();
    let mut ids: Vec<[u32; 3]> = Vec::new();
    ids.try_reserve_exact(n)
        .map_err(|_| budget_error("allocation"))?;
    match policy {
        Connectivity::Indexed => ids.extend_from_slice(&mesh.triangles),
        Connectivity::ExactPosition => {
            let mut map: HashMap<[u64; 3], u32> = HashMap::new();
            map.try_reserve(mesh.positions.len().min(n.saturating_mul(3)))
                .map_err(|_| budget_error("allocation"))?;
            for triangle in &mesh.triangles {
                budget.step(1)?;
                let mut corner = [0_u32; 3];
                for (slot, &index) in triangle.iter().enumerate() {
                    let next = map.len() as u32;
                    corner[slot] = *map
                        .entry(identity_key(mesh.positions[index as usize]))
                        .or_insert(next);
                }
                ids.push(corner);
            }
        }
    }
    Ok(ids)
}

pub(super) fn build(mesh: &Mesh, policy: Connectivity, budget: &mut Budget) -> ModelResult<Graph> {
    let n = mesh.triangles.len();
    if n > u32::MAX as usize {
        return Err(budget_error("max_faces"));
    }
    budget.charge((n as u64).saturating_mul(GRAPH_BYTES_PER_FACE), "max_bytes")?;
    let ids = identities(mesh, policy, budget)?;
    let mut slots = try_filled(n, [Slot::Boundary; 3])?;
    let mut uses: Vec<(u32, u32, u32, u8)> = Vec::new();
    uses.try_reserve_exact(n.saturating_mul(3))
        .map_err(|_| budget_error("allocation"))?;
    let mut degenerate_faces = 0;
    for (f, c) in ids.iter().enumerate() {
        budget.step(1)?;
        if c[0] == c[1] || c[1] == c[2] || c[0] == c[2] {
            slots[f] = [Slot::Degenerate; 3];
            degenerate_faces += 1;
            continue;
        }
        for k in 0..3 {
            let (u, v) = (c[k], c[(k + 1) % 3]);
            uses.push((u.min(v), u.max(v), f as u32, k as u8));
        }
    }
    drop(ids);
    budget.check()?;
    uses.sort_unstable();
    budget.check()?;
    let (mut shared_edges, mut boundary_edges, mut nonmanifold_edges) = (0, 0, 0);
    let mut start = 0;
    while start < uses.len() {
        budget.step(1)?;
        let mut end = start + 1;
        while end < uses.len() && (uses[end].0, uses[end].1) == (uses[start].0, uses[start].1) {
            end += 1;
        }
        match end - start {
            1 => boundary_edges += 1,
            2 => {
                let (a, b) = (uses[start], uses[start + 1]);
                slots[a.2 as usize][a.3 as usize] = Slot::Shared(b.2);
                slots[b.2 as usize][b.3 as usize] = Slot::Shared(a.2);
                shared_edges += 1;
            }
            _ => {
                for u in &uses[start..end] {
                    slots[u.2 as usize][u.3 as usize] = Slot::Nonmanifold;
                }
                nonmanifold_edges += 1;
            }
        }
        start = end;
    }
    Ok(Graph {
        slots,
        shared_edges,
        boundary_edges,
        nonmanifold_edges,
        degenerate_faces,
    })
}

/// Faces connected to `seed` through `Shared` slots (breadth first), in visiting order.
/// `visited` must have one entry per face; faces already visited are not revisited.
pub(super) fn component(
    graph: &Graph,
    seed: u32,
    visited: &mut [bool],
    budget: &mut Budget,
    out: &mut Vec<u32>,
) -> ModelResult<()> {
    if visited[seed as usize] {
        return Ok(());
    }
    visited[seed as usize] = true;
    let first = out.len();
    out.push(seed);
    let mut next = first;
    while next < out.len() {
        let f = out[next] as usize;
        next += 1;
        for slot in graph.slots[f] {
            budget.step(1)?;
            if let Slot::Shared(g) = slot {
                if !visited[g as usize] {
                    visited[g as usize] = true;
                    out.try_reserve(1).map_err(|_| budget_error("allocation"))?;
                    out.push(g);
                }
            }
        }
    }
    Ok(())
}
