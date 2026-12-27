//! Atomic local seam repair preparation; no publication or inferred face selection.
use super::super::cut_candidate::LocalOutput;
use super::super::mesh::{ModelAsset, ModelResult};
use super::super::operations::repair_flap::ExactEdge;
use super::super::operations::repair_stitch::{StitchBatchReport, stitch_mesh};
use super::super::operations::{RepairParams, Work};
use super::super::repair_candidate::{self, RepairCandidate};
use super::super::select::FaceSet;
use super::super::spatial::FaceRef;
use super::error;

pub(super) fn prepare(
    parent: &ModelAsset,
    selected: &FaceSet,
    protected: &FaceSet,
    params: &RepairParams,
    work: &mut Work,
) -> ModelResult<(RepairCandidate, StitchBatchReport)> {
    let RepairParams::LocalStitch {
        stitches,
        flaps,
        protected_edges,
    } = params
    else {
        return Err(error(
            "edit_invalid",
            "parameters.kind",
            "Expected local_stitch.",
            2,
        ));
    };
    if stitches.is_empty() || stitches.len() > 16 || flaps.len() > 1 || protected_edges.len() > 128
    {
        return Err(error(
            "edit_invalid",
            "parameters",
            "Local repair admits 1..16 seam sites, at most one surplus flap and 128 explicit protected edges.",
            2,
        ));
    }
    let mut changed = work.vec::<FaceRef>(stitches.len() * 2 + flaps.len())?;
    let mut removed = work.vec::<FaceRef>(stitches.len() + flaps.len())?;
    for site in stitches {
        changed.extend_from_slice(&[site.degenerate, site.host]);
        removed.push(site.degenerate);
    }
    changed.extend_from_slice(flaps);
    removed.extend_from_slice(flaps);
    changed.sort_unstable();
    removed.sort_unstable();
    if changed.windows(2).any(|r| r[0] == r[1])
        || removed.windows(2).any(|r| r[0] == r[1])
        || changed.as_slice() != selected.faces()
    {
        return Err(error(
            "edit_repair_refused",
            "selection",
            "Select exactly the distinct declared seam hosts, collinear faces and surplus flaps.",
            2,
        ));
    }
    let changed_bytes = (changed.capacity() * std::mem::size_of::<FaceRef>()) as u64;
    drop(changed);
    work.release(changed_bytes);
    let removed = FaceSet::from_sorted_unique(parent, removed)?;
    let removed_bytes = removed.allocated_bytes();
    let first = selected.faces()[0]; // at least one declared seam, exact membership checked above
    let object = parent
        .objects
        .get(first.object)
        .ok_or_else(|| error("edit_invalid", "selection", "Missing object.", 2))?;
    if object.mesh != first.mesh {
        return Err(error(
            "edit_selection_stale",
            "selection",
            "Object mesh changed.",
            5,
        ));
    }
    let mesh = &parent.meshes[object.mesh];
    let mut edges = work.vec::<ExactEdge>(protected_edges.len())?;
    for edge in protected_edges {
        work.step(1)?;
        if edge.face.object != first.object || edge.face.mesh != first.mesh || edge.edge >= 3 {
            return Err(error(
                "edit_invalid",
                "parameters.protected_edges",
                "Protected edge must name a current face/edge on the repaired object.",
                2,
            ));
        }
        let tri = mesh.triangles.get(edge.face.face).ok_or_else(|| {
            error(
                "edit_invalid",
                "parameters.protected_edges",
                "Protected edge face is absent.",
                2,
            )
        })?;
        edges.push(ExactEdge {
            a: mesh.positions[tri[edge.edge as usize] as usize],
            b: mesh.positions[tri[(edge.edge as usize + 1) % 3] as usize],
        });
    }
    let edges_bytes = (edges.capacity() * std::mem::size_of::<ExactEdge>()) as u64;
    let mut report = None;
    let result = repair_candidate::prepare_repair(
        parent,
        selected,
        &removed,
        protected,
        |mesh, work| {
            let result = stitch_mesh(
                mesh,
                stitches,
                flaps,
                selected,
                protected,
                protected_edges,
                &edges,
                work,
            )?;
            report = Some(result.report);
            Ok(LocalOutput {
                mesh: result.mesh,
                faces: result.faces,
                split_corners: result.split_corners,
            })
        },
        work,
    )?;
    drop(edges);
    drop(removed);
    // Removed membership was admitted by this helper and by the candidate adapter.
    work.release(edges_bytes + 2 * removed_bytes);
    Ok((
        result,
        report.expect("successful kernel returned its compact report"),
    ))
}
