//! Explicit Exact constructive Boolean over one borrowed, already-realized source mesh.
//! The caller checks world placement, attachment, protected features, topology and publication.
use super::construct_primitive::{
    PrimitiveFaceRole, PrimitiveParams, construct_primitive, primitive_face_count,
};
use super::cut::{FaceOrigin, GeneratedRole, SplitCornerTrace};
use super::{Work, budget, edit_error, invalid};
use crate::modeller::mesh::{Mesh, ModelResult};
use manifold_rust::manifold::Manifold;
use manifold_rust::types::{BooleanEngine, Error, MeshGL64, OpType};
use serde::{Deserialize, Serialize};
use std::mem::size_of;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstructOp {
    Union,
    Difference,
    Intersection,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KernelLimits {
    pub max_input_faces: usize,
    pub max_output_faces: usize,
    /// Peak admitted adapter buffers and primitive result, excluding backend-owned memory.
    pub max_bytes: u64,
    /// Adapter checkpoints; a companion process must also bound a running Boolean.
    pub max_elapsed_ms: u64,
}
impl Default for KernelLimits {
    fn default() -> Self {
        Self {
            max_input_faces: 2_000_000,
            max_output_faces: 4_000_000,
            max_bytes: 768 * 1024 * 1024,
            max_elapsed_ms: 30_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedFaceSource {
    pub output_face: u32,
    pub primitive_face: u32,
    pub role: GeneratedRole,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConstructReport {
    pub backend: String,
    pub engine: String,
    pub op: ConstructOp,
    pub source_original_id: u32,
    pub primitive_original_id: u32,
    pub source_input_faces: u64,
    pub primitive_input_faces: u64,
    pub output_faces: u64,
    pub source_unchanged_faces: u64,
    /// Distinct parent faces with one or more split output fragments.
    pub source_split_faces: u64,
    pub source_removed_faces: u64,
    pub generated_cap_faces: u64,
    pub generated_wall_faces: u64,
    pub generated_bottom_faces: u64,
    pub generated_primitive_face_ids: Vec<u32>,
    pub backend_volume_mm3: f64,
    pub output_signed_volume_mm3: f64,
    pub work_steps: u64,
    pub peak_admitted_bytes: u64,
    pub backend_memory_scope: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConstructOutput {
    pub mesh: Mesh,
    pub faces: Vec<FaceOrigin>,
    pub split_corners: Vec<SplitCornerTrace>,
    /// Exact output-face -> generated primitive input-face attribution.
    pub generated_face_sources: Vec<GeneratedFaceSource>,
    pub report: ConstructReport,
}

/// Build one constructive candidate. Both imported operands are checked for
/// `NoError` and nonemptiness BEFORE the single explicit Exact Boolean call.
/// `Work` covers our allocations and cooperative checkpoints, not allocations
/// inside manifold-rust; the companion process enforces total RSS/deadline.
pub fn construct_mesh(
    source: &Mesh,
    primitive: &PrimitiveParams,
    material_count: usize,
    op: ConstructOp,
    limits: &KernelLimits,
    work: &mut Work,
) -> ModelResult<ConstructOutput> {
    let before = work.resident_bytes();
    let result = construct_inner(source, primitive, material_count, op, limits, work);
    if result.is_err() {
        work.release(work.resident_bytes().saturating_sub(before));
    }
    result
}

fn refuse(
    code: &str,
    field: &str,
    message: impl Into<String>,
) -> crate::modeller::mesh::ModelError {
    edit_error(code, field, message, 1)
}
fn checked_bytes<T>(count: usize) -> ModelResult<u64> {
    (count as u64)
        .checked_mul(size_of::<T>() as u64)
        .ok_or_else(|| budget("max_bytes"))
}

fn primitive_allocation_upper_bound(params: &PrimitiveParams, faces: usize) -> ModelResult<u64> {
    // For a closed triangulated genus-zero surface V = F/2 + 2; an annular
    // revolution has V = F/2. The sphere bound covers both without assuming
    // that every meridian has an axis edge.
    let vertices = faces
        .checked_div(2)
        .and_then(|v| v.checked_add(2))
        .ok_or_else(|| budget("max_bytes"))?;
    let face_headroom = u64::try_from(faces)
        .ok()
        .and_then(|n| n.checked_mul(32))
        .ok_or_else(|| budget("max_bytes"))?;
    let mut bytes = checked_bytes::<[f64; 3]>(vertices)?
        .checked_add(checked_bytes::<[u32; 3]>(faces)?)
        // Retain the existing face-array and construction headroom for all
        // pre-existing shapes; do not narrow their admission here.
        .and_then(|v| v.checked_add(face_headroom))
        .and_then(|v| v.checked_add(256))
        .ok_or_else(|| budget("max_bytes"))?;
    if let super::construct_primitive::PrimitiveShape::PolygonPrism { outline_uv, holes, .. } =
        &params.shape
        && !holes.is_empty()
    {
        // Mapped outline and hole loops, plus one verified cap row set at a time.
        let loops: usize = outline_uv.len()
            + holes
                .iter()
                .map(|h| match &h.shape {
                    super::construct_holes::HoleShape::Circle { segments, .. } => *segments as usize,
                    super::construct_holes::HoleShape::Polygon { outline_xy_mm } => outline_xy_mm.len(),
                })
                .sum::<usize>();
        let scratch = checked_bytes::<[f64; 2]>(loops)?
            .checked_add(checked_bytes::<[u32; 3]>(loops.saturating_mul(3))?)
            .ok_or_else(|| budget("max_bytes"))?;
        bytes = bytes
            .checked_add(scratch)
            .ok_or_else(|| budget("max_bytes"))?;
    }
    if let super::construct_primitive::PrimitiveShape::EllipticRevolve { profile_rz, .. } =
        &params.shape
    {
        // The generator holds normalized coordinates, one start offset, and
        // a mapped cardinal meridian while its positions are resident.
        let mapped_bytes = checked_bytes::<[f64; 2]>(profile_rz.len())?;
        let starts_bytes = checked_bytes::<usize>(profile_rz.len())?;
        let scratch = mapped_bytes
            .checked_mul(2)
            .and_then(|v| v.checked_add(starts_bytes))
            .ok_or_else(|| budget("max_bytes"))?;
        bytes = bytes
            .checked_add(scratch)
            .ok_or_else(|| budget("max_bytes"))?;
    }
    Ok(bytes)
}
struct Meter {
    live: u64,
    max: u64,
    stage: &'static str,
    start: Instant,
    elapsed_ms: u64,
}
impl Meter {
    fn new(limits: &KernelLimits) -> ModelResult<Self> {
        if limits.max_input_faces == 0
            || limits.max_output_faces == 0
            || limits.max_bytes == 0
            || limits.max_elapsed_ms == 0
        {
            return Err(invalid(
                "limits",
                "All construct kernel limits must be positive",
            ));
        }
        Ok(Self {
            live: 0,
            max: limits.max_bytes,
            stage: "primitive preparation",
            start: Instant::now(),
            elapsed_ms: limits.max_elapsed_ms,
        })
    }
    fn check(&self, work: &Work) -> ModelResult<()> {
        work.check()?;
        if self.start.elapsed().as_millis() >= self.elapsed_ms as u128 {
            return Err(budget("max_elapsed_ms"));
        }
        Ok(())
    }
    fn alloc<T>(&mut self, work: &mut Work, count: usize) -> ModelResult<Vec<T>> {
        let bytes = checked_bytes::<T>(count)?;
        self.reserve(work, bytes)?;
        // Work::vec admits the same bytes. The separate meter enforces this kernel's cap.
        work.vec::<T>(count).map_err(|mut e| {
            self.live -= bytes;
            if e.field.as_deref() == Some("max_bytes") {
                e.message = format!(
                    "Construct {}: requested {bytes} bytes beyond shared Work budget",
                    self.stage
                );
            }
            e
        })
    }
    fn reserve(&mut self, _work: &Work, bytes: u64) -> ModelResult<()> {
        self.live = self
            .live
            .checked_add(bytes)
            .filter(|&n| n <= self.max)
            .ok_or_else(|| {
                let mut e = budget("max_bytes");
                e.message = format!(
                    "Construct {}: {} admitted + {bytes} requested exceeds kernel max_bytes {}",
                    self.stage, self.live, self.max
                );
                e
            })?;
        Ok(())
    }
    fn external(&mut self, work: &mut Work, bytes: u64) -> ModelResult<()> {
        self.reserve(work, bytes)?;
        if let Err(mut e) = work.admit(bytes) {
            self.live -= bytes;
            if e.field.as_deref() == Some("max_bytes") {
                e.message = format!(
                    "Construct {}: requested {bytes} bytes beyond shared Work budget",
                    self.stage
                );
            }
            return Err(e);
        }
        Ok(())
    }
    fn release(&mut self, work: &mut Work, bytes: u64) {
        self.live = self.live.saturating_sub(bytes);
        work.release(bytes);
    }
}

#[derive(Clone, Copy)]
struct Layout {
    np: usize,
    normal: Option<usize>,
    uv: Option<usize>,
    colour: Option<usize>,
}
impl Layout {
    fn for_source(source: &Mesh) -> Self {
        let mut np = 6;
        let normal = source.corner_normals.as_ref().map(|_| {
            let old = np;
            np += 3;
            old
        });
        let uv = source.corner_uv0.as_ref().map(|_| {
            let old = np;
            np += 2;
            old
        });
        let colour = source.corner_colours.as_ref().map(|_| {
            let old = np;
            np += 4;
            old
        });
        Self {
            np,
            normal,
            uv,
            colour,
        }
    }
}
fn key(p: [f64; 3]) -> [u64; 3] {
    p.map(|v| (v + 0.0).to_bits())
}

fn validate_mesh(
    mesh: &Mesh,
    material_count: usize,
    meter: &Meter,
    work: &mut Work,
) -> ModelResult<()> {
    meter.check(work)?;
    let n = mesh.triangles.len();
    if n == 0 || n > u32::MAX as usize || mesh.positions.len() > u32::MAX as usize {
        return Err(invalid(
            "source",
            "Require nonempty source with 32-bit-addressable faces and positions",
        ));
    }
    let corners = n.checked_mul(3).ok_or_else(|| budget("max_bytes"))?;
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
            "source",
            "Source face/corner attribute tables disagree with triangles",
        ));
    }
    for (i, p) in mesh.positions.iter().enumerate() {
        work.step(1)?;
        if i % 4096 == 0 {
            meter.check(work)?;
        }
        if !p.iter().all(|v| v.is_finite()) {
            return Err(invalid("source.positions", "Nonfinite source position"));
        }
    }
    for (f, tri) in mesh.triangles.iter().enumerate() {
        work.step(4)?;
        if f % 4096 == 0 {
            meter.check(work)?;
        }
        if tri.iter().any(|&v| v as usize >= mesh.positions.len()) {
            return Err(invalid(
                "source.triangles",
                format!("Face {f} indexes outside positions"),
            ));
        }
        if mesh.face_materials[f].is_some_and(|m| m as usize >= material_count) {
            return Err(invalid(
                "source.face_materials",
                format!("Face {f} material outside table"),
            ));
        }
    }
    if let Some(values) = &mesh.corner_normals {
        for (i, v) in values.iter().enumerate() {
            work.step(1)?;
            if i % 4096 == 0 {
                meter.check(work)?;
            }
            if !v.iter().all(|x| x.is_finite()) {
                return Err(invalid(
                    "source.corner_normals",
                    "Nonfinite authored normal",
                ));
            }
        }
    }
    if let Some(values) = &mesh.corner_uv0 {
        for (i, v) in values.iter().enumerate() {
            work.step(1)?;
            if i % 4096 == 0 {
                meter.check(work)?;
            }
            if !v.iter().all(|x| x.is_finite()) {
                return Err(invalid("source.corner_uv0", "Nonfinite authored UV"));
            }
        }
    }
    if let Some(values) = &mesh.corner_colours {
        for (i, v) in values.iter().enumerate() {
            work.step(1)?;
            if i % 4096 == 0 {
                meter.check(work)?;
            }
            if !v.iter().all(|x| x.is_finite()) {
                return Err(invalid(
                    "source.corner_colours",
                    "Nonfinite authored colour",
                ));
            }
        }
    }
    Ok(())
}

struct GlInput {
    mesh: MeshGL64,
    charged: u64,
}
fn mesh_gl(
    mesh: &Mesh,
    id: u32,
    layout: Layout,
    meter: &mut Meter,
    work: &mut Work,
) -> ModelResult<GlInput> {
    let initial = work.resident_bytes();
    let faces = mesh.triangles.len();
    let verts = faces.checked_mul(3).ok_or_else(|| budget("max_bytes"))?;
    let properties = verts
        .checked_mul(layout.np)
        .ok_or_else(|| budget("max_bytes"))?;
    let mut vp = meter.alloc::<f64>(work, properties)?;
    let mut tv = meter.alloc::<u64>(work, verts)?;
    let mut fi = meter.alloc::<u64>(work, faces)?;
    let mut mf = meter.alloc::<u64>(work, verts)?;
    let mut mt = meter.alloc::<u64>(work, verts)?;
    let mut side = meter.alloc::<([u64; 3], u64)>(work, verts)?;
    for (f, tri) in mesh.triangles.iter().enumerate() {
        work.step(4)?;
        if f % 4096 == 0 {
            meter.check(work)?;
        }
        fi.push(f as u64);
        for (c, &position_index) in tri.iter().enumerate() {
            let vertex = (f * 3 + c) as u64;
            let p = mesh.positions[position_index as usize];
            vp.extend_from_slice(&p);
            vp.extend_from_slice(match c {
                0 => &[1., 0., 0.],
                1 => &[0., 1., 0.],
                _ => &[0., 0., 1.],
            });
            if layout.normal.is_some() {
                vp.extend_from_slice(
                    &mesh
                        .corner_normals
                        .as_ref()
                        .map_or([0.; 3], |v| v[f * 3 + c]),
                );
            }
            if layout.uv.is_some() {
                vp.extend_from_slice(&mesh.corner_uv0.as_ref().map_or([0.; 2], |v| v[f * 3 + c]));
            }
            if layout.colour.is_some() {
                vp.extend_from_slice(
                    &mesh
                        .corner_colours
                        .as_ref()
                        .map_or([0.; 4], |v| v[f * 3 + c]),
                );
            }
            tv.push(vertex);
            side.push((key(p), vertex));
        }
    }
    let levels = (usize::BITS - verts.saturating_sub(1).leading_zeros()) as u64;
    work.step((verts as u64).saturating_mul(levels + 1))?;
    meter.check(work)?;
    side.sort_unstable();
    meter.check(work)?;
    let mut last = None;
    let mut first = 0;
    for &(position, index) in &side {
        work.step(1)?;
        if last == Some(position) {
            mf.push(index);
            mt.push(first);
        } else {
            last = Some(position);
            first = index;
        }
    }
    let side_charge = checked_bytes::<([u64; 3], u64)>(verts)?;
    drop(side);
    meter.release(work, side_charge);
    let mut ri = meter.alloc::<u64>(work, 2)?;
    ri.extend_from_slice(&[0, verts as u64]);
    let mut ids = meter.alloc::<u32>(work, 1)?;
    ids.push(id);
    let gl = MeshGL64 {
        num_prop: layout.np as u64,
        vert_properties: vp,
        tri_verts: tv,
        merge_from_vert: mf,
        merge_to_vert: mt,
        run_index: ri,
        run_original_id: ids,
        face_id: fi,
        ..Default::default()
    };
    Ok(GlInput {
        mesh: gl,
        charged: work.resident_bytes() - initial,
    })
}

#[derive(Clone, Copy)]
enum FaceClass {
    /// The parent row is recorded in the caller's `unchanged` table, not here.
    Unchanged,
    Split(u32),
    Generated {
        primitive_face: u32,
        role: GeneratedRole,
    },
}

fn role(input: PrimitiveFaceRole) -> GeneratedRole {
    match input {
        PrimitiveFaceRole::Top { .. } => GeneratedRole::Cap,
        PrimitiveFaceRole::Side { .. } => GeneratedRole::Wall,
        PrimitiveFaceRole::Bottom { .. } => GeneratedRole::Bottom,
        PrimitiveFaceRole::HoleWall { .. } => GeneratedRole::Wall,
        // A recess ceiling closes material over (or under) the recess, like a cap.
        PrimitiveFaceRole::HoleCeiling { .. } => GeneratedRole::Cap,
    }
}
fn close(a: f64, b: f64, scale: f64) -> bool {
    let tolerance = (128.0 * f64::EPSILON * scale.max(a.abs()).max(b.abs()).max(1.0)).min(1.0e-7);
    (a - b).abs() <= tolerance
}
fn output_corner<'a>(gl: &'a MeshGL64, vertex: u64, layout: Layout) -> ModelResult<&'a [f64]> {
    let start = usize::try_from(vertex)
        .ok()
        .and_then(|v| v.checked_mul(layout.np))
        .ok_or_else(|| {
            refuse(
                "edit_construct_relation",
                "output",
                "Output property index overflow",
            )
        })?;
    let end = start
        .checked_add(layout.np)
        .ok_or_else(|| budget("max_bytes"))?;
    let row = gl.vert_properties.get(start..end).ok_or_else(|| {
        refuse(
            "edit_construct_relation",
            "output",
            "Output triangle indexes missing properties",
        )
    })?;
    if !row.iter().all(|v| v.is_finite()) {
        return Err(refuse(
            "edit_construct_relation",
            "output",
            "Nonfinite output property",
        ));
    }
    Ok(row)
}
fn output_points(gl: &MeshGL64, face: usize, layout: Layout) -> ModelResult<[[f64; 3]; 3]> {
    let mut out = [[0.; 3]; 3];
    for c in 0..3 {
        let row = output_corner(gl, gl.tri_verts[3 * face + c], layout)?;
        out[c].copy_from_slice(&row[0..3]);
    }
    Ok(out)
}
fn weighted<const N: usize>(src: &[[f64; N]], base: usize, w: [f64; 3]) -> [f64; N] {
    std::array::from_fn(|k| {
        w[0] * src[3 * base][k] + w[1] * src[3 * base + 1][k] + w[2] * src[3 * base + 2][k]
    })
}
fn parent_point(base: [[f64; 3]; 3], w: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|axis| {
        base[0][axis]
            + w[1] * (base[1][axis] - base[0][axis])
            + w[2] * (base[2][axis] - base[0][axis])
    })
}
fn on_parent(point: &[f64], base: [[f64; 3]; 3], w: [f64; 3], scale: f64) -> bool {
    let expected = parent_point(base, w);
    (0..3).all(|axis| close(point[axis], expected[axis], scale))
}
fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    robust::orient2d(
        robust::Coord { x: a[0], y: a[1] },
        robust::Coord { x: b[0], y: b[1] },
        robust::Coord { x: c[0], y: c[1] },
    )
}
/// Independently locate a Boolean output point on its attributed input face.
/// Use the largest-area coordinate projection for interior barycentrics. A
/// point rounded just outside an edge is located by the nearest 3D segment;
/// the caller still applies the original per-coordinate `close` check.
fn geometric_weights(point: &[f64], base: [[f64; 3]; 3], scale: f64) -> Option<[f64; 3]> {
    let axis_pairs = [[1, 2], [2, 0], [0, 1]];
    let areas = axis_pairs.map(|axes| {
        let projected = base.map(|p| [p[axes[0]], p[axes[1]]]);
        orient2d(projected[0], projected[1], projected[2])
    });
    let dominant = (0..3).max_by(|&a, &b| areas[a].abs().total_cmp(&areas[b].abs()))?;
    let axes = axis_pairs[dominant];
    let projected = base.map(|p| [p[axes[0]], p[axes[1]]]);
    let p = [point[axes[0]], point[axes[1]]];
    let denominator = areas[dominant];
    if !denominator.is_finite() || denominator == 0.0 {
        return None;
    }
    let w1 = orient2d(projected[2], projected[0], p) / denominator;
    let w2 = orient2d(projected[0], projected[1], p) / denominator;
    let w = [1.0 - w1 - w2, w1, w2];
    if w.iter().all(|&value| value >= 0.0 && value <= 1.0) && on_parent(point, base, w, scale) {
        return Some(w);
    }
    // Only boundary roundoff may be projected. A point substantially outside
    // the triangle never obtains a new parent by snapping to an edge.
    if w.iter()
        .any(|&value| !value.is_finite() || !(-1.0e-8..=1.0 + 1.0e-8).contains(&value))
    {
        return None;
    }
    let mut nearest: Option<(f64, [f64; 3])> = None;
    for (a, b) in [(0, 1), (1, 2), (2, 0)] {
        let edge = std::array::from_fn::<_, 3, _>(|k| base[b][k] - base[a][k]);
        let length2 = edge.iter().map(|x| x * x).sum::<f64>();
        if !length2.is_finite() || length2 == 0.0 {
            continue;
        }
        let dot = (0..3)
            .map(|k| (point[k] - base[a][k]) * edge[k])
            .sum::<f64>();
        let t = (dot / length2).clamp(0.0, 1.0);
        let mut edge_w = [0.0; 3];
        edge_w[a] = 1.0 - t;
        edge_w[b] = t;
        if !on_parent(point, base, edge_w, scale) {
            continue;
        }
        let reconstructed = parent_point(base, edge_w);
        let distance2 = (0..3)
            .map(|k| (point[k] - reconstructed[k]).powi(2))
            .sum::<f64>();
        if nearest.is_none_or(|(best, _)| distance2 < best) {
            nearest = Some((distance2, edge_w));
        }
    }
    nearest.map(|(_, weights)| weights)
}
fn relation_weights(
    gl: &MeshGL64,
    face: usize,
    parent: usize,
    source: &Mesh,
    layout: Layout,
    side: &str,
) -> ModelResult<[[f64; 3]; 3]> {
    let tri = source.triangles[parent];
    let base = tri.map(|i| source.positions[i as usize]);
    let scale = base.iter().flatten().fold(1.0_f64, |s, &v| s.max(v.abs()));
    if 128.0 * f64::EPSILON * scale > 1.0e-7 {
        return Err(refuse(
            "edit_construct_precision",
            side,
            format!("Parent face {parent} coordinate scale is too large for source correspondence"),
        ));
    }
    let mut all = [[0.; 3]; 3];
    for c in 0..3 {
        let row = output_corner(gl, gl.tri_verts[3 * face + c], layout)?;
        let mut w = [row[3], row[4], row[5]];
        let sum = w.iter().sum::<f64>();
        if !sum.is_finite()
            || (sum - 1.0).abs() > 1.0e-8
            || w.iter().any(|&v| v < -1.0e-8 || v > 1.0 + 1.0e-8)
        {
            return Err(refuse(
                "edit_construct_relation",
                side,
                format!("Output face {face} has invalid parent barycentrics for {parent}"),
            ));
        }
        for value in &mut w {
            *value = value.clamp(0.0, 1.0);
        }
        let norm = w.iter().sum::<f64>();
        if norm == 0.0 {
            return Err(refuse(
                "edit_construct_relation",
                side,
                "Zero barycentric weight after clipping",
            ));
        }
        for value in &mut w {
            *value /= norm;
        }
        if !on_parent(row, base, w, scale) {
            w = geometric_weights(row, base, scale).ok_or_else(|| {
                let expected = parent_point(base, w);
                refuse(
                    "edit_construct_relation",
                    side,
                    format!(
                        "Output face {face} corner {c} does not lie on attributed parent {parent}; actual_xyz={:?}, expected_xyz={expected:?}, barycentric_weights={w:?}",
                        &row[0..3],
                    ),
                )
            })?;
        }
        if let (Some(offset), Some(src)) = (layout.normal, &source.corner_normals) {
            let actual = weighted(src, parent, w);
            if (0..3).any(|k| !close(row[offset + k], actual[k], 1.0)) {
                return Err(refuse(
                    "edit_construct_relation",
                    side,
                    "Interpolated authored normal property disagrees with parent",
                ));
            }
        }
        if let (Some(offset), Some(src)) = (layout.uv, &source.corner_uv0) {
            let actual = weighted(src, parent, w);
            if (0..2).any(|k| !close(row[offset + k], actual[k], 1.0)) {
                return Err(refuse(
                    "edit_construct_relation",
                    side,
                    "Interpolated authored UV property disagrees with parent",
                ));
            }
        }
        if let (Some(offset), Some(src)) = (layout.colour, &source.corner_colours) {
            let actual = weighted(src, parent, w);
            if (0..4).any(|k| !close(row[offset + k], actual[k], 1.0)) {
                return Err(refuse(
                    "edit_construct_relation",
                    side,
                    "Interpolated authored colour property disagrees with parent",
                ));
            }
        }
        all[c] = w;
    }
    Ok(all)
}
fn unchanged_orientation(
    source: &Mesh,
    parent: usize,
    points: [[f64; 3]; 3],
    weights: [[f64; 3]; 3],
) -> bool {
    let tri = source.triangles[parent];
    (0..3).any(|rotation| {
        (0..3).all(|corner| {
            let original = (corner + rotation) % 3;
            key(points[corner]) == key(source.positions[tri[original] as usize])
                && (0..3).all(|k| {
                    close(
                        weights[corner][k],
                        if k == original { 1.0 } else { 0.0 },
                        1.0,
                    )
                })
        })
    })
}
fn normals_from_triangle(points: [[f64; 3]; 3]) -> ModelResult<[f64; 3]> {
    let a = std::array::from_fn::<_, 3, _>(|k| points[1][k] - points[0][k]);
    let b = std::array::from_fn::<_, 3, _>(|k| points[2][k] - points[0][k]);
    let n = [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ];
    let length = n.iter().map(|v| v * v).sum::<f64>().sqrt();
    if !length.is_finite() || length == 0.0 {
        return Err(refuse(
            "edit_construct_precision",
            "output",
            "Generated or split face has unrepresentable normal",
        ));
    }
    Ok(n.map(|v| v / length))
}
fn signed_volume(mesh: &Mesh, meter: &Meter, work: &mut Work) -> ModelResult<f64> {
    let mut sum = 0.0;
    let mut correction = 0.0;
    for (face, tri) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        if face % 4096 == 0 {
            meter.check(work)?;
        }
        let [a, b, c] = tri.map(|i| mesh.positions[i as usize]);
        let cross = [
            b[1] * c[2] - b[2] * c[1],
            b[2] * c[0] - b[0] * c[2],
            b[0] * c[1] - b[1] * c[0],
        ];
        let term = (a[0] * cross[0] + a[1] * cross[1] + a[2] * cross[2]) / 6.0;
        let y = term - correction;
        let next = sum + y;
        correction = (next - sum) - y;
        sum = next;
    }
    Ok(sum)
}

fn gl_run_bound(result: &Manifold, faces: usize, work: &mut Work) -> ModelResult<usize> {
    let relation = &result.as_impl().mesh_relation;
    work.step(faces as u64)?;
    // get_mesh_gl_impl sorts by (original_id, mesh_id), emits one run per
    // represented mesh ID, then appends map entries with no triangles.
    // If relation metadata is incomplete, fall back to one run per face plus
    // every map entry rather than under-admitting the export.
    let complete = relation.tri_ref.len() == faces
        && relation.tri_ref.iter().all(|r| {
            relation
                .mesh_id_transform
                .get(&r.mesh_id)
                .is_some_and(|entry| entry.original_id == r.original_id)
        });
    if complete {
        Ok(relation.mesh_id_transform.len())
    } else {
        faces
            .checked_add(relation.mesh_id_transform.len())
            .ok_or_else(|| budget("max_bytes"))
    }
}

fn gl_output_bytes(
    faces: usize,
    layout: Layout,
    tangent_count: usize,
    run_count: usize,
    has_run_transform: bool,
) -> ModelResult<u64> {
    let verts = faces.checked_mul(3).ok_or_else(|| budget("max_bytes"))?;
    let properties = verts
        .checked_mul(layout.np)
        .ok_or_else(|| budget("max_bytes"))?;
    [
        checked_bytes::<f64>(properties)?,
        checked_bytes::<u64>(verts)?,
        checked_bytes::<u64>(faces)?,
        checked_bytes::<u64>(verts.checked_mul(2).ok_or_else(|| budget("max_bytes"))?)?,
        checked_bytes::<u64>(
            run_count
                .checked_add(1)
                .ok_or_else(|| budget("max_bytes"))?,
        )?,
        checked_bytes::<u32>(run_count)?,
        checked_bytes::<[f64; 12]>(if has_run_transform { run_count } else { 0 })?,
        checked_bytes::<[f64; 4]>(tangent_count)?,
        checked_bytes::<u8>(run_count)?,
    ]
    .into_iter()
    .try_fold(0u64, |sum, n| {
        sum.checked_add(n).ok_or_else(|| budget("max_bytes"))
    })
}

/// Charge the capacities actually retained by the exported MeshGL64 before
/// allocating the candidate. The crate builds some fields with push/extend,
/// so their capacities need not equal their logical lengths.
fn gl_capacity_bytes(gl: &MeshGL64) -> ModelResult<u64> {
    [
        checked_bytes::<f64>(gl.vert_properties.capacity())?,
        checked_bytes::<u64>(gl.tri_verts.capacity())?,
        checked_bytes::<u64>(gl.merge_from_vert.capacity())?,
        checked_bytes::<u64>(gl.merge_to_vert.capacity())?,
        checked_bytes::<u64>(gl.run_index.capacity())?,
        checked_bytes::<u32>(gl.run_original_id.capacity())?,
        checked_bytes::<f64>(gl.run_transform.capacity())?,
        checked_bytes::<u64>(gl.face_id.capacity())?,
        checked_bytes::<f64>(gl.halfedge_tangent.capacity())?,
        checked_bytes::<u8>(gl.run_flags.capacity())?,
    ]
    .into_iter()
    .try_fold(0u64, |sum, n| {
        sum.checked_add(n).ok_or_else(|| budget("max_bytes"))
    })
}

fn run_face(gl: &MeshGL64, face: usize) -> ModelResult<(u32, usize)> {
    let corner = (face as u64)
        .checked_mul(3)
        .ok_or_else(|| budget("max_bytes"))?;
    let run = gl
        .run_index
        .partition_point(|&start| start <= corner)
        .checked_sub(1)
        .ok_or_else(|| {
            refuse(
                "edit_construct_relation",
                "output",
                "Output face has no original run",
            )
        })?;
    let id = *gl.run_original_id.get(run).ok_or_else(|| {
        refuse(
            "edit_construct_relation",
            "output",
            "Output run lacks original ID",
        )
    })?;
    if corner + 3 > gl.run_index[run + 1] {
        return Err(refuse(
            "edit_construct_relation",
            "output",
            format!("Output face {face} crosses original runs"),
        ));
    }
    let parent = usize::try_from(gl.face_id[face]).map_err(|_| {
        refuse(
            "edit_construct_relation",
            "output",
            "Output face ID overflows address space",
        )
    })?;
    Ok((id, parent))
}

fn check_export(gl: &MeshGL64, faces: usize, layout: Layout) -> ModelResult<()> {
    let verts = faces.checked_mul(3).ok_or_else(|| budget("max_bytes"))?;
    if gl.num_prop as usize != layout.np
        || gl.tri_verts.len() != verts
        || gl.face_id.len() != faces
        || gl.vert_properties.len() % layout.np != 0
        || gl.run_index.len() != gl.run_original_id.len() + 1
        || gl.run_index.first() != Some(&0)
        || gl.run_index.last() != Some(&(verts as u64))
        || gl
            .run_index
            .windows(2)
            .any(|v| v[0] > v[1] || v[0] % 3 != 0 || v[1] % 3 != 0)
        || gl
            .tri_verts
            .iter()
            .any(|&v| v as usize >= gl.vert_properties.len() / layout.np)
    {
        return Err(refuse(
            "edit_construct_relation",
            "output",
            "Backend returned inconsistent property, face or source-run tables",
        ));
    }
    Ok(())
}

fn copy_original_face(source: &Mesh, parent: usize, out: &mut Mesh) {
    out.triangles.push(source.triangles[parent]);
    out.face_materials.push(source.face_materials[parent]);
    for c in 0..3 {
        let i = parent * 3 + c;
        if let (Some(dst), Some(src)) = (&mut out.corner_normals, &source.corner_normals) {
            dst.push(src[i]);
        }
        if let (Some(dst), Some(src)) = (&mut out.corner_uv0, &source.corner_uv0) {
            dst.push(src[i]);
        }
        if let (Some(dst), Some(src)) = (&mut out.corner_colours, &source.corner_colours) {
            dst.push(src[i]);
        }
    }
}

fn push_new_face(
    source: &Mesh,
    primitive: &Mesh,
    gl: &MeshGL64,
    backend_face: usize,
    class: FaceClass,
    weights: Option<[[f64; 3]; 3]>,
    layout: Layout,
    out: &mut Mesh,
) -> ModelResult<()> {
    let points = output_points(gl, backend_face, layout)?;
    let normal = normals_from_triangle(points)?;
    let first = u32::try_from(out.positions.len()).map_err(|_| budget("max_output_faces"))?;
    for p in points {
        out.positions.push(p);
    }
    out.triangles.push([first, first + 1, first + 2]);
    let material = match class {
        FaceClass::Split(parent) => source.face_materials[parent as usize],
        FaceClass::Generated { primitive_face, .. } => {
            primitive.face_materials[primitive_face as usize]
        }
        FaceClass::Unchanged => unreachable!(),
    };
    out.face_materials.push(material);
    for c in 0..3 {
        let p = points[c];
        if let Some(dst) = &mut out.corner_normals {
            let authored = match (class, weights, &source.corner_normals) {
                (FaceClass::Split(parent), Some(w), Some(src)) => {
                    let n = weighted(src, parent as usize, w[c]);
                    if !n.iter().all(|v| v.is_finite()) {
                        return Err(refuse(
                            "edit_construct_precision",
                            "source.corner_normals",
                            "Interpolated source normal is nonfinite",
                        ));
                    }
                    if w[c].iter().any(|&weight| weight == 1.0) {
                        // Match lineage's unnormalized weighted expectation for
                        // original corners, including nonunit STL facet normals.
                        n
                    } else {
                        // Match cut and lineage semantics: an advisory STL normal
                        // may have no direction, including exact cancellation.
                        let scale = n.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
                        if scale == 0.0 {
                            n
                        } else {
                            // Scaling before squaring avoids overflow/underflow for
                            // finite authored vectors, as in the independent validator.
                            let scaled = n.map(|v| v / scale);
                            let length = scaled.iter().map(|v| v * v).sum::<f64>().sqrt();
                            scaled.map(|v| v / length)
                        }
                    }
                }
                _ => normal,
            };
            dst.push(authored);
        }
        if let Some(dst) = &mut out.corner_uv0 {
            let uv = match (class, weights, &source.corner_uv0) {
                (FaceClass::Split(parent), Some(w), Some(src)) => {
                    weighted(src, parent as usize, w[c])
                }
                _ => [p[0], p[1]],
            };
            dst.push(uv);
        }
        if let Some(dst) = &mut out.corner_colours {
            let colour = match (class, weights, &source.corner_colours) {
                (FaceClass::Split(parent), Some(w), Some(src)) => {
                    weighted(src, parent as usize, w[c])
                }
                _ => [1., 1., 1., 1.],
            };
            dst.push(colour);
        }
    }
    Ok(())
}

fn construct_inner(
    source: &Mesh,
    params: &PrimitiveParams,
    material_count: usize,
    op: ConstructOp,
    limits: &KernelLimits,
    work: &mut Work,
) -> ModelResult<ConstructOutput> {
    let mut meter = Meter::new(limits)?;
    meter.check(work)?;
    let primitive_faces = primitive_face_count(params)?;
    let input_faces = source
        .triangles
        .len()
        .checked_add(primitive_faces)
        .ok_or_else(|| budget("max_input_faces"))?;
    if input_faces > limits.max_input_faces {
        return Err(budget("max_input_faces"));
    }
    // Primitive construction retains Work-charged vectors. Refuse a kernel
    // budget smaller than their conservative upper bound before allocation.
    let primitive_estimate = primitive_allocation_upper_bound(params, primitive_faces)?;
    if primitive_estimate > limits.max_bytes {
        return Err(budget("max_bytes"));
    }
    validate_mesh(source, material_count, &meter, work)?;
    let before_primitive = work.resident_bytes();
    let primitive = construct_primitive(params, material_count, work)?;
    let primitive_charge = work.resident_bytes() - before_primitive;
    meter.reserve(work, primitive_charge)?;
    validate_mesh(&primitive.mesh, material_count, &meter, work)?;
    let layout = Layout::for_source(source);
    if input_faces
        .checked_mul(3)
        .is_none_or(|n| n > u32::MAX as usize)
        || source
            .positions
            .len()
            .checked_add(limits.max_output_faces.saturating_mul(3))
            .is_none_or(|n| n > u32::MAX as usize)
    {
        return Err(budget("max_output_faces"));
    }
    let source_id = Manifold::reserve_ids(2);
    let primitive_id = source_id.checked_add(1).ok_or_else(|| {
        refuse(
            "edit_construct_relation",
            "source",
            "Backend original ID space exhausted",
        )
    })?;
    meter.stage = "source MeshGL import";
    let source_gl = mesh_gl(source, source_id, layout, &mut meter, work)?;
    let a = Manifold::from_mesh_gl64(&source_gl.mesh);
    // from_mesh_gl64 copies coordinates, properties, merged topology and face
    // relations into its owned ManifoldImpl; it retains no MeshGL64 borrow.
    drop(source_gl.mesh);
    meter.release(work, source_gl.charged);
    meter.check(work)?;
    meter.stage = "primitive MeshGL import";
    let primitive_gl = mesh_gl(&primitive.mesh, primitive_id, layout, &mut meter, work)?;
    let b = Manifold::from_mesh_gl64(&primitive_gl.mesh);
    drop(primitive_gl.mesh);
    meter.release(work, primitive_gl.charged);
    for (name, manifold) in [("source", &a), ("primitive", &b)] {
        if manifold.status() != Error::NoError || manifold.is_empty() || manifold.num_tri() == 0 {
            return Err(refuse(
                "edit_construct_invalid_operand",
                name,
                format!(
                    "{name} import status {:?}, {} faces; Exact Boolean was not invoked",
                    manifold.status(),
                    manifold.num_tri()
                ),
            ));
        }
    }
    meter.check(work)?;
    // Never use Auto, global engine mutation, or an invalid-as-empty fallback.
    let backend_op = match op {
        ConstructOp::Union => OpType::Add,
        ConstructOp::Difference => OpType::Subtract,
        ConstructOp::Intersection => OpType::Intersect,
    };
    let result = a.boolean_with_engine(&b, backend_op, BooleanEngine::Exact);
    meter.check(work)?;
    if result.status() != Error::NoError {
        return Err(refuse(
            "edit_construct_backend",
            "output",
            format!("Exact Boolean failed: {:?}", result.status()),
        ));
    }
    let faces = result.num_tri();
    if result.is_empty() || faces == 0 {
        return Err(refuse(
            "edit_construct_empty",
            "output",
            "Exact Boolean produced no usable surface",
        ));
    }
    if faces > limits.max_output_faces {
        return Err(budget("max_output_faces"));
    }
    let backend_volume = result.volume();
    let run_count = gl_run_bound(&result, faces, work)?;
    meter.check(work)?;
    // get_mesh_gl_impl copies the result's existing halfedge tangents: four
    // f64 values per tangent. A zero-tangent Exact result needs no allowance.
    let export_estimate = gl_output_bytes(
        faces,
        layout,
        result.as_impl().halfedge_tangent.len(),
        run_count,
        result.as_impl().mesh_relation.original_id < 0,
    )?;
    drop(a);
    drop(b);
    meter.stage = "result MeshGL export";
    meter.external(work, export_estimate)?;
    let output_gl = result.get_mesh_gl64(-1);
    // get_mesh_gl64 returns an owned Vec-backed MeshGL64; no ancestry reader
    // below retains or borrows the Boolean Manifold.
    drop(result);
    meter.check(work)?;
    if output_gl.run_original_id.len() > run_count {
        return Err(refuse(
            "edit_construct_relation",
            "output",
            format!(
                "Exact export produced {} runs beyond admitted bound {run_count}",
                output_gl.run_original_id.len()
            ),
        ));
    }
    let export_actual = gl_capacity_bytes(&output_gl)?;
    if export_actual > export_estimate {
        meter.external(work, export_actual - export_estimate)?;
    } else {
        meter.release(work, export_estimate - export_actual);
    }
    work.step(output_gl.tri_verts.len() as u64)?;
    meter.check(work)?;
    check_export(&output_gl, faces, layout)?;
    // Export owns its MeshGL64; its observed capacity charge stays live until
    // export drops. The operand Manifolds were freed before this allocation.
    meter.stage = "output ancestry classification";
    let mut classes = meter.alloc::<FaceClass>(work, faces)?;
    let mut parent_state = meter.alloc::<u8>(work, source.triangles.len())?;
    parent_state.resize(source.triangles.len(), 0);
    let mut unchanged = meter.alloc::<Option<usize>>(work, source.triangles.len())?;
    unchanged.resize(source.triangles.len(), None);
    let mut source_split = 0u64;
    let mut caps = 0u64;
    let mut walls = 0u64;
    let mut bottoms = 0u64;
    for face in 0..faces {
        work.step(4)?;
        if face % 4096 == 0 {
            meter.check(work)?;
        }
        let (id, parent) = run_face(&output_gl, face)?;
        if id == source_id {
            if parent >= source.triangles.len() {
                return Err(refuse(
                    "edit_construct_relation",
                    "source",
                    format!("Output face {face} names missing source face {parent}"),
                ));
            }
            let weights = relation_weights(&output_gl, face, parent, source, layout, "source")?;
            let points = output_points(&output_gl, face, layout)?;
            if unchanged_orientation(source, parent, points, weights) {
                if parent_state[parent] & 1 != 0 {
                    return Err(refuse(
                        "edit_construct_relation",
                        "source",
                        format!("Source face {parent} has both unchanged and split output"),
                    ));
                }
                parent_state[parent] |= 2;
                if unchanged[parent].replace(face).is_some() {
                    return Err(refuse(
                        "edit_construct_relation",
                        "source",
                        format!("Source face {parent} is claimed unchanged twice"),
                    ));
                }
                classes.push(FaceClass::Unchanged);
            } else {
                if parent_state[parent] & 2 != 0 {
                    return Err(refuse(
                        "edit_construct_relation",
                        "source",
                        format!("Source face {parent} has both unchanged and split output"),
                    ));
                }
                parent_state[parent] |= 1;
                classes.push(FaceClass::Split(parent as u32));
                source_split += 1;
            }
        } else if id == primitive_id {
            if parent >= primitive.mesh.triangles.len() {
                return Err(refuse(
                    "edit_construct_relation",
                    "primitive",
                    format!("Output face {face} names missing primitive face {parent}"),
                ));
            }
            relation_weights(
                &output_gl,
                face,
                parent,
                &primitive.mesh,
                layout,
                "primitive",
            )?;
            let role = role(primitive.face_roles[parent]);
            match role {
                GeneratedRole::Cap => caps += 1,
                GeneratedRole::Wall => walls += 1,
                GeneratedRole::Bottom => bottoms += 1,
                GeneratedRole::Adapter => unreachable!("native kernels never emit adapter faces"),
            }
            classes.push(FaceClass::Generated {
                primitive_face: parent as u32,
                role,
            });
        } else {
            return Err(refuse(
                "edit_construct_relation",
                "output",
                format!("Output face {face} has unknown original ID {id}"),
            ));
        }
    }
    let unchanged_count = unchanged.iter().filter(|v| v.is_some()).count();
    let new_faces = faces - unchanged_count;
    let pos_count = source
        .positions
        .len()
        .checked_add(
            new_faces
                .checked_mul(3)
                .ok_or_else(|| budget("max_bytes"))?,
        )
        .ok_or_else(|| budget("max_bytes"))?;
    let corner_count = faces.checked_mul(3).ok_or_else(|| budget("max_bytes"))?;
    meter.stage = "candidate mesh assembly";
    meter.external(work, source.id.len() as u64)?;
    let mut output = Mesh {
        id: source.id.clone(),
        positions: meter.alloc::<[f64; 3]>(work, pos_count)?,
        triangles: meter.alloc::<[u32; 3]>(work, faces)?,
        corner_normals: if layout.normal.is_some() {
            Some(meter.alloc::<[f64; 3]>(work, corner_count)?)
        } else {
            None
        },
        corner_uv0: if layout.uv.is_some() {
            Some(meter.alloc::<[f64; 2]>(work, corner_count)?)
        } else {
            None
        },
        corner_colours: if layout.colour.is_some() {
            Some(meter.alloc::<[f64; 4]>(work, corner_count)?)
        } else {
            None
        },
        face_materials: meter.alloc::<Option<u32>>(work, faces)?,
    };
    output.positions.extend_from_slice(&source.positions);
    meter.check(work)?;
    let mut origins = meter.alloc::<FaceOrigin>(work, faces)?;
    let mut split = meter.alloc::<SplitCornerTrace>(work, source_split as usize)?;
    let generated_count = (caps + walls + bottoms) as usize;
    let mut generated = meter.alloc::<GeneratedFaceSource>(work, generated_count)?;
    // A primitive face can produce many fragments. Admit by output face count
    // before recording, then retain the capacity charge after sort/dedup.
    let mut generated_ids = meter.alloc::<u32>(work, generated_count)?;
    // Preserve every exact original row in parent order, even if the backend
    // rotates its corners or sorts its runs differently.
    for (parent, face) in unchanged.iter().enumerate() {
        if parent % 4096 == 0 {
            meter.check(work)?;
        }
        if face.is_none() {
            continue;
        }
        work.step(1)?;
        copy_original_face(source, parent, &mut output);
        origins.push(FaceOrigin::Unchanged {
            parent: parent as u32,
        });
    }
    for (backend_face, class) in classes.iter().copied().enumerate() {
        work.step(4)?;
        if backend_face % 4096 == 0 {
            meter.check(work)?;
        }
        match class {
            FaceClass::Unchanged => {}
            FaceClass::Split(parent) => {
                let weights = relation_weights(
                    &output_gl,
                    backend_face,
                    parent as usize,
                    source,
                    layout,
                    "source",
                )?;
                let child_face = output.triangles.len() as u32;
                push_new_face(
                    source,
                    &primitive.mesh,
                    &output_gl,
                    backend_face,
                    class,
                    Some(weights),
                    layout,
                    &mut output,
                )?;
                origins.push(FaceOrigin::Split { parent });
                split.push(SplitCornerTrace {
                    face: child_face,
                    weights,
                });
            }
            FaceClass::Generated {
                primitive_face,
                role,
            } => {
                let child_face = output.triangles.len() as u32;
                push_new_face(
                    source,
                    &primitive.mesh,
                    &output_gl,
                    backend_face,
                    class,
                    None,
                    layout,
                    &mut output,
                )?;
                origins.push(FaceOrigin::Generated {
                    role,
                    loop_index: 0,
                });
                generated.push(GeneratedFaceSource {
                    output_face: child_face,
                    primitive_face,
                    role,
                });
                generated_ids.push(primitive_face);
            }
        }
    }
    let sort_levels = (usize::BITS - generated_ids.len().saturating_sub(1).leading_zeros()) as u64;
    work.step((generated_ids.len() as u64).saturating_mul(sort_levels + 1))?;
    meter.check(work)?;
    generated_ids.sort_unstable();
    generated_ids.dedup();
    if output.triangles.len() != faces
        || output.positions.len() != pos_count
        || origins.len() != faces
        || output.face_materials.len() != faces
    {
        return Err(refuse(
            "edit_construct_relation",
            "output",
            "Assembled output counts disagree with Exact result",
        ));
    }
    let signed = signed_volume(&output, &meter, work)?;
    if !signed.is_finite() || signed <= 0.0 {
        return Err(refuse(
            "edit_construct_precision",
            "output",
            "Assembled surface has nonpositive or unrepresentable signed volume",
        ));
    }
    let (removed, split_parents) =
        parent_state
            .iter()
            .fold((0u64, 0u64), |(removed, split), &state| {
                (
                    removed + u64::from(state == 0),
                    split + u64::from(state & 1 != 0),
                )
            });
    let backend_text = "manifold-rust 0.13.1";
    let engine_text = "Exact";
    let scope_text =
        "adapter buffers admitted; backend allocations require companion process RSS and deadline";
    meter.external(
        work,
        (backend_text.len() + engine_text.len() + scope_text.len()) as u64,
    )?;
    let report = ConstructReport {
        backend: backend_text.to_owned(),
        engine: engine_text.to_owned(),
        op,
        source_original_id: source_id,
        primitive_original_id: primitive_id,
        source_input_faces: source.triangles.len() as u64,
        primitive_input_faces: primitive.mesh.triangles.len() as u64,
        output_faces: faces as u64,
        source_unchanged_faces: unchanged_count as u64,
        source_split_faces: split_parents,
        source_removed_faces: removed,
        generated_cap_faces: caps,
        generated_wall_faces: walls,
        generated_bottom_faces: bottoms,
        generated_primitive_face_ids: generated_ids,
        backend_volume_mm3: backend_volume,
        output_signed_volume_mm3: signed,
        work_steps: work.steps(),
        peak_admitted_bytes: work.peak_bytes(),
        backend_memory_scope: scope_text.to_owned(),
    };
    // Release only after each temporary is actually dropped. The successful
    // Work resident charge is just the returned mesh/provenance.
    drop(classes);
    drop(parent_state);
    drop(unchanged);
    drop(output_gl);
    drop(primitive);
    meter.release(
        work,
        checked_bytes::<FaceClass>(faces)?
            + checked_bytes::<u8>(source.triangles.len())?
            + checked_bytes::<Option<usize>>(source.triangles.len())?
            + export_actual
            + primitive_charge,
    );
    Ok(ConstructOutput {
        mesh: output,
        faces: origins,
        split_corners: split,
        generated_face_sources: generated,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::super::{EditLimits, ProfileRing, construct_primitive::PrimitiveShape};
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, atomic::AtomicBool};

    fn work() -> Work {
        Work::new(&EditLimits::default()).unwrap()
    }
    fn cube(id: &str, center: [f64; 2], z: f64, size: f64) -> PrimitiveParams {
        PrimitiveParams {
            id: id.into(),
            shape: PrimitiveShape::Box,
            center_xy_mm: center,
            z_min_mm: z,
            width_mm: size,
            depth_mm: size,
            height_mm: size,
            material: Some(0),
        }
    }
    fn source() -> Mesh {
        let mut mesh = construct_primitive(&cube("source", [0.5, 0.5], 0.0, 1.0), 1, &mut work())
            .unwrap()
            .mesh;
        // Distinct corner UVs across the top/side seam; colour and normals
        // are authored properties, not reconstructed from the output surface.
        mesh.corner_uv0 = Some(
            (0..mesh.triangles.len() * 3)
                .map(|i| [(i / 3) as f64, (i % 3) as f64])
                .collect(),
        );
        mesh.corner_colours = Some(
            (0..mesh.triangles.len() * 3)
                .map(|i| [i as f64 / 100., 0.2, 0.3, 1.])
                .collect(),
        );
        mesh.corner_normals = Some(
            mesh.triangles
                .iter()
                .flat_map(|row| {
                    let p = row.map(|i| mesh.positions[i as usize]);
                    let n = normals_from_triangle(p).unwrap();
                    [n, n, n]
                })
                .collect(),
        );
        mesh
    }
    fn assert_close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1.0e-8, "{actual} != {expected}");
    }
    fn exact_rows(source: &Mesh, output: &ConstructOutput) {
        assert_eq!(
            &output.mesh.positions[..source.positions.len()],
            source.positions
        );
        assert_eq!(output.mesh.triangles.len(), output.faces.len());
        for (child, origin) in output.faces.iter().enumerate() {
            if let FaceOrigin::Unchanged { parent } = origin {
                let p = *parent as usize;
                assert_eq!(output.mesh.triangles[child], source.triangles[p]);
                assert_eq!(output.mesh.face_materials[child], source.face_materials[p]);
                for c in 0..3 {
                    let i = 3 * child + c;
                    let j = 3 * p + c;
                    assert_eq!(
                        output.mesh.corner_normals.as_ref().unwrap()[i],
                        source.corner_normals.as_ref().unwrap()[j]
                    );
                    assert_eq!(
                        output.mesh.corner_uv0.as_ref().unwrap()[i],
                        source.corner_uv0.as_ref().unwrap()[j]
                    );
                    assert_eq!(
                        output.mesh.corner_colours.as_ref().unwrap()[i],
                        source.corner_colours.as_ref().unwrap()[j]
                    );
                }
            }
        }
        for trace in &output.split_corners {
            let FaceOrigin::Split { parent } = output.faces[trace.face as usize] else {
                panic!("trace not on split face")
            };
            let tri = source.triangles[parent as usize];
            for c in 0..3 {
                let w = trace.weights[c];
                assert_close(w.iter().sum(), 1.0);
                let p = source.positions[tri[0] as usize];
                let q = source.positions[tri[1] as usize];
                let r = source.positions[tri[2] as usize];
                let expected = std::array::from_fn::<_, 3, _>(|k| {
                    p[k] + w[1] * (q[k] - p[k]) + w[2] * (r[k] - p[k])
                });
                let index = output.mesh.triangles[trace.face as usize][c] as usize;
                for k in 0..3 {
                    assert_close(output.mesh.positions[index][k], expected[k]);
                }
            }
        }
        for mapped in &output.generated_face_sources {
            assert!(
                matches!(output.faces[mapped.output_face as usize],FaceOrigin::Generated{role,..} if role==mapped.role)
            );
        }
        assert_eq!(
            output.generated_face_sources.len(),
            (output.report.generated_cap_faces
                + output.report.generated_wall_faces
                + output.report.generated_bottom_faces) as usize
        );
        let mut ids = output
            .generated_face_sources
            .iter()
            .map(|m| m.primitive_face)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids, output.report.generated_primitive_face_ids);
    }

    // Work from the actual emitted triangles, independent of the kernel's
    // volume accumulator and the native backend's reported volume. New faces
    // deliberately have their own position rows, so edge topology is keyed by
    // geometric coordinates rather than by position indices.
    fn emitted_surface(mesh: &Mesh) -> (f64, isize) {
        type Vertex = [i64; 3];
        let vertex = |p: [f64; 3]| -> Vertex { p.map(|x| (x * 1.0e9).round() as i64) };
        let mut vertices = BTreeSet::new();
        let mut edges: BTreeMap<(Vertex, Vertex), (usize, usize)> = BTreeMap::new();
        let mut volume = 0.0;
        for face in &mesh.triangles {
            let [a, b, c] = face.map(|index| mesh.positions[index as usize]);
            let p = [vertex(a), vertex(b), vertex(c)];
            assert_ne!(p[0], p[1]);
            assert_ne!(p[1], p[2]);
            assert_ne!(p[2], p[0]);
            vertices.extend(p);
            for i in 0..3 {
                let u = p[i];
                let v = p[(i + 1) % 3];
                let (edge, forward) = if u < v {
                    ((u, v), true)
                } else {
                    ((v, u), false)
                };
                let counts = edges.entry(edge).or_default();
                if forward {
                    counts.0 += 1;
                } else {
                    counts.1 += 1;
                }
            }
            let ab = std::array::from_fn::<_, 3, _>(|k| b[k] - a[k]);
            let ac = std::array::from_fn::<_, 3, _>(|k| c[k] - a[k]);
            let cross = [
                ab[1] * ac[2] - ab[2] * ac[1],
                ab[2] * ac[0] - ab[0] * ac[2],
                ab[0] * ac[1] - ab[1] * ac[0],
            ];
            let twice_area_squared = cross.iter().map(|x| x * x).sum::<f64>();
            assert!(twice_area_squared.is_finite() && twice_area_squared > 0.0);
            volume += (a[0] * cross[0] + a[1] * cross[1] + a[2] * cross[2]) / 6.0;
        }
        assert!(
            edges.values().all(|&counts| counts == (1, 1)),
            "surface has an open or inconsistently wound edge"
        );
        let euler = vertices.len() as isize - edges.len() as isize + mesh.triangles.len() as isize;
        (volume, euler)
    }

    fn revolved_base(id: &str, profile_rz: Vec<[f64; 2]>) -> PrimitiveParams {
        PrimitiveParams {
            id: id.into(),
            shape: PrimitiveShape::EllipticRevolve {
                segments: 64,
                profile_rz,
            },
            center_xy_mm: [0.0, 0.0],
            z_min_mm: -1.0,
            width_mm: 4.0,
            depth_mm: 4.0,
            height_mm: 1.0,
            material: Some(0),
        }
    }

    fn skinny_cap() -> Mesh {
        // The actual source cap coordinates from retained base 146 / source
        // cap 1177654. Its short edge is about 0.000353 mm beside a 46 mm edge.
        let bottom = [
            [-35.55723190307617, -17.578777313232422, 3.0],
            [-35.55739974975586, -17.578466415405273, 3.0],
            [-24.837522506713867, 27.65880012512207, 3.0],
        ];
        let mut positions = bottom.to_vec();
        positions.extend(bottom.map(|p| [p[0], p[1], 5.0]));
        let mut triangles = vec![[0, 1, 2], [3, 5, 4]];
        for i in 0..3 {
            let j = (i + 1) % 3;
            triangles.push([j, i, i + 3]);
            triangles.push([j, i + 3, j + 3]);
        }
        let normals = triangles
            .iter()
            .flat_map(|triangle| {
                let points = triangle.map(|i| positions[i as usize]);
                let normal = normals_from_triangle(points).unwrap();
                [normal, normal, normal]
            })
            .collect();
        Mesh {
            id: "actual-cap-sliver-prism".into(),
            positions,
            triangles,
            corner_normals: Some(normals),
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; 8],
        }
    }

    #[test]
    fn exact_revolve_union_accepts_actual_skinny_cap_prism() {
        let source = skinny_cap();
        let primitive = PrimitiveParams {
            id: "actual-revolved-base".into(),
            shape: PrimitiveShape::EllipticRevolve {
                segments: 64,
                profile_rz: vec![
                    [0.35, 0.0],
                    [1.0, 0.0],
                    [1.0, 0.25],
                    [0.8, 0.25],
                    [0.8, 1.0],
                    [0.35, 1.0],
                ],
            },
            center_xy_mm: [0.0, 0.0],
            z_min_mm: 0.0,
            width_mm: 100.0,
            depth_mm: 90.0,
            height_mm: 4.0,
            material: None,
        };
        let result = construct_mesh(
            &source,
            &primitive,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert!(result.report.source_split_faces > 0);
        assert!(result.report.generated_wall_faces > 0);
        assert!(result.report.output_signed_volume_mm3 > 0.0);
        assert!(!result.split_corners.is_empty());
        for trace in &result.split_corners {
            let FaceOrigin::Split { parent } = result.faces[trace.face as usize] else {
                panic!("split trace must name its parent")
            };
            let base = source.triangles[parent as usize].map(|i| source.positions[i as usize]);
            for (corner, &weights) in trace.weights.iter().enumerate() {
                let index = result.mesh.triangles[trace.face as usize][corner] as usize;
                let scale = base.iter().flatten().fold(1.0_f64, |m, &v| m.max(v.abs()));
                assert!(on_parent(
                    &result.mesh.positions[index],
                    base,
                    weights,
                    scale
                ));
            }
        }
    }

    #[test]
    fn maximal_meridian_at_four_segments_fits_primitive_memory_bound() {
        let mut profile = Vec::new();
        for i in 0..64 {
            profile.push([1.0, i as f64 / 63.0]);
        }
        for i in 0..64 {
            profile.push([0.5, (63 - i) as f64 / 63.0]);
        }
        let mut base = revolved_base("maximal-meridian", profile);
        if let PrimitiveShape::EllipticRevolve { segments, .. } = &mut base.shape {
            *segments = 4;
        }
        let faces = primitive_face_count(&base).unwrap();
        assert_eq!(faces, 1024);
        let bound = primitive_allocation_upper_bound(&base, faces).unwrap();
        let mut charged = work();
        let primitive = construct_primitive(&base, 1, &mut charged).unwrap();
        assert_eq!(primitive.mesh.triangles.len(), faces);
        assert!(
            charged.peak_bytes() <= bound,
            "{} > {bound}",
            charged.peak_bytes()
        );
    }

    #[test]
    fn exact_revolved_annulus_attaches_and_keeps_its_open_bore() {
        let src = source();
        let base = revolved_base(
            "annular-pedestal",
            vec![[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]],
        );
        let primitive_faces = primitive_face_count(&base).unwrap();
        assert_eq!(primitive_faces, 512);
        let mut primitive_work = work();
        let _primitive = construct_primitive(&base, 1, &mut primitive_work).unwrap();
        assert!(
            primitive_work.peak_bytes()
                <= primitive_allocation_upper_bound(&base, primitive_faces).unwrap()
        );
        let mut tight = KernelLimits::default();
        tight.max_input_faces = src.triangles.len() + primitive_faces - 1;
        let mut bounded = work();
        let refusal =
            construct_mesh(&src, &base, 1, ConstructOp::Union, &tight, &mut bounded).unwrap_err();
        assert_eq!(
            (refusal.code.as_str(), refusal.field.as_deref()),
            ("edit_budget_exceeded", Some("max_input_faces"))
        );
        assert_eq!(bounded.peak_bytes(), 0);

        let output = construct_mesh(
            &src,
            &base,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        let expected = 1.0 + 32.0 * (std::f64::consts::TAU / 64.0).sin() * 3.0;
        let (actual_volume, euler) = emitted_surface(&output.mesh);
        assert_close(actual_volume, expected);
        assert_close(output.report.output_signed_volume_mm3, expected);
        assert_close(output.report.backend_volume_mm3, expected);
        assert_eq!(euler, 0, "the annular bore must remain open");
        assert_eq!(
            output.report.primitive_input_faces as usize,
            primitive_faces
        );
        assert!(output.report.source_unchanged_faces > 0);
        assert!(output.report.generated_wall_faces > 0);
        assert!(output.report.generated_bottom_faces > 0);
        assert!(!output.generated_face_sources.is_empty());
        assert!(
            output
                .generated_face_sources
                .iter()
                .all(|mapped| (mapped.primitive_face as usize) < primitive_faces)
        );
        exact_rows(&src, &output);
    }

    #[test]
    fn exact_revolved_axis_tip_attaches_with_positive_closed_volume() {
        let src = source();
        // The axis edge closes the meridian; the lower endpoint is a cone tip.
        let base = revolved_base("axis-tip", vec![[0.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
        let primitive_faces = primitive_face_count(&base).unwrap();
        let mut primitive_work = work();
        let _primitive = construct_primitive(&base, 1, &mut primitive_work).unwrap();
        assert!(
            primitive_work.peak_bytes()
                <= primitive_allocation_upper_bound(&base, primitive_faces).unwrap()
        );
        let output = construct_mesh(
            &src,
            &base,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        let expected = 1.0 + (128.0 / 3.0) * (std::f64::consts::TAU / 64.0).sin();
        let (actual_volume, euler) = emitted_surface(&output.mesh);
        assert_close(actual_volume, expected);
        assert_close(output.report.output_signed_volume_mm3, expected);
        assert_close(output.report.backend_volume_mm3, expected);
        assert_eq!(euler, 2);
        assert_eq!(
            output.report.primitive_input_faces as usize,
            primitive_faces
        );
        assert!(output.report.source_unchanged_faces > 0);
        assert!(output.report.generated_wall_faces > 0);
        assert!(!output.generated_face_sources.is_empty());
        assert!(output.generated_face_sources.iter().any(|mapped| {
            mapped.role == GeneratedRole::Wall && (mapped.primitive_face as usize) < primitive_faces
        }));
        assert!(
            output
                .generated_face_sources
                .iter()
                .all(|mapped| (mapped.primitive_face as usize) < primitive_faces)
        );
        exact_rows(&src, &output);
    }

    #[test]
    fn pinched_single_axis_contact_is_refused_before_allocation() {
        let src = source();
        let base = revolved_base("pinched-tip", vec![[0.0, 0.0], [1.0, 1.0], [0.5, 1.0]]);
        let mut bounded = work();
        let refusal = construct_mesh(
            &src,
            &base,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut bounded,
        )
        .unwrap_err();
        assert_eq!(refusal.code, "edit_primitive_invalid");
        assert_eq!(refusal.field.as_deref(), Some("shape.profile_rz"));
        assert_eq!(bounded.peak_bytes(), 0);
    }

    #[test]
    fn exact_union_full_face_attachment_preserves_rows_and_source_properties() {
        let src = source();
        let base = cube("attach", [1.5, 0.5], 0.0, 1.0);
        let result = construct_mesh(
            &src,
            &base,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert_eq!(result.report.engine, "Exact");
        assert_close(result.report.output_signed_volume_mm3, 2.0);
        assert_close(result.report.backend_volume_mm3, 2.0);
        assert!(result.report.source_unchanged_faces > 0);
        assert!(!result.generated_face_sources.is_empty());
        exact_rows(&src, &result);
    }

    #[test]
    fn exact_profiled_base_union_has_analytic_volume_and_face_sources() {
        // A 2 x 2 diamond (four cardinal ellipse segments) has area 2 mm^2.
        // The straight source occupies z=[0,1], hence volume 2 mm^3.
        let mut source_params = cube("diamond-source", [0.0, 0.0], 0.0, 1.0);
        source_params.shape = PrimitiveShape::EllipticCylinder { segments: 4 };
        source_params.width_mm = 2.0;
        source_params.depth_mm = 2.0;
        let src = construct_primitive(&source_params, 1, &mut work())
            .unwrap()
            .mesh;
        let profile = PrimitiveParams {
            id: "waisted-base".into(),
            shape: PrimitiveShape::EllipticProfile {
                segments: 4,
                rings: vec![
                    ProfileRing {
                        height_fraction: 0.0,
                        radial_scale: 1.0,
                    },
                    ProfileRing {
                        height_fraction: 0.5,
                        radial_scale: 0.5,
                    },
                    ProfileRing {
                        height_fraction: 1.0,
                        radial_scale: 1.0,
                    },
                ],
            },
            center_xy_mm: [0.0, 0.0],
            z_min_mm: -1.0,
            width_mm: 2.0,
            depth_mm: 2.0,
            height_mm: 1.0,
            material: Some(0),
        };
        // Three rings yield 2 * 4 * 3 = 24 primitive faces, plus 16 source
        // faces. This must refuse before primitive/backend allocation at 39.
        let mut tight = KernelLimits::default();
        tight.max_input_faces = 39;
        let mut charged = work();
        let failure = construct_mesh(&src, &profile, 1, ConstructOp::Union, &tight, &mut charged)
            .err()
            .expect("profile input count must be precharged");
        assert_eq!(
            (failure.code.as_str(), failure.field.as_deref()),
            ("edit_budget_exceeded", Some("max_input_faces"))
        );
        assert_eq!(charged.resident_bytes(), 0);

        let result = construct_mesh(
            &src,
            &profile,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert_eq!(result.report.engine, "Exact");
        assert_eq!(
            (
                result.report.source_input_faces,
                result.report.primitive_input_faces
            ),
            (16, 24)
        );
        // Each half-height frustum has diamond area 2 and scales 1 -> 1/2
        // (or the reverse): V = 2*(1/2)*(1+1/2+1/4)/3 = 7/12.
        // Source plus two frusta is 2 + 7/6 = 19/6 mm^3.
        assert_close(result.report.output_signed_volume_mm3, 19.0 / 6.0);
        assert_close(result.report.backend_volume_mm3, 19.0 / 6.0);
        let top_faces: Vec<usize> = src
            .triangles
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.iter()
                    .all(|&corner| src.positions[corner as usize][2] == 1.0)
            })
            .map(|(face, _)| face)
            .collect();
        assert_eq!(top_faces.len(), 4);
        for top in top_faces {
            assert!(result.faces.iter().any(|origin|
                matches!(origin, FaceOrigin::Unchanged { parent } if *parent as usize == top)));
        }
        assert!(!result.generated_face_sources.is_empty());
        for generated in &result.generated_face_sources {
            assert!((generated.primitive_face as usize) < 24);
            assert!(matches!(result.faces[generated.output_face as usize],
                FaceOrigin::Generated { role, .. } if role == generated.role));
        }
        assert!(
            result
                .mesh
                .positions
                .iter()
                .any(|p| (p[2] + 0.5).abs() < 1e-12 && (p[0].abs() - 0.5).abs() < 1e-12)
        );
    }

    #[test]
    fn exact_concave_l_prism_attaches_with_analytic_volume_and_lineage() {
        let src = source(); // Closed [0,1]^3 box with authored corner attributes.
        let base = PrimitiveParams {
            id: "concave-l-base".into(),
            shape: PrimitiveShape::PolygonPrism {
                outline_uv: vec![
                    [0.0, 0.0],
                    [1.0, 0.0],
                    [1.0, 1.0 / 3.0],
                    [1.0 / 3.0, 1.0 / 3.0],
                    [1.0 / 3.0, 1.0],
                    [0.0, 1.0],
                ],
                holes: vec![],
                min_wall_mm: None,
            },
            center_xy_mm: [1.5, 1.5],
            z_min_mm: -1.0,
            width_mm: 3.0,
            depth_mm: 3.0,
            height_mm: 1.0,
            material: Some(0),
        };
        // Six outline vertices require 4*n-4 = 20 input triangles. The
        // source box has 16, so a limit of 35 must refuse before allocation.
        assert_eq!(src.triangles.len(), 16);
        let mut tight = KernelLimits::default();
        tight.max_input_faces = 35;
        let mut bounded = work();
        let refusal = construct_mesh(&src, &base, 1, ConstructOp::Union, &tight, &mut bounded)
            .err()
            .expect("outline faces must be counted before allocating");
        assert_eq!(
            (refusal.code.as_str(), refusal.field.as_deref()),
            ("edit_budget_exceeded", Some("max_input_faces"))
        );
        assert_eq!(bounded.peak_bytes(), 0);

        let output = construct_mesh(
            &src,
            &base,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert_eq!(output.report.engine, "Exact");
        assert_eq!(
            (
                output.report.source_input_faces,
                output.report.primitive_input_faces
            ),
            (16, 20)
        );
        // The L occupies a 3x3 square less a 2x2 corner: area 5 mm^2.
        // Its height is 1 mm, and it contacts the unit cube's whole bottom
        // face at z=0. Their union therefore encloses 5+1=6 mm^3.
        assert_close(output.report.backend_volume_mm3, 6.0);
        assert_close(output.report.output_signed_volume_mm3, 6.0);
        let top_faces: Vec<usize> = src
            .triangles
            .iter()
            .enumerate()
            .filter(|(_, face)| face.iter().all(|&i| src.positions[i as usize][2] == 1.0))
            .map(|(face, _)| face)
            .collect();
        assert_eq!(top_faces.len(), 4);
        for parent in top_faces {
            assert!(output.faces.iter().any(|origin|
                matches!(origin, FaceOrigin::Unchanged { parent: source } if *source as usize == parent)));
        }
        assert!(!output.generated_face_sources.is_empty());
        assert!(
            output
                .generated_face_sources
                .iter()
                .all(|source| source.primitive_face < 20)
        );
        exact_rows(&src, &output);
    }

    #[test]
    fn exact_export_run_tangent_and_capacity_accounting_uses_real_backend() {
        let mut src = source();
        src.corner_uv0 = None;
        src.corner_colours = None;
        let base = cube("attach", [1.5, 0.5], 0.0, 1.0);
        let mut work = work();
        let primitive = construct_primitive(&base, 1, &mut work).unwrap();
        let layout = Layout::for_source(&src);
        let mut meter = Meter::new(&KernelLimits::default()).unwrap();
        let id = Manifold::reserve_ids(2);
        let a_gl = mesh_gl(&src, id, layout, &mut meter, &mut work).unwrap();
        let a = Manifold::from_mesh_gl64(&a_gl.mesh);
        drop(a_gl.mesh);
        meter.release(&mut work, a_gl.charged);
        let b_gl = mesh_gl(&primitive.mesh, id + 1, layout, &mut meter, &mut work).unwrap();
        let b = Manifold::from_mesh_gl64(&b_gl.mesh);
        drop(b_gl.mesh);
        meter.release(&mut work, b_gl.charged);
        assert_eq!(a.status(), Error::NoError);
        assert_eq!(b.status(), Error::NoError);
        let result = a.boolean_with_engine(&b, OpType::Add, BooleanEngine::Exact);
        assert_eq!(result.status(), Error::NoError);
        let faces = result.num_tri();
        let runs = gl_run_bound(&result, faces, &mut work).unwrap();
        assert_eq!(result.as_impl().halfedge_tangent.len(), 0);
        let estimate = gl_output_bytes(
            faces,
            layout,
            0,
            runs,
            result.as_impl().mesh_relation.original_id < 0,
        )
        .unwrap();
        let exported = result.get_mesh_gl64(-1);
        assert!(exported.run_original_id.len() <= runs);
        assert!(exported.halfedge_tangent.is_empty());
        assert!(gl_capacity_bytes(&exported).unwrap() >= exported.vert_properties.len() as u64 * 8);
        assert!(estimate < faces as u64 * 500);
        assert_eq!(exported.face_id.len(), faces);
    }

    #[test]
    fn freeing_import_buffers_before_export_admits_real_union_under_old_rejecting_cap() {
        let mut src = source();
        src.corner_uv0 = None;
        src.corner_colours = None;
        let base = cube("attach", [1.5, 0.5], 0.0, 1.0);
        let first = construct_mesh(
            &src,
            &base,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert_close(first.report.output_signed_volume_mm3, 2.0);
        let cap = first.report.peak_admitted_bytes;
        // The former reservation kept both input MeshGL64 arrays live and
        // charged 500 bytes/output face for this nine-property fixture.
        let old_required =
            ((src.triangles.len() + 16) as u64) * 296 + first.report.output_faces * 500;
        assert!(
            old_required > cap,
            "old admission {old_required} must exceed observed cap {cap}"
        );
        let mut limits = KernelLimits::default();
        limits.max_bytes = cap;
        let again =
            construct_mesh(&src, &base, 1, ConstructOp::Union, &limits, &mut work()).unwrap();
        assert_eq!(again.mesh, first.mesh);
        assert_eq!(again.faces, first.faces);
        assert_eq!(again.split_corners, first.split_corners);
        assert_eq!(again.generated_face_sources, first.generated_face_sources);
        assert_close(again.report.output_signed_volume_mm3, 2.0);
    }

    #[test]
    fn cavity_and_intersection_have_independent_volumes_and_split_traces() {
        let src = source();
        let cavity = cube("cavity", [0.5, 0.5], 0.25, 0.5);
        let result = construct_mesh(
            &src,
            &cavity,
            1,
            ConstructOp::Difference,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert_close(result.report.output_signed_volume_mm3, 0.875);
        assert_close(result.report.backend_volume_mm3, 0.875);
        assert!(
            result.report.generated_cap_faces
                + result.report.generated_wall_faces
                + result.report.generated_bottom_faces
                > 0
        );
        exact_rows(&src, &result);
        let overlap = cube("overlap", [1.0, 0.5], 0.0, 1.0);
        let intersect = construct_mesh(
            &src,
            &overlap,
            1,
            ConstructOp::Intersection,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert_close(intersect.report.output_signed_volume_mm3, 0.5);
        assert_close(intersect.report.backend_volume_mm3, 0.5);
        assert!(!intersect.split_corners.is_empty());
        exact_rows(&src, &intersect);
    }

    #[test]
    fn overlapping_union_preserves_zero_advisory_stl_normals_on_source_faces() {
        let mut src = source();
        src.corner_normals.as_mut().unwrap().fill([0.0; 3]);
        let overlap = cube("overlap", [1.0, 0.5], 0.0, 1.0);
        let result = construct_mesh(
            &src,
            &overlap,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert_close(result.report.output_signed_volume_mm3, 1.5);
        assert!(result.report.source_split_faces > 0);
        exact_rows(&src, &result);
        let normals = result.mesh.corner_normals.as_ref().unwrap();
        for (face, origin) in result.faces.iter().enumerate() {
            if matches!(
                origin,
                FaceOrigin::Split { .. } | FaceOrigin::Unchanged { .. }
            ) {
                assert_eq!(&normals[3 * face..3 * face + 3], &[[0.0; 3]; 3]);
            } else {
                for n in &normals[3 * face..3 * face + 3] {
                    assert_close(n.iter().map(|v| v * v).sum::<f64>(), 1.0);
                }
            }
        }
    }

    #[test]
    fn overlapping_union_preserves_nonunit_original_normals_and_normalizes_new_corners() {
        let mut src = source();
        // Both coordinates are exactly representable as f32 STL facet data.
        // The authored length is 1.25, so normalizing an original corner is
        // observably wrong even at the lineage attribute tolerance.
        let authored = [0.75_f32 as f64, 1.0_f32 as f64, 0.0];
        src.corner_normals.as_mut().unwrap().fill(authored);
        let result = construct_mesh(
            &src,
            &cube("overlap", [1.0, 0.5], 0.0, 1.0),
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert!(result.report.source_split_faces > 0);
        exact_rows(&src, &result);
        let normals = result.mesh.corner_normals.as_ref().unwrap();
        let mut original_corners = 0;
        let mut interpolated_corners = 0;
        for trace in &result.split_corners {
            let FaceOrigin::Split { parent } = result.faces[trace.face as usize] else {
                panic!("split trace must name a source face");
            };
            for c in 0..3 {
                let actual = normals[3 * trace.face as usize + c];
                if trace.weights[c].iter().any(|&w| w == 1.0) {
                    let source_rows = src.corner_normals.as_ref().unwrap();
                    let weights = trace.weights[c];
                    let expected = std::array::from_fn::<_, 3, _>(|k| {
                        source_rows[3 * parent as usize][k] * weights[0]
                            + source_rows[3 * parent as usize + 1][k] * weights[1]
                            + source_rows[3 * parent as usize + 2][k] * weights[2]
                    });
                    assert_eq!(
                        actual, expected,
                        "original corner must retain the unnormalized weighted STL normal"
                    );
                    original_corners += 1;
                } else {
                    for (got, want) in actual.into_iter().zip([0.6, 0.8, 0.0]) {
                        assert_close(got, want);
                    }
                    interpolated_corners += 1;
                }
            }
        }
        assert!(
            original_corners > 0,
            "backend must exercise an original corner"
        );
        assert!(
            interpolated_corners > 0,
            "backend must exercise an interpolated corner"
        );
    }

    #[test]
    fn overlapping_union_keeps_located_split_and_generated_relations() {
        let src = source();
        let overlap = cube("overlap", [1.0, 0.5], 0.0, 1.0);
        let result = construct_mesh(
            &src,
            &overlap,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap();
        assert_close(result.report.output_signed_volume_mm3, 1.5);
        assert_close(result.report.backend_volume_mm3, 1.5);
        assert!(result.report.source_split_faces > 0);
        assert!(result.report.source_removed_faces > 0);
        exact_rows(&src, &result);
    }

    #[test]
    fn invalid_operand_is_refused_before_boolean_and_source_erasure_is_not_success() {
        let mut open = source();
        open.triangles.pop();
        open.face_materials.pop();
        open.corner_normals
            .as_mut()
            .unwrap()
            .truncate(open.triangles.len() * 3);
        open.corner_uv0
            .as_mut()
            .unwrap()
            .truncate(open.triangles.len() * 3);
        open.corner_colours
            .as_mut()
            .unwrap()
            .truncate(open.triangles.len() * 3);
        let err = construct_mesh(
            &open,
            &cube("b", [1.5, 0.5], 0., 1.),
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap_err();
        assert_eq!(err.code, "edit_construct_invalid_operand");
        assert_eq!(err.field.as_deref(), Some("source"));
        assert!(err.message.contains("Boolean was not invoked"));
        let src = source();
        let enclosing = cube("enclosing", [0.5, 0.5], -1., 3.);
        let err = construct_mesh(
            &src,
            &enclosing,
            1,
            ConstructOp::Difference,
            &KernelLimits::default(),
            &mut work(),
        )
        .unwrap_err();
        assert_eq!(err.code, "edit_construct_empty");
    }

    #[test]
    fn cancellation_and_output_limit_refuse_without_success() {
        let src = source();
        let base = cube("b", [1.0, 0.5], 0., 1.);
        let cancellation = Arc::new(AtomicBool::new(false));
        let edit_limits = EditLimits {
            cancellation: Some(cancellation.clone()),
            ..EditLimits::default()
        };
        let mut cancelled = Work::new(&edit_limits).unwrap();
        cancellation.store(true, std::sync::atomic::Ordering::Relaxed);
        let error = construct_mesh(
            &src,
            &base,
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut cancelled,
        )
        .unwrap_err();
        assert_eq!(error.code, "edit_cancelled");
        let mut limits = KernelLimits::default();
        limits.max_output_faces = 1;
        let err =
            construct_mesh(&src, &base, 1, ConstructOp::Union, &limits, &mut work()).unwrap_err();
        assert_eq!(err.code, "edit_budget_exceeded");
        assert_eq!(err.field.as_deref(), Some("max_output_faces"));
        let mut limits = KernelLimits::default();
        limits.max_input_faces = src.triangles.len();
        let err =
            construct_mesh(&src, &base, 1, ConstructOp::Union, &limits, &mut work()).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("max_input_faces"));
    }
}

#[cfg(test)]
#[path = "construct_relation_tests.rs"]
mod construct_relation_tests;
