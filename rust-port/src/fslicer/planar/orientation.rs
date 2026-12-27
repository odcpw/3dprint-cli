//! Explicit orientation-only authoring operation. Strict import never calls it.
//! Produces fresh STL bytes; it does not replace a source, select a candidate or
//! alter a manufacturing target. Only one closed convex inward shell is admitted.

use super::{AccuracyPolicy, ImplementationIdentity, Result, WorkBudget, error, load_object};
use crate::{
    evidence,
    manufacturing::{IDENTITY, ManufacturingObject},
};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrientationCandidateRecord {
    pub schema: String,
    pub implementation: ImplementationIdentity,
    pub source: ManufacturingObject,
    pub accuracy: AccuracyPolicy,
    pub output_sha256: String,
    pub output_bytes: u64,
    pub triangle_count: u64,
    /// Facet i is still facet i; only its vertex order is permuted.
    pub per_triangle_vertex_permutation: [usize; 3],
    pub maximum_vertex_displacement_mm: f64,
    pub scope: String,
}

#[derive(Debug)]
pub struct PreparedOrientationCandidate {
    pub stl: Vec<u8>,
    pub record: OrientationCandidateRecord,
}

/// Explicitly prepare an outward candidate from one inward convex STL shell.
///
/// Source-frame vertices and facet IDs are retained exactly; the caller must
/// publish fresh bytes and a fresh authoring record, keep the original finished
/// target, and rebind feature mappings to the new artifact. Coordinates and
/// transforms are not baked or rounded. Concave/multiple/nested shells refuse:
/// making each component's signed volume positive would erase cavity semantics.
pub fn prepare_inward_convex_shell_candidate(
    object: &ManufacturingObject,
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<PreparedOrientationCandidate> {
    budget.checkpoint()?;
    if object
        .geometry
        .artifact
        .path
        .extension()
        .and_then(|s| s.to_str())
        != Some("stl")
    {
        return Err(error(
            "orientation_candidate_scope",
            "Explicit single-shell operation requires STL; no 3MF components or modifier semantics are discarded.",
        ));
    }
    budget.metadata(object)?;
    let mut local = object.clone();
    local.geometry.source_to_part = IDENTITY;
    local.geometry.part_to_plate = IDENTITY;
    let mesh = load_object(&local, &[], policy, budget)?;
    if mesh.component_ids().iter().any(|&id| id != 0) {
        return Err(error(
            "orientation_candidate_scope",
            "One closed shell required; disconnected or nested shells need explicit containment-aware repair.",
        ));
    }
    let coord = |p: [f64; 3]| robust::Coord3D {
        x: p[0],
        y: p[1],
        z: p[2],
    };
    for face in mesh.triangles() {
        let [a, b, c] = face.map(|i| coord(mesh.vertices()[i]));
        let mut has_interior = false;
        for &vertex in mesh.vertices() {
            budget.charge(0, 1)?;
            // orient3d(a,b,c,p) is negative on the side toward the face normal.
            // Every other vertex on that side proves this face is inward and
            // supporting a convex shell, without an approximate volume sum.
            let side = robust::orient3d(a, b, c, coord(vertex));
            if !side.is_finite() || side > 0.0 {
                return Err(error(
                    "orientation_candidate_scope",
                    "All faces must bound the same inward convex shell; outward or nonconvex input is not reoriented.",
                ));
            }
            has_interior |= side < 0.0;
        }
        if !has_interior {
            return Err(error(
                "orientation_candidate_scope",
                "Coplanar or numerically unresolved shell has no proven interior.",
            ));
        }
    }
    // Scientific shortest-roundtrip f64 formatting needs <32 bytes per number.
    // Reserve before writing and retain the entire capacity in caller accounting.
    let cap = mesh
        .triangles()
        .len()
        .checked_mul(512)
        .and_then(|v| v.checked_add(128))
        .ok_or_else(|| error("resource_budget", "Orientation candidate output overflow."))?;
    budget.charge(cap as u64, mesh.triangles().len() as u64)?;
    let mut stl = String::new();
    stl.try_reserve_exact(cap).map_err(|_| {
        error(
            "resource_budget",
            "Orientation candidate output allocation failed.",
        )
    })?;
    stl.push_str("solid explicit_orientation_candidate\n");
    for face in mesh.triangles() {
        budget.checkpoint()?;
        stl.push_str("facet normal 0 0 0\nouter loop\n");
        for index in [face[0], face[2], face[1]] {
            let [x, y, z] = mesh.vertices()[index];
            writeln!(stl, "vertex {x:e} {y:e} {z:e}").expect("String writing is infallible");
        }
        stl.push_str("endloop\nendfacet\n");
    }
    stl.push_str("endsolid explicit_orientation_candidate\n");
    if stl.len() > cap {
        return Err(error(
            "resource_budget",
            "Orientation candidate exceeded its declared output allowance.",
        ));
    }
    let record = OrientationCandidateRecord {
        schema: "3dp/orientation-candidate/1".into(),
        implementation: super::implementation_identity(),
        source: object.clone(),
        accuracy: policy.clone(),
        output_sha256: evidence::digest_bytes(stl.as_bytes()),
        output_bytes: stl.len() as u64,
        triangle_count: mesh.triangles().len() as u64,
        per_triangle_vertex_permutation: [0, 2, 1],
        maximum_vertex_displacement_mm: 0.0,
        scope: "Explicit orientation-only candidate for one closed convex inward STL shell. Original source and finished target remain separate. Facet i maps to facet i, with vertex permutation [0,2,1]; source-frame coordinates and both transforms are unchanged. No remesh, opening repair, nested-shell inference or physical qualification.".into(),
    };
    budget.metadata(&record)?;
    budget.checkpoint()?;
    Ok(PreparedOrientationCandidate {
        stl: stl.into_bytes(),
        record,
    })
}

/// Re-derive both the output bytes and record; a rehashed assertion is no proof.
pub fn verify_orientation_candidate(
    record: &OrientationCandidateRecord,
    stl: &[u8],
    budget: &mut WorkBudget,
) -> Result<()> {
    let actual = prepare_inward_convex_shell_candidate(&record.source, &record.accuracy, budget)?;
    if actual.record != *record || actual.stl != stl {
        return Err(error(
            "orientation_candidate_changed",
            "Candidate bytes or mapping record differ from exact source-bound re-derivation.",
        ));
    }
    Ok(())
}
