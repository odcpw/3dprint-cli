//! FM07 local blend where an attached base meets the sculpture.
//!
//! The selection is one whole identity-placed object whose base top is the declared plane
//! z = `base_top_z_mm`. The join is every edge shared by a face lying on that plane (upward
//! normal) and a face rising above it. The band is every face with a corner within
//! `band_width_mm` (3D) of a join edge; it is the ONLY region that may change. It is computed
//! natively here and refused before Blender starts when it contains a protected face.
//!
//! The band then goes through the declared Blender adapter in window mode with the pinned
//! `adapter_join_fillet` script: window boundary pinned, faces outside the band re-emitted from
//! the parent byte for byte. The adapter re-verifies the stitch; the transaction re-runs all
//! eight FM04 checks on the whole result. This module adds the blend's own gates: the result
//! must change something and add material (a concave fillet fills the corner). Every changed or
//! new face is adapter-produced and recorded as `blender_adapter`, never as native construction.
use super::super::adapters::blender::{AdapterBudget, AdapterMode, BlenderCandidate, BlenderParams};
use super::super::mesh::{IDENTITY, Mesh, ModelAsset, ModelError, ModelResult};
use super::super::operations::Work;
use super::super::select::FaceSet;
use super::super::spatial::FaceRef;
use super::error;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub const BLEND_SCRIPT: &str = "adapter_join_fillet";
pub const BLEND_SCHEMA: &str = "3dp/model-join-blend/1";
/// Bytes charged per transient hash-map entry.
const HASH_ENTRY_BYTES: u64 = 96;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlendParams {
    /// Ball radius of the fillet in the concave join corner.
    pub radius_mm: f64,
    /// Faces with a corner within this distance of the join may change; nothing else may.
    pub band_width_mm: f64,
    /// The flat top of the attached base (its z_min_mm + height_mm).
    pub base_top_z_mm: f64,
    /// Longest edge the script leaves near the join; defaults to radius_mm / 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_edge_mm: Option<f64>,
    /// Upper bound on the returned window faces; defaults to 4,000,000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_window_faces: Option<u64>,
    /// Adapter budget; the profile default applies when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<AdapterBudget>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BandReport {
    pub schema: &'static str,
    pub object: usize,
    pub base_top_z_mm: f64,
    pub radius_mm: f64,
    pub band_width_mm: f64,
    pub max_edge_mm: f64,
    pub plane_faces: u64,
    pub join_edges: u64,
    pub join_length_mm: f64,
    pub band_faces: u64,
    pub band_membership_sha256: String,
    pub band_bounds_mm: [[f64; 3]; 2],
    pub rule: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct BlendReport {
    pub band: BandReport,
    pub volume_before_mm3: f64,
    pub volume_after_mm3: f64,
    pub added_volume_mm3: f64,
    /// join_length * r^2 * (1 - pi/4): the corner area of a right-angle join times its length.
    /// A first-order reference for the reader, not a gate.
    pub straight_right_angle_reference_mm3: f64,
    pub changed_faces: u64,
    pub generated_faces: u64,
    pub faces_outside_band_byte_identical: u64,
    pub backend: Value,
    pub does_not_establish: &'static str,
}

fn refuse(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    error(code, field, message, exit)
}

fn scale_tolerance(z: f64) -> f64 {
    // Representability of Boolean intersection points on the plane, not a design threshold:
    // 64 ulps of the plane height (or of 1 mm).
    64.0 * f64::EPSILON * z.abs().max(1.0)
}

fn bits(p: [f64; 3]) -> [u64; 3] {
    p.map(|v| (v + 0.0).to_bits())
}

fn point_segment(p: [f64; 3], a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let len2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1] + (p[2] - a[2]) * d[2]) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let q = [a[0] + d[0] * t, a[1] + d[1] * t, a[2] + d[2] * t];
    ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
}

fn validate(params: &BlendParams) -> ModelResult<f64> {
    let bad = |field: &str, why: &str| refuse("edit_blend_invalid", field, why, 2);
    if !(params.radius_mm.is_finite() && params.radius_mm > 0.0) {
        return Err(bad("parameters.radius_mm", "radius_mm must be positive and finite"));
    }
    if !(params.band_width_mm.is_finite() && params.band_width_mm > params.radius_mm) {
        // The fillet's contacts lie at least one radius from the crease; a band that is not
        // wider than the radius cannot contain it.
        return Err(bad(
            "parameters.band_width_mm",
            "band_width_mm must be finite and exceed radius_mm: the fillet touches the plane and the wall at least one radius from the crease",
        ));
    }
    if !params.base_top_z_mm.is_finite() {
        return Err(bad("parameters.base_top_z_mm", "base_top_z_mm must be finite"));
    }
    let edge = params.max_edge_mm.unwrap_or(params.radius_mm / 4.0);
    if !(edge.is_finite() && edge > 0.0 && edge <= params.radius_mm) {
        return Err(bad(
            "parameters.max_edge_mm",
            "max_edge_mm must be positive and at most radius_mm",
        ));
    }
    if params.max_window_faces == Some(0) {
        return Err(bad("parameters.max_window_faces", "max_window_faces must be positive"));
    }
    Ok(edge)
}

/// The selected object, which must be one whole identity-placed object.
fn whole_object(parent: &ModelAsset, selected: &FaceSet) -> ModelResult<(usize, usize)> {
    let (Some(first), Some(last)) = (selected.faces().first(), selected.faces().last()) else {
        return Err(refuse("edit_blend_invalid", "selection", "Empty selection", 2));
    };
    if first.object != last.object {
        return Err(refuse(
            "edit_blend_invalid",
            "selection",
            "A blend changes exactly one object; select the whole object that carries the base",
            2,
        ));
    }
    let object = parent
        .objects
        .get(first.object)
        .ok_or_else(|| refuse("edit_blend_invalid", "selection", "Selected object is absent", 2))?;
    let faces = parent.meshes[object.mesh].triangles.len();
    if selected.len() != faces {
        return Err(refuse(
            "edit_blend_invalid",
            "selection",
            format!(
                "Select every face of object {} ({faces}); the band is computed from the declared base top, not from a partial selection",
                first.object
            ),
            2,
        ));
    }
    if object.transform != IDENTITY {
        return Err(refuse(
            "edit_blend_invalid",
            "selection",
            "The blend requires an identity-placed object; place or transform it into its mesh first",
            2,
        ));
    }
    Ok((first.object, object.mesh))
}

/// Compute the join band natively and refuse when it reaches a protected face.
pub(super) fn band(
    parent: &ModelAsset,
    selected: &FaceSet,
    protected: &FaceSet,
    params: &BlendParams,
    work: &mut Work,
) -> ModelResult<(FaceSet, BandReport)> {
    let max_edge = validate(params)?;
    let (object, mesh_index) = whole_object(parent, selected)?;
    let mesh = &parent.meshes[mesh_index];
    let z = params.base_top_z_mm;
    let tol = scale_tolerance(z);
    let nf = mesh.triangles.len();
    let nv = mesh.positions.len();
    work.step(nf as u64)?;
    work.admit(nf as u64 + (nv as u64) * 8)?;
    // Face classes: 1 on the plane facing up, 2 rising above it, 0 otherwise.
    let mut class = vec![0u8; nf];
    let mut plane_faces = 0u64;
    for (f, row) in mesh.triangles.iter().enumerate() {
        if f % 4096 == 0 {
            work.check()?;
        }
        let p = row.map(|i| mesh.positions[i as usize]);
        let on = p.iter().all(|q| (q[2] - z).abs() <= tol);
        let nz = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[1][1] - p[0][1]) * (p[2][0] - p[0][0]);
        if on && nz > 0.0 {
            class[f] = 1;
            plane_faces += 1;
        } else if p.iter().all(|q| q[2] >= z - tol) && p.iter().any(|q| q[2] > z + tol) {
            class[f] = 2;
        }
    }
    if plane_faces == 0 {
        return Err(refuse(
            "edit_blend_no_join",
            "parameters.base_top_z_mm",
            format!("Object {object} has no upward face on the plane z = {z} mm; name the attached base top"),
            1,
        ));
    }
    // Edges by exact corner positions (STL soups share no indices): plane and wall users.
    let charge = (nf as u64).saturating_mul(3).saturating_mul(HASH_ENTRY_BYTES);
    work.admit(charge)?;
    work.step((nf as u64).saturating_mul(3))?;
    let mut edges: HashMap<([u64; 3], [u64; 3]), (u8, ([f64; 3], [f64; 3]))> = HashMap::new();
    for (f, row) in mesh.triangles.iter().enumerate() {
        if class[f] == 0 {
            continue;
        }
        if f % 4096 == 0 {
            work.check()?;
        }
        for e in 0..3 {
            let a = mesh.positions[row[e] as usize];
            let b = mesh.positions[row[(e + 1) % 3] as usize];
            let (ka, kb) = (bits(a), bits(b));
            let key = if ka < kb { (ka, kb) } else { (kb, ka) };
            edges.entry(key).or_insert((0, (a, b))).0 |= class[f];
        }
    }
    let segments: Vec<([f64; 3], [f64; 3])> = edges
        .values()
        .filter(|(mask, _)| *mask == 3)
        .map(|(_, s)| *s)
        .collect();
    drop(edges);
    work.release(charge);
    if segments.is_empty() {
        return Err(refuse(
            "edit_blend_no_join",
            "parameters.base_top_z_mm",
            format!(
                "No surface of object {object} meets its base top at z = {z} mm; a detached base or a wrong base_top_z_mm has no join to blend"
            ),
            1,
        ));
    }
    let join_length: f64 = segments
        .iter()
        .map(|(a, b)| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt())
        .sum();
    // Uniform grid of join segments, cell = band width.
    let w = params.band_width_mm;
    let cell = |p: [f64; 3]| -> [i64; 3] { p.map(|v| (v / w).floor() as i64) };
    let grid_charge = (segments.len() as u64).saturating_mul(4 * HASH_ENTRY_BYTES);
    work.admit(grid_charge)?;
    let mut grid: HashMap<[i64; 3], Vec<u32>> = HashMap::new();
    for (i, (a, b)) in segments.iter().enumerate() {
        work.step(1)?;
        let (ca, cb) = (cell(*a), cell(*b));
        for x in ca[0].min(cb[0])..=ca[0].max(cb[0]) {
            for y in ca[1].min(cb[1])..=ca[1].max(cb[1]) {
                for zc in ca[2].min(cb[2])..=ca[2].max(cb[2]) {
                    grid.entry([x, y, zc]).or_default().push(i as u32);
                }
            }
        }
    }
    // Per-vertex nearness; shared positions of a soup are evaluated per index (cheap enough).
    let mut near = vec![0u8; nv]; // 0 unknown, 1 far, 2 near
    let mut in_band = Vec::new();
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for (f, row) in mesh.triangles.iter().enumerate() {
        if f % 4096 == 0 {
            work.check()?;
        }
        let mut hit = false;
        for &v in row {
            let v = v as usize;
            if near[v] == 0 {
                let p = mesh.positions[v];
                let c = cell(p);
                let mut found = false;
                'search: for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            if let Some(list) = grid.get(&[c[0] + dx, c[1] + dy, c[2] + dz]) {
                                work.step(list.len() as u64)?;
                                for &s in list {
                                    let (a, b) = segments[s as usize];
                                    if point_segment(p, a, b) <= w {
                                        found = true;
                                        break 'search;
                                    }
                                }
                            }
                        }
                    }
                }
                near[v] = if found { 2 } else { 1 };
            }
            hit |= near[v] == 2;
        }
        if hit {
            in_band.push(FaceRef {
                object,
                mesh: mesh_index,
                face: f,
            });
            for &v in row {
                let p = mesh.positions[v as usize];
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
    }
    drop(grid);
    work.release(grid_charge);
    work.release(nf as u64 + (nv as u64) * 8);
    // Protected faces in the band refuse here, before any file is written or Blender starts.
    let protected_hits: Vec<usize> = in_band
        .iter()
        .filter(|f| protected.contains(**f))
        .map(|f| f.face)
        .collect();
    if let Some(&first) = protected_hits.first() {
        let mut nearest = f64::INFINITY;
        for &f in &protected_hits {
            for &v in &mesh.triangles[f] {
                let p = mesh.positions[v as usize];
                for (a, b) in &segments {
                    nearest = nearest.min(point_segment(p, *a, *b));
                }
            }
            if nearest == 0.0 {
                break;
            }
        }
        return Err(refuse(
            "edit_blend_band_protected",
            "parameters.band_width_mm",
            format!(
                "The {w} mm join band contains {} protected faces (first: face {first} of object {object}); the nearest protected corner is {nearest:.4} mm from the join. Blender was not started. Use a band narrower than {nearest:.4} mm or leave the join region unprotected.",
                protected_hits.len()
            ),
            2,
        ));
    }
    let band_faces = in_band.len() as u64;
    let set = FaceSet::from_sorted_unique(parent, in_band)?;
    let report = BandReport {
        schema: BLEND_SCHEMA,
        object,
        base_top_z_mm: z,
        radius_mm: params.radius_mm,
        band_width_mm: w,
        max_edge_mm: max_edge,
        plane_faces,
        join_edges: segments.len() as u64,
        join_length_mm: join_length,
        band_faces,
        band_membership_sha256: set.membership_sha256(),
        band_bounds_mm: [lo, hi],
        rule: "A join edge is shared by an upward face on z = base_top_z_mm and a face rising above it; the band is every face with a corner within band_width_mm (3D) of a join edge",
    };
    Ok((set, report))
}

/// The adapter request for the pinned fillet script over the computed band.
pub(super) fn adapter_params(params: &BlendParams, band: &BandReport) -> BlenderParams {
    let mut args = Map::new();
    args.insert("radius_mm".into(), json!(params.radius_mm));
    args.insert("plane_z_mm".into(), json!(params.base_top_z_mm));
    args.insert("band_width_mm".into(), json!(params.band_width_mm));
    args.insert("max_edge_mm".into(), json!(band.max_edge_mm));
    args.insert(
        "max_faces".into(),
        json!(params.max_window_faces.unwrap_or(4_000_000)),
    );
    BlenderParams {
        script: BLEND_SCRIPT.into(),
        mode: AdapterMode::Window,
        args,
        budget: params.budget.clone(),
        halo_rings: 0,
        snap_tolerance_mm: None,
        thickness: None,
        patch: None,
        attachments: Vec::new(),
    }
}

/// Signed volume of one mesh (centred, compensated), in mm^3.
pub(super) fn mesh_volume(mesh: &Mesh, work: &mut Work) -> ModelResult<f64> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in &mesh.positions {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let c: [f64; 3] = std::array::from_fn(|k| 0.5 * (lo[k] + hi[k]));
    let (mut sum, mut comp) = (0.0_f64, 0.0_f64);
    for (f, row) in mesh.triangles.iter().enumerate() {
        if f % 4096 == 0 {
            work.step(4096)?;
        }
        let [a, b, d] = row.map(|i| {
            let p = mesh.positions[i as usize];
            [p[0] - c[0], p[1] - c[1], p[2] - c[2]]
        });
        let term = a[0] * (b[1] * d[2] - b[2] * d[1]) - a[1] * (b[0] * d[2] - b[2] * d[0])
            + a[2] * (b[0] * d[1] - b[1] * d[0]);
        let next = sum + term;
        comp += if sum.abs() >= term.abs() {
            (sum - next) + term
        } else {
            (term - next) + sum
        };
        sum = next;
    }
    Ok((sum + comp) / 6.0)
}

/// Blend-specific gates on the installed adapter candidate.
pub(super) fn verify(
    parent: &ModelAsset,
    candidate: &BlenderCandidate,
    band: BandReport,
    work: &mut Work,
) -> ModelResult<BlendReport> {
    let object = band.object;
    let before = mesh_volume(&parent.meshes[parent.objects[object].mesh], work)?;
    let after_mesh = candidate.asset.objects[object].mesh;
    let after = mesh_volume(&candidate.asset.meshes[after_mesh], work)?;
    let added = after - before;
    let mapping = &candidate.report.mapping;
    if mapping.changed_faces + mapping.generated_faces == 0 || mapping.moved_vertices + mapping.appended_vertices == 0 {
        return Err(refuse(
            "edit_blend_no_change",
            "parameters",
            "The fillet script changed nothing in the band",
            1,
        ));
    }
    if !(added.is_finite() && added > 0.0) {
        return Err(refuse(
            "edit_blend_no_material_added",
            "parameters",
            format!(
                "A concave fillet adds material; the volume changed by {added} mm^3 ({before} -> {after})"
            ),
            1,
        ));
    }
    let reference =
        band.join_length_mm * band.radius_mm.powi(2) * (1.0 - std::f64::consts::FRAC_PI_4);
    Ok(BlendReport {
        volume_before_mm3: before,
        volume_after_mm3: after,
        added_volume_mm3: added,
        straight_right_angle_reference_mm3: reference,
        changed_faces: mapping.changed_faces,
        generated_faces: mapping.generated_faces,
        faces_outside_band_byte_identical: mapping.unchanged_outside_faces,
        backend: json!({"kind":"blender_adapter","native":false,"script":BLEND_SCRIPT}),
        does_not_establish: "A blended join is geometry only: it is not a strength, adhesion or printability claim, and adapter-produced faces are not native construction.",
        band,
    })
}

pub fn contract() -> Value {
    json!({
        "schema":BLEND_SCHEMA,
        "parameters":["radius_mm","band_width_mm","base_top_z_mm","max_edge_mm","max_window_faces","budget"],
        "selection":"Every face of one identity-placed object carrying an attached base whose flat top is z = base_top_z_mm",
        "band":"Faces with a corner within band_width_mm (3D) of the join (edges shared by an upward face on the plane and a face rising above it). band_width_mm must exceed radius_mm. A protected face in the band refuses with edit_blend_band_protected (exit 2) before Blender starts.",
        "backend":{"kind":"blender_adapter","native":false,"script":BLEND_SCRIPT,"mode":"window"},
        "construction":"Rolling-ball closing of the concave join by radius_mm: a ball resting on the base top is moved off the wall until it touches it; band vertices in the corner wedge move onto the ball. Interior band edges near the join are refined to max_edge_mm (default radius_mm/4); window boundary edges are never split.",
        "verification":"Adapter stitch (pinned boundary exact, faces outside the band byte-identical), then all eight FM04 world checks with all_objects intersections, then: something changed and the enclosed volume increased.",
        "does_not_establish":"Not a strength claim; adapter faces are not native construction."
    })
}
