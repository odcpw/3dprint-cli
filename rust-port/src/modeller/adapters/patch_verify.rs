//! Native gates for an adapter result that replaced selected faces with a new patch.
//!
//! The script's own measurements are reported but never trusted. Here, on the stitched mesh:
//! - windows are the connected components of the selected parent faces (exact corner position);
//! - every generated face must belong to a patch component that touches its window's seam,
//!   otherwise the patch is disconnected and refused;
//! - every generated edge that is not an edge of a removed parent face must be no longer than
//!   the declared maximum (no silent coarsening);
//! - the two-sided distance between the patch and the removed original faces (patch vertices
//!   and centroids to the removed faces, removed vertices and centroids to the patch) must stay
//!   within the declared maximum deviation.
use super::super::cut_candidate::LocalOutput;
use super::super::mesh::{Mesh, ModelResult};
use super::super::operations::{FaceOrigin, Work};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchRequirement {
    /// Longest permitted new patch edge, millimetres.
    pub max_edge_length_mm: f64,
    /// Largest permitted two-sided distance between the patch and the removed faces.
    pub max_deviation_mm: f64,
    /// Window boundary edges that no face outside the window uses (open cracks inside the
    /// window) may be closed by the patch. Seam edges shared with outside faces must remain.
    #[serde(default)]
    pub close_open_edges: bool,
}

impl PatchRequirement {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(self.max_edge_length_mm.is_finite() && self.max_edge_length_mm > 0.0) {
            return Err("patch.max_edge_length_mm must be finite and positive");
        }
        if !(self.max_deviation_mm.is_finite() && self.max_deviation_mm > 0.0) {
            return Err("patch.max_deviation_mm must be finite and positive");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct EdgeStats {
    pub count: u64,
    pub min_mm: Option<f64>,
    pub median_mm: Option<f64>,
    pub max_mm: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct WindowPatch {
    pub window: usize,
    pub faces_removed: u64,
    pub faces_added: u64,
    /// Area of the removed faces and of the patch, square millimetres.
    pub removed_area_mm2: f64,
    pub patch_area_mm2: f64,
    pub centroid_mm: [f64; 3],
    pub bbox_mm: [[f64; 3]; 2],
    pub new_edges: EdgeStats,
    /// Generated edges that reuse an edge of a removed parent face (seam), exempt from the
    /// edge-length gate.
    pub reused_original_edges: u64,
    pub deviation_patch_to_removed_mm: f64,
    pub deviation_removed_to_patch_mm: f64,
    /// True when some point found no triangle within the search radius; the reported
    /// deviation is then a lower bound and the gate has already refused.
    pub deviation_beyond_search: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PatchReport {
    pub requirement: PatchRequirement,
    pub windows: Vec<WindowPatch>,
    pub faces_removed: u64,
    pub faces_added: u64,
    pub max_new_edge_mm: f64,
    pub max_deviation_mm: f64,
    pub method: &'static str,
}

/// A refusal of a patch: code and message, mapped to exit 1 by the caller.
pub struct PatchRefusal {
    pub code: &'static str,
    pub message: String,
    /// The full per-window measurements when every window was measured.
    pub report: Option<PatchReport>,
}

type Bits = [u64; 3];
fn bits(p: [f64; 3]) -> Bits {
    p.map(|v| (v + 0.0).to_bits())
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn length(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}
fn centroid(t: &[[f64; 3]; 3]) -> [f64; 3] {
    [0, 1, 2].map(|k| (t[0][k] + t[1][k] + t[2][k]) / 3.0)
}
fn area(t: &[[f64; 3]; 3]) -> f64 {
    0.5 * length(cross(sub(t[1], t[0]), sub(t[2], t[0])))
}

/// Closest distance from `p` to triangle `t` (Ericson, Real-Time Collision Detection 5.1.5).
pub fn point_triangle_distance(p: [f64; 3], t: &[[f64; 3]; 3]) -> f64 {
    let [a, b, c] = *t;
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return length(ap);
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return length(bp);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return length(sub(p, [a[0] + v * ab[0], a[1] + v * ab[1], a[2] + v * ab[2]]));
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return length(cp);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return length(sub(p, [a[0] + w * ac[0], a[1] + w * ac[1], a[2] + w * ac[2]]));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        let bc = sub(c, b);
        return length(sub(p, [b[0] + w * bc[0], b[1] + w * bc[1], b[2] + w * bc[2]]));
    }
    let denom = va + vb + vc;
    if denom == 0.0 || !denom.is_finite() {
        // Zero-area triangle: nearest of its three edges.
        let seg = |u: [f64; 3], v: [f64; 3]| {
            let d = sub(v, u);
            let l2 = dot(d, d);
            let s = if l2 > 0.0 { (dot(sub(p, u), d) / l2).clamp(0.0, 1.0) } else { 0.0 };
            length(sub(p, [u[0] + s * d[0], u[1] + s * d[1], u[2] + s * d[2]]))
        };
        return seg(a, b).min(seg(b, c)).min(seg(c, a));
    }
    let v = vb / denom;
    let w = vc / denom;
    let q = [0, 1, 2].map(|k| a[k] + ab[k] * v + ac[k] * w);
    length(sub(p, q))
}

/// Uniform grid of triangles for bounded nearest-distance queries within one search radius.
struct Grid<'a> {
    cell: f64,
    triangles: &'a [[[f64; 3]; 3]],
    cells: HashMap<[i64; 3], Vec<u32>>,
}

impl<'a> Grid<'a> {
    fn build(triangles: &'a [[[f64; 3]; 3]], cell: f64, work: &mut Work) -> ModelResult<Self> {
        let mut cells: HashMap<[i64; 3], Vec<u32>> = HashMap::new();
        for (i, t) in triangles.iter().enumerate() {
            let lo = [0, 1, 2].map(|k| (t[0][k].min(t[1][k]).min(t[2][k]) / cell).floor() as i64);
            let hi = [0, 1, 2].map(|k| (t[0][k].max(t[1][k]).max(t[2][k]) / cell).floor() as i64);
            let span = (hi[0] - lo[0] + 1) * (hi[1] - lo[1] + 1) * (hi[2] - lo[2] + 1);
            work.step(span.max(1) as u64)?;
            for x in lo[0]..=hi[0] {
                for y in lo[1]..=hi[1] {
                    for z in lo[2]..=hi[2] {
                        cells.entry([x, y, z]).or_default().push(i as u32);
                    }
                }
            }
        }
        Ok(Self {
            cell,
            triangles,
            cells,
        })
    }

    /// Nearest distance when some triangle lies within one cell of `p`, else `None`.
    fn nearest(&self, p: [f64; 3], work: &mut Work) -> ModelResult<Option<f64>> {
        let c = [0, 1, 2].map(|k| (p[k] / self.cell).floor() as i64);
        let mut best: Option<f64> = None;
        let mut seen = 0u64;
        for x in c[0] - 1..=c[0] + 1 {
            for y in c[1] - 1..=c[1] + 1 {
                for z in c[2] - 1..=c[2] + 1 {
                    if let Some(list) = self.cells.get(&[x, y, z]) {
                        seen += list.len() as u64;
                        for &i in list {
                            let d = point_triangle_distance(p, &self.triangles[i as usize]);
                            best = Some(best.map_or(d, |b: f64| b.min(d)));
                        }
                    }
                }
            }
        }
        work.step(seen.max(1))?;
        // Only distances within the guaranteed search radius are exact nearest values.
        Ok(best.filter(|&d| d <= self.cell))
    }
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        parent[x as usize] = parent[parent[x as usize] as usize];
        x = parent[x as usize];
    }
    x
}
fn union(parent: &mut [u32], a: u32, b: u32) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        parent[ra.max(rb) as usize] = ra.min(rb);
    }
}

fn stats(mut values: Vec<f64>) -> EdgeStats {
    values.sort_by(f64::total_cmp);
    EdgeStats {
        count: values.len() as u64,
        min_mm: values.first().copied(),
        median_mm: values.get(values.len() / 2).copied(),
        max_mm: values.last().copied(),
    }
}

/// Verify the patch of one stitched window-mode result. `in_window` is per parent face:
/// 0 outside, 1 selected, 2 halo. `scale` is the object's uniform scale to millimetres.
pub(crate) fn verify(
    parent: &Mesh,
    in_window: &[u8],
    output: &LocalOutput,
    requirement: &PatchRequirement,
    scale: f64,
    work: &mut Work,
) -> ModelResult<Result<PatchReport, PatchRefusal>> {
    // Measured in world millimetres: mesh-local positions times the object's uniform scale
    // (the rotation and translation of a similarity change no distance).
    let nf = parent.triangles.len();
    let tri = |m: &Mesh, f: usize| m.triangles[f].map(|v| m.positions[v as usize].map(|c| c * scale));
    // Selected parent faces that did not survive unchanged.
    let mut kept = vec![false; nf];
    for origin in &output.faces {
        if let FaceOrigin::Unchanged { parent } = origin {
            kept[*parent as usize] = true;
        }
    }
    let removed: Vec<u32> = (0..nf as u32)
        .filter(|&f| in_window[f as usize] == 1 && !kept[f as usize])
        .collect();
    work.step((nf as u64).saturating_add(removed.len() as u64 * 3))?;
    // Windows: components of the removed faces by exact corner position.
    let mut uf: Vec<u32> = (0..removed.len() as u32).collect();
    let mut first_at: HashMap<Bits, u32> = HashMap::new();
    for (i, &f) in removed.iter().enumerate() {
        for p in tri(parent, f as usize) {
            match first_at.get(&bits(p)) {
                Some(&j) => union(&mut uf, i as u32, j),
                None => {
                    first_at.insert(bits(p), i as u32);
                }
            }
        }
    }
    let mut window_of_root: HashMap<u32, usize> = HashMap::new();
    let mut window_of: Vec<usize> = Vec::with_capacity(removed.len());
    for i in 0..removed.len() as u32 {
        let r = find(&mut uf, i);
        let next = window_of_root.len();
        window_of.push(*window_of_root.entry(r).or_insert(next));
    }
    let windows = window_of_root.len();
    // Position -> window, and the removed faces' undirected edges (seams and old interior).
    let mut position_window: HashMap<Bits, usize> = HashMap::new();
    let mut original_edges: HashSet<(Bits, Bits)> = HashSet::new();
    let mut removed_tris: Vec<Vec<[[f64; 3]; 3]>> = vec![Vec::new(); windows];
    for (i, &f) in removed.iter().enumerate() {
        let t = tri(parent, f as usize);
        for k in 0..3 {
            position_window.insert(bits(t[k]), window_of[i]);
            let (a, b) = (bits(t[k]), bits(t[(k + 1) % 3]));
            original_edges.insert((a.min(b), a.max(b)));
        }
        removed_tris[window_of[i]].push(t);
    }
    // Generated faces, grouped by shared output vertex, each group assigned to the window
    // whose removed faces it touches.
    let mesh = &output.mesh;
    let generated: Vec<usize> = output
        .faces
        .iter()
        .enumerate()
        .filter(|(_, o)| matches!(o, FaceOrigin::Generated { .. }))
        .map(|(i, _)| i)
        .collect();
    work.step(generated.len() as u64 * 6)?;
    let mut guf: Vec<u32> = (0..generated.len() as u32).collect();
    let mut first_vertex: HashMap<u32, u32> = HashMap::new();
    for (i, &f) in generated.iter().enumerate() {
        for &v in &mesh.triangles[f] {
            match first_vertex.get(&v) {
                Some(&j) => union(&mut guf, i as u32, j),
                None => {
                    first_vertex.insert(v, i as u32);
                }
            }
        }
    }
    let mut group_window: HashMap<u32, usize> = HashMap::new();
    for (i, &f) in generated.iter().enumerate() {
        let root = find(&mut guf, i as u32);
        for &v in &mesh.triangles[f] {
            if let Some(&w) = position_window.get(&bits(mesh.positions[v as usize].map(|c| c * scale))) {
                group_window.entry(root).or_insert(w);
            }
        }
    }
    let mut patch_tris: Vec<Vec<[[f64; 3]; 3]>> = vec![Vec::new(); windows];
    let mut new_edges: Vec<Vec<f64>> = vec![Vec::new(); windows];
    let mut reused: Vec<u64> = vec![0; windows];
    let mut added: Vec<u64> = vec![0; windows];
    let mut counted_edges: HashSet<(Bits, Bits)> = HashSet::new();
    for (i, &f) in generated.iter().enumerate() {
        let root = find(&mut guf, i as u32);
        let Some(&w) = group_window.get(&root) else {
            let t = tri(mesh, f);
            return Ok(Err(PatchRefusal {
                code: "blender_adapter_patch_disconnected",
                message: format!(
                    "Generated face {f} at {:?} belongs to a patch component that touches no removed window seam; a disconnected patch is refused",
                    centroid(&t)
                ),
                report: None,
            }));
        };
        let t = tri(mesh, f);
        added[w] += 1;
        patch_tris[w].push(t);
        for k in 0..3 {
            let (a, b) = (bits(t[k]), bits(t[(k + 1) % 3]));
            let key = (a.min(b), a.max(b));
            if !counted_edges.insert(key) {
                continue;
            }
            if original_edges.contains(&key) {
                reused[w] += 1;
            } else {
                new_edges[w].push(length(sub(t[(k + 1) % 3], t[k])));
            }
        }
    }
    // Every window must have received a patch: deleting faces without replacing them is not
    // a patch (a whole closed component is removed by remove_components, not here).
    if let Some(w) = (0..windows).find(|&w| added[w] == 0) {
        let c = centroid(&removed_tris[w][0]);
        return Ok(Err(PatchRefusal {
            code: "blender_adapter_patch_missing",
            message: format!("Window {w} near {c:?} lost its faces and received no patch"),
            report: None,
        }));
    }
    let mut report = PatchReport {
        requirement: requirement.clone(),
        windows: Vec::with_capacity(windows),
        faces_removed: removed.len() as u64,
        faces_added: generated.len() as u64,
        max_new_edge_mm: 0.0,
        max_deviation_mm: 0.0,
        method: "native exact-position windows; exact point-triangle distances from every vertex and centroid of one side to the other side's triangles within a search radius of at least twice max_deviation_mm",
    };
    for w in 0..windows {
        let edges = stats(std::mem::take(&mut new_edges[w]));
        let longest = edges.max_mm.unwrap_or(0.0);
        let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        let mut weighted = [0.0; 3];
        let mut removed_area = 0.0;
        for t in &removed_tris[w] {
            let a = area(t);
            removed_area += a;
            let c = centroid(t);
            for k in 0..3 {
                weighted[k] += c[k];
                for p in t {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
        let n = removed_tris[w].len() as f64;
        let patch_area: f64 = patch_tris[w].iter().map(area).sum();
        // Search radius (= grid cell): twice the bound, widened to the largest triangle extent
        // so a triangle spans at most two cells per axis. Distances up to the radius are exact.
        let extent = removed_tris[w]
            .iter()
            .chain(patch_tris[w].iter())
            .map(|t| {
                (0..3)
                    .map(|k| t[0][k].max(t[1][k]).max(t[2][k]) - t[0][k].min(t[1][k]).min(t[2][k]))
                    .fold(0.0f64, f64::max)
            })
            .fold(0.0f64, f64::max);
        let radius = (2.0 * requirement.max_deviation_mm).max(extent).max(1e-9);
        let removed_grid = Grid::build(&removed_tris[w], radius, work)?;
        let patch_grid = Grid::build(&patch_tris[w], radius, work)?;
        let mut beyond = false;
        let mut to_removed: f64 = 0.0;
        for t in &patch_tris[w] {
            for p in t.iter().copied().chain(std::iter::once(centroid(t))) {
                match removed_grid.nearest(p, work)? {
                    Some(d) => to_removed = to_removed.max(d),
                    None => {
                        beyond = true;
                        to_removed = to_removed.max(radius);
                    }
                }
            }
        }
        let mut to_patch: f64 = 0.0;
        for t in &removed_tris[w] {
            for p in t.iter().copied().chain(std::iter::once(centroid(t))) {
                match patch_grid.nearest(p, work)? {
                    Some(d) => to_patch = to_patch.max(d),
                    None => {
                        beyond = true;
                        to_patch = to_patch.max(radius);
                    }
                }
            }
        }
        report.max_new_edge_mm = report.max_new_edge_mm.max(longest);
        report.max_deviation_mm = report.max_deviation_mm.max(to_removed).max(to_patch);
        report.windows.push(WindowPatch {
            window: w,
            faces_removed: removed_tris[w].len() as u64,
            faces_added: added[w],
            removed_area_mm2: removed_area,
            patch_area_mm2: patch_area,
            centroid_mm: weighted.map(|v| v / n),
            bbox_mm: [lo, hi],
            new_edges: edges,
            reused_original_edges: reused[w],
            deviation_patch_to_removed_mm: to_removed,
            deviation_removed_to_patch_mm: to_patch,
            deviation_beyond_search: beyond,
        });
    }
    // Judge every window, so a refusal names all of them, not only the first.
    let coarse: Vec<&WindowPatch> = report
        .windows
        .iter()
        .filter(|w| w.new_edges.max_mm.unwrap_or(0.0) > requirement.max_edge_length_mm)
        .collect();
    let deviating: Vec<&WindowPatch> = report
        .windows
        .iter()
        .filter(|w| {
            w.deviation_beyond_search
                || w.deviation_patch_to_removed_mm > requirement.max_deviation_mm
                || w.deviation_removed_to_patch_mm > requirement.max_deviation_mm
        })
        .collect();
    let describe = |list: &[&WindowPatch]| {
        list.iter()
            .take(6)
            .map(|w| {
                format!(
                    "window {} near {:?}: longest new edge {:.4} mm, deviation {:.4}/{:.4} mm{}",
                    w.window,
                    w.centroid_mm.map(|v| (v * 1e3).round() / 1e3),
                    w.new_edges.max_mm.unwrap_or(0.0),
                    w.deviation_patch_to_removed_mm,
                    w.deviation_removed_to_patch_mm,
                    if w.deviation_beyond_search { " or more" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    if !coarse.is_empty() {
        let message = format!(
            "{} of {} windows have a new patch edge longer than the declared max_edge_length_mm {} ({} also exceed max_deviation_mm {}): {}",
            coarse.len(),
            report.windows.len(),
            requirement.max_edge_length_mm,
            deviating.len(),
            requirement.max_deviation_mm,
            describe(&coarse)
        );
        return Ok(Err(PatchRefusal {
            code: "blender_adapter_patch_too_coarse",
            message,
            report: Some(report),
        }));
    }
    if !deviating.is_empty() {
        let message = format!(
            "{} of {} windows deviate from the removed faces by more than the declared max_deviation_mm {}: {}",
            deviating.len(),
            report.windows.len(),
            requirement.max_deviation_mm,
            describe(&deviating)
        );
        return Ok(Err(PatchRefusal {
            code: "blender_adapter_patch_deviation",
            message,
            report: Some(report),
        }));
    }
    Ok(Ok(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_triangle_distance_covers_face_edge_and_vertex_regions() {
        let t = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]];
        assert!((point_triangle_distance([0.5, 0.5, 3.0], &t) - 3.0).abs() < 1e-12);
        assert!((point_triangle_distance([1.0, -1.0, 0.0], &t) - 1.0).abs() < 1e-12);
        assert!((point_triangle_distance([-3.0, -4.0, 0.0], &t) - 5.0).abs() < 1e-12);
        let h = (2.0f64).sqrt();
        assert!((point_triangle_distance([2.0, 2.0, 0.0], &t) - h).abs() < 1e-12);
        // Degenerate (collinear) triangle falls back to its edges.
        let flat = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]];
        assert!((point_triangle_distance([1.0, 1.0, 0.0], &flat) - 1.0).abs() < 1e-12);
    }

    use super::super::super::operations::{EditLimits, GeneratedRole};

    /// A 2x1 strip of unit squares in z=0; the selected (removed) face is the first triangle.
    fn parent() -> Mesh {
        Mesh {
            id: "m".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0], [2.0, 0.0, 0.0], [2.0, 1.0, 0.0]],
            triangles: vec![[0, 1, 2], [0, 2, 3], [1, 4, 5], [1, 5, 2]],
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; 4],
        }
    }
    fn generated() -> FaceOrigin {
        FaceOrigin::Generated { role: GeneratedRole::Adapter, loop_index: 0 }
    }
    fn requirement() -> PatchRequirement {
        PatchRequirement { max_edge_length_mm: 2.0, max_deviation_mm: 0.1, close_open_edges: false }
    }

    #[test]
    fn a_patch_in_place_passes_and_a_disconnected_or_missing_patch_refuses() {
        let parent = parent();
        let in_window = [1u8, 0, 0, 0];
        let mut work = Work::new(&EditLimits::default()).unwrap();
        // Faces 1..3 kept; the removed face replaced by a centre-split fan on the same plane.
        let mut mesh = parent.clone();
        mesh.positions.push([2.0 / 3.0, 1.0 / 3.0, 0.0]);
        mesh.triangles = vec![[0, 2, 3], [1, 4, 5], [1, 5, 2], [0, 1, 6], [1, 2, 6], [2, 0, 6]];
        let faces = vec![
            FaceOrigin::Unchanged { parent: 1 },
            FaceOrigin::Unchanged { parent: 2 },
            FaceOrigin::Unchanged { parent: 3 },
            generated(),
            generated(),
            generated(),
        ];
        let good = LocalOutput { mesh: mesh.clone(), faces: faces.clone(), split_corners: Vec::new() };
        let report = verify(&parent, &in_window, &good, &requirement(), 1.0, &mut work).unwrap().ok().unwrap();
        assert_eq!((report.faces_removed, report.faces_added), (1, 3));
        assert!(report.max_deviation_mm < 1e-12);
        // A generated face floating away from every removed face is disconnected.
        let mut floating = mesh.clone();
        let base = floating.positions.len() as u32;
        floating.positions.extend([[5.0, 5.0, 0.0], [6.0, 5.0, 0.0], [5.0, 6.0, 0.0]]);
        floating.triangles.push([base, base + 1, base + 2]);
        let mut floating_faces = faces.clone();
        floating_faces.push(generated());
        let bad = LocalOutput { mesh: floating, faces: floating_faces, split_corners: Vec::new() };
        let refusal = verify(&parent, &in_window, &bad, &requirement(), 1.0, &mut work).unwrap().err().unwrap();
        assert_eq!(refusal.code, "blender_adapter_patch_disconnected");
        // Removed but never replaced.
        let mut hole = parent.clone();
        hole.triangles = vec![[0, 2, 3], [1, 4, 5], [1, 5, 2]];
        let empty = LocalOutput { mesh: hole, faces: faces[..3].to_vec(), split_corners: Vec::new() };
        let refusal = verify(&parent, &in_window, &empty, &requirement(), 1.0, &mut work).unwrap().err().unwrap();
        assert_eq!(refusal.code, "blender_adapter_patch_missing");
        // A lifted patch beyond the deviation bound, and a coarse one beyond the edge bound.
        let mut lifted = mesh.clone();
        lifted.positions[6][2] = 0.5;
        let up = LocalOutput { mesh: lifted, faces: faces.clone(), split_corners: Vec::new() };
        let refusal = verify(&parent, &in_window, &up, &requirement(), 1.0, &mut work).unwrap().err().unwrap();
        assert_eq!(refusal.code, "blender_adapter_patch_deviation");
        let strict = PatchRequirement { max_edge_length_mm: 0.5, ..requirement() };
        let refusal = verify(&parent, &in_window, &good, &strict, 1.0, &mut work).unwrap().err().unwrap();
        assert_eq!(refusal.code, "blender_adapter_patch_too_coarse");
    }
}
