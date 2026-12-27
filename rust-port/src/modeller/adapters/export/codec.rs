//! Bounded geometric interchange for checked native exports. Publication and
//! manufacturing qualification belong to the caller.
use crate::{
    evidence,
    modeller::mesh::{ModelAsset, ModelError, ModelResult},
};
use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt::Write as FmtWrite,
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const CORE_NS: &str = "http://schemas.microsoft.com/3dmanufacturing/core/2015/02";
/// 3MF core specification 1.3 triangle sets: named sets of triangle indices in one mesh.
pub const TRIANGLE_SETS_NS: &str = "http://schemas.microsoft.com/3dmanufacturing/trianglesets/2021/07";

/// One named 3MF triangle set over the exporter's triangle order, as half-open runs. The bound
/// `feature-map.json` stays authoritative; the set carries the feature name into the 3MF.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TriangleSet {
    pub name: String,
    pub identifier: String,
    pub runs: Vec<[u64; 2]>,
}
const MODEL_PART: &str = "3D/3dmodel.model";
const TYPES_PART: &str = "[Content_Types].xml";
const RELS_PART: &str = "_rels/.rels";
const TYPES_XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"model\" ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/></Types>";
const RELS_XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Target=\"/3D/3dmodel.model\" Id=\"rel-1\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/></Relationships>";
const MAX_XML_EVENT_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodecFormat {
    #[serde(rename = "stl")]
    BinaryStl,
    #[serde(rename = "3mf")]
    Plain3mf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CodecLimits {
    pub max_objects: usize,
    pub max_triangles: usize,
    pub max_vertices: usize,
    pub max_output_bytes: u64,
    pub max_input_bytes: u64,
    pub max_decoded_bytes: u64,
    pub max_xml_bytes: u64,
    pub max_elapsed_ms: u64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}
impl Default for CodecLimits {
    fn default() -> Self {
        Self {
            max_objects: 10_000,
            max_triangles: 5_000_000,
            max_vertices: 15_000_000,
            max_output_bytes: 512 * 1024 * 1024,
            max_input_bytes: 512 * 1024 * 1024,
            max_decoded_bytes: 1024 * 1024 * 1024,
            max_xml_bytes: 512 * 1024 * 1024,
            max_elapsed_ms: 120_000,
            cancellation: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ObjectFaceRange {
    pub object: usize,
    pub mesh: usize,
    pub first_face: u64,
    pub face_count: u64,
    /// Always false in this first codec: source corner order is retained, even
    /// for a reflected instance that FM04 classifies as world-inverted.
    pub winding_reversed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AttributeLoss {
    pub corner_normals: u64,
    pub corner_uv0: u64,
    pub corner_colours: u64,
    pub face_material_assignments: u64,
    pub material_definitions: u64,
    pub textures: u64,
    pub texture_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct StlQuantization {
    pub max_coordinate_error_mm: f64,
    pub max_position_error_mm: f64,
    pub changed_coordinates: u64,
    pub scope: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct CodecWriteReport {
    /// Named triangle sets written into a 3MF (count and total referenced triangles).
    pub triangle_sets: u64,
    pub triangle_set_faces: u64,
    pub format: CodecFormat,
    pub bytes_written: u64,
    pub triangle_count: u64,
    pub vertex_count: u64,
    pub object_ranges: Vec<ObjectFaceRange>,
    pub bounds_mm: [[f64; 3]; 2],
    pub geometry_sha256: String,
    pub stl_quantization: Option<StlQuantization>,
    pub losses: AttributeLoss,
    pub frame: &'static str,
}

#[derive(Debug)]
pub struct ReopenedExport {
    pub format: CodecFormat,
    pub bytes_sha256: String,
    pub geometry_sha256: String,
    pub bounds_mm: [[f64; 3]; 2],
    pub triangles: Vec<[[f64; 3]; 3]>,
    /// 3MF triangle sets read back from the file (empty for STL).
    pub triangle_sets: Vec<TriangleSet>,
}

fn err(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "Correct the located export input or supply explicit sufficient codec limits; a partial staging file is not publishable.".into();
    e
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    err("model_export_invalid", field, message, 2)
}
fn budget(field: &str, message: impl Into<String>) -> ModelError {
    err("model_export_budget", field, message, 2)
}
fn corrupt(field: &str, message: impl Into<String>) -> ModelError {
    err("model_export_corrupt", field, message, 5)
}
fn io_error(message: impl Into<String>) -> ModelError {
    err("model_export_io", "output", message, 4)
}

struct Guard<'a> {
    limits: &'a CodecLimits,
    started: Instant,
}
impl<'a> Guard<'a> {
    fn new(limits: &'a CodecLimits) -> ModelResult<Self> {
        for (field, value) in [
            ("limits.max_objects", limits.max_objects as u64),
            ("limits.max_triangles", limits.max_triangles as u64),
            ("limits.max_vertices", limits.max_vertices as u64),
            ("limits.max_output_bytes", limits.max_output_bytes),
            ("limits.max_input_bytes", limits.max_input_bytes),
            ("limits.max_decoded_bytes", limits.max_decoded_bytes),
            ("limits.max_xml_bytes", limits.max_xml_bytes),
            ("limits.max_elapsed_ms", limits.max_elapsed_ms),
        ] {
            if value == 0 {
                return Err(invalid(field, "Limit must be positive"));
            }
        }
        for (field, value) in [
            ("limits.max_input_bytes", limits.max_input_bytes),
            ("limits.max_decoded_bytes", limits.max_decoded_bytes),
            ("limits.max_xml_bytes", limits.max_xml_bytes),
        ] {
            if value > isize::MAX as u64 {
                return Err(invalid(field, "Limit exceeds addressable allocation"));
            }
        }
        let guard = Self {
            limits,
            started: Instant::now(),
        };
        guard.check()?;
        Ok(guard)
    }
    fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(err(
                "model_export_cancelled",
                "cancellation",
                "Codec operation cancelled",
                130,
            ));
        }
        if self.started.elapsed() >= Duration::from_millis(self.limits.max_elapsed_ms) {
            return Err(budget("limits.max_elapsed_ms", "Codec deadline exceeded"));
        }
        Ok(())
    }
}

fn checked_bytes(count: usize, width: usize, field: &str) -> ModelResult<u64> {
    count
        .checked_mul(width)
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| budget(field, "Byte count is not representable"))
}
fn det(m: &[[f64; 4]; 4]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}
fn transform(m: &[[f64; 4]; 4], p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|k| a[k] - b[k])
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn unit_normal(triangle: [[f64; 3]; 3], field: &str) -> ModelResult<[f64; 3]> {
    if triangle.iter().flatten().any(|n| !n.is_finite()) {
        return Err(invalid(field, "Nonfinite triangle coordinate"));
    }
    let a = sub(triangle[1], triangle[0]);
    let b = sub(triangle[2], triangle[0]);
    let scale = a
        .iter()
        .chain(b.iter())
        .map(|n| n.abs())
        .fold(0.0, f64::max);
    if !scale.is_finite() || scale == 0.0 {
        return Err(invalid(field, "Degenerate triangle"));
    }
    let n = cross(a.map(|v| v / scale), b.map(|v| v / scale));
    let length = n.iter().map(|v| v * v).sum::<f64>().sqrt();
    if !length.is_finite() || length == 0.0 {
        return Err(invalid(field, "Degenerate or unrepresentable triangle"));
    }
    Ok(n.map(|v| v / length))
}
fn bounds(triangles: impl IntoIterator<Item = [[f64; 3]; 3]>) -> [[f64; 3]; 2] {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for t in triangles {
        for p in t {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
    }
    [lo, hi]
}
fn update_hash(hasher: &mut Sha256, triangle: [[f64; 3]; 3]) {
    for p in triangle {
        for v in p {
            hasher.update(v.to_le_bytes());
        }
    }
}
fn hash_hex(hasher: Sha256) -> String {
    evidence::hex_lower(&hasher.finalize())
}

fn face_count(
    asset: &ModelAsset,
    guard: &Guard<'_>,
) -> ModelResult<(Vec<ObjectFaceRange>, usize, AttributeLoss)> {
    if asset.objects.is_empty() || asset.objects.len() > guard.limits.max_objects {
        return Err(budget(
            "limits.max_objects",
            "Export requires 1..=max_objects objects",
        ));
    }
    let mut ranges = Vec::new();
    ranges
        .try_reserve_exact(asset.objects.len())
        .map_err(|_| budget("limits.max_objects", "Cannot reserve object ranges"))?;
    let mut count = 0usize;
    let mut loss = AttributeLoss {
        material_definitions: asset.materials.len() as u64,
        textures: asset.textures.len() as u64,
        ..AttributeLoss::default()
    };
    for texture in &asset.textures {
        loss.texture_bytes = loss
            .texture_bytes
            .checked_add(texture.bytes.len() as u64)
            .ok_or_else(|| budget("limits.max_decoded_bytes", "Texture inventory overflow"))?;
    }
    for (oi, object) in asset.objects.iter().enumerate() {
        if oi & 255 == 0 {
            guard.check()?;
        }
        let mesh = asset
            .meshes
            .get(object.mesh)
            .ok_or_else(|| invalid(&format!("objects[{oi}].mesh"), "Missing mesh"))?;
        if object.transform.iter().flatten().any(|v| !v.is_finite())
            || object.transform[3] != [0., 0., 0., 1.]
        {
            return Err(invalid(
                &format!("objects[{oi}].transform"),
                "Expected finite affine transform",
            ));
        }
        let determinant = det(&object.transform);
        if !determinant.is_finite() || determinant == 0.0 {
            return Err(invalid(
                &format!("objects[{oi}].transform"),
                "Singular or unrepresentable transform",
            ));
        }
        if mesh.face_materials.len() != mesh.triangles.len() {
            return Err(invalid(
                &format!("meshes[{}].face_materials", object.mesh),
                "Face material table length differs from triangle count",
            ));
        }
        let corners = mesh
            .triangles
            .len()
            .checked_mul(3)
            .ok_or_else(|| budget("limits.max_triangles", "Corner count overflow"))?;
        for (field, values) in [
            ("corner_normals", mesh.corner_normals.as_ref().map(Vec::len)),
            ("corner_uv0", mesh.corner_uv0.as_ref().map(Vec::len)),
            ("corner_colours", mesh.corner_colours.as_ref().map(Vec::len)),
        ] {
            if values.is_some_and(|n| n != corners) {
                return Err(invalid(
                    &format!("meshes[{}].{field}", object.mesh),
                    "Corner table length differs from 3*face count",
                ));
            }
        }
        loss.corner_normals = loss
            .corner_normals
            .checked_add(mesh.corner_normals.as_ref().map_or(0, |v| v.len() as u64))
            .ok_or_else(|| budget("limits.max_triangles", "Normal loss inventory overflow"))?;
        loss.corner_uv0 = loss
            .corner_uv0
            .checked_add(mesh.corner_uv0.as_ref().map_or(0, |v| v.len() as u64))
            .ok_or_else(|| budget("limits.max_triangles", "UV loss inventory overflow"))?;
        loss.corner_colours = loss
            .corner_colours
            .checked_add(mesh.corner_colours.as_ref().map_or(0, |v| v.len() as u64))
            .ok_or_else(|| budget("limits.max_triangles", "Colour loss inventory overflow"))?;
        loss.face_material_assignments = loss
            .face_material_assignments
            .checked_add(mesh.face_materials.iter().filter(|m| m.is_some()).count() as u64)
            .ok_or_else(|| budget("limits.max_triangles", "Material loss inventory overflow"))?;
        let first = count;
        count = count
            .checked_add(mesh.triangles.len())
            .ok_or_else(|| budget("limits.max_triangles", "Triangle count overflow"))?;
        if count > guard.limits.max_triangles {
            return Err(budget(
                "limits.max_triangles",
                "Flattened triangle count exceeds limit",
            ));
        }
        ranges.push(ObjectFaceRange {
            object: oi,
            mesh: object.mesh,
            first_face: first as u64,
            face_count: mesh.triangles.len() as u64,
            winding_reversed: false,
        });
    }
    if count == 0 {
        return Err(invalid("triangles", "Cannot export an empty model"));
    }
    Ok((ranges, count, loss))
}

fn world_face(
    asset: &ModelAsset,
    range: &ObjectFaceRange,
    fi: usize,
) -> ModelResult<[[f64; 3]; 3]> {
    let object = &asset.objects[range.object];
    let mesh = &asset.meshes[range.mesh];
    let indices = mesh.triangles[fi];
    let mut out = [[0.0; 3]; 3];
    for corner in 0..3 {
        let p = *mesh
            .positions
            .get(indices[corner] as usize)
            .ok_or_else(|| {
                invalid(
                    &format!("meshes[{}].triangles[{fi}]", range.mesh),
                    "Vertex index outside position table",
                )
            })?;
        if p.iter().any(|v| !v.is_finite()) {
            return Err(invalid(
                &format!("meshes[{}].positions", range.mesh),
                "Nonfinite source coordinate",
            ));
        }
        out[corner] = transform(&object.transform, p);
    }
    unit_normal(out, "world_face")
        .map_err(|e| invalid(&format!("objects[{}].face[{fi}]", range.object), e.message))?;
    Ok(out)
}

struct BoundedWriter<'a, W: Write + Seek> {
    inner: &'a mut W,
    position: u64,
    high: u64,
    limit: u64,
    hit_limit: Arc<AtomicBool>,
}
impl<W: Write + Seek> Write for BoundedWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let wanted = self.position.checked_add(buf.len() as u64);
        if wanted.is_none_or(|n| n > self.limit) {
            self.hit_limit.store(true, Ordering::Relaxed);
            return Err(io::Error::other("codec output byte limit exceeded"));
        }
        let written = self.inner.write(buf)?;
        self.position += written as u64;
        self.high = self.high.max(self.position);
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
impl<W: Write + Seek> Seek for BoundedWriter<'_, W> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let position = self.inner.seek(pos)?;
        if position > self.limit {
            self.hit_limit.store(true, Ordering::Relaxed);
            return Err(io::Error::other("codec output seek limit exceeded"));
        }
        self.position = position;
        Ok(position)
    }
}
fn write_failure(error: impl std::fmt::Display, hit: &AtomicBool) -> ModelError {
    if hit.load(Ordering::Relaxed) {
        budget(
            "limits.max_output_bytes",
            "Export output exceeds byte limit",
        )
    } else {
        io_error(error.to_string())
    }
}

fn stl_triangle(
    world: [[f64; 3]; 3],
    quant: &mut StlQuantization,
    object: usize,
    face: usize,
) -> ModelResult<([[f32; 3]; 3], [f32; 3], [[f64; 3]; 3])> {
    let located = || format!("objects[{object}].faces[{face}]");
    let mut out = [[0.0_f32; 3]; 3];
    let mut decoded = [[0.0; 3]; 3];
    for c in 0..3 {
        for k in 0..3 {
            let v = world[c][k] as f32;
            if !v.is_finite() {
                return Err(invalid(
                    &located(),
                    "World coordinate is not representable as finite STL f32",
                ));
            }
            out[c][k] = v;
            decoded[c][k] = f64::from(v);
            let error = (world[c][k] - decoded[c][k]).abs();
            quant.max_coordinate_error_mm = quant.max_coordinate_error_mm.max(error);
            quant.changed_coordinates += u64::from(error != 0.0);
        }
    }
    for c in 0..3 {
        let delta = sub(world[c], decoded[c]);
        let scale = delta.iter().map(|v| v.abs()).fold(0.0, f64::max);
        let distance = if scale == 0.0 {
            0.0
        } else {
            scale
                * delta
                    .iter()
                    .map(|v| (v / scale).powi(2))
                    .sum::<f64>()
                    .sqrt()
        };
        if !distance.is_finite() {
            return Err(invalid(
                &located(),
                "STL quantization error is unrepresentable",
            ));
        }
        quant.max_position_error_mm = quant.max_position_error_mm.max(distance);
    }
    let original =
        unit_normal(world, "stl.triangle").map_err(|e| invalid(&located(), e.message))?;
    let encoded =
        unit_normal(decoded, "stl.triangle").map_err(|e| invalid(&located(), e.message))?;
    if original
        .iter()
        .zip(encoded.iter())
        .map(|(a, b)| a * b)
        .sum::<f64>()
        <= 0.0
    {
        return Err(invalid(
            &located(),
            "STL quantization reversed triangle winding",
        ));
    }
    let normal = encoded.map(|v| v as f32);
    if normal.iter().any(|v| !v.is_finite()) {
        return Err(invalid(&located(), "STL normal is unrepresentable"));
    }
    Ok((out, normal, decoded))
}

fn emit_stl<W: Write + Seek>(
    asset: &ModelAsset,
    ranges: &[ObjectFaceRange],
    count: usize,
    sink: &mut BoundedWriter<'_, W>,
    guard: &Guard<'_>,
) -> ModelResult<([[f64; 3]; 2], String, StlQuantization)> {
    if count > u32::MAX as usize {
        return Err(budget(
            "limits.max_triangles",
            "STL facet count exceeds u32",
        ));
    }
    let mut header = [0u8; 80];
    let label = b"3dp native monochrome STL";
    header[..label.len()].copy_from_slice(label);
    sink.write_all(&header)
        .map_err(|e| write_failure(e, &sink.hit_limit))?;
    sink.write_all(&(count as u32).to_le_bytes())
        .map_err(|e| write_failure(e, &sink.hit_limit))?;
    let mut hash = Sha256::new();
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut quant = StlQuantization {
        scope: "maximum absolute world-mm coordinate and vertex error after f64-to-f32 output quantization; not a certified shape/Hausdorff bound",
        ..StlQuantization::default()
    };
    for range in ranges {
        for fi in 0..range.face_count as usize {
            if fi & 4095 == 0 {
                guard.check()?;
            }
            let world = world_face(asset, range, fi)?;
            let (corners, normal, decoded) = stl_triangle(world, &mut quant, range.object, fi)?;
            let mut record = [0u8; 50];
            for (i, v) in normal
                .into_iter()
                .chain(corners.into_iter().flatten())
                .enumerate()
            {
                record[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            sink.write_all(&record)
                .map_err(|e| write_failure(e, &sink.hit_limit))?;
            update_hash(&mut hash, decoded);
            for p in decoded {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
    }
    guard.check()?;
    Ok(([lo, hi], hash_hex(hash), quant))
}

fn write_xml<W: Write>(
    out: &mut W,
    text: &str,
    used: &mut u64,
    guard: &Guard<'_>,
    hit: &AtomicBool,
) -> ModelResult<()> {
    *used = used
        .checked_add(text.len() as u64)
        .ok_or_else(|| budget("limits.max_xml_bytes", "XML byte count overflow"))?;
    if *used > guard.limits.max_xml_bytes {
        return Err(budget(
            "limits.max_xml_bytes",
            "3MF model XML exceeds limit",
        ));
    }
    out.write_all(text.as_bytes())
        .map_err(|e| write_failure(e, hit))
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Sorted, disjoint, non-adjacent, nonempty half-open runs inside `count` triangles.
fn canonical_runs(runs: &[[u64; 2]], count: u64) -> bool {
    runs.iter().all(|r| r[0] < r[1] && r[1] <= count)
        && runs.windows(2).all(|w| w[0][1] < w[1][0])
}

fn emit_3mf<W: Write + Seek>(
    asset: &ModelAsset,
    ranges: &[ObjectFaceRange],
    count: usize,
    sink: BoundedWriter<'_, W>,
    guard: &Guard<'_>,
    sets: &[TriangleSet],
) -> ModelResult<([[f64; 3]; 2], String, u64, usize)> {
    for set in sets {
        if set.name.is_empty()
            || set.name.chars().any(char::is_control)
            || set.identifier.is_empty()
            || set.identifier.chars().any(char::is_control)
            || set.runs.is_empty()
            || !canonical_runs(&set.runs, count as u64)
        {
            return Err(invalid(
                "triangle_sets",
                "Triangle sets need a printable name and identifier and canonical runs inside the export",
            ));
        }
    }
    // The 3MF core defines edges by vertex *index*. STL-imported meshes can
    // repeat their local coordinates, so indexing by original position index
    // would still turn a closed shell into an open soup. Weld equal world
    // positions within each object, retaining every original face and corner.
    let triangle_bytes = checked_bytes(
        count,
        2 * std::mem::size_of::<[u32; 3]>(),
        "limits.max_decoded_bytes",
    )?;
    if triangle_bytes > guard.limits.max_decoded_bytes {
        return Err(budget(
            "limits.max_decoded_bytes",
            "3MF index table exceeds decoded-byte limit",
        ));
    }
    let mut vertices = Vec::<[f64; 3]>::new();
    let mut triangles = Vec::<[u32; 3]>::new();
    triangles.try_reserve_exact(count).map_err(|_| {
        budget(
            "limits.max_decoded_bytes",
            "Cannot reserve 3MF triangle indices",
        )
    })?;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut hash = Sha256::new();
    for range in ranges {
        let mut object_vertices = HashMap::<[u64; 3], u32>::new();
        for fi in 0..range.face_count as usize {
            if fi & 4095 == 0 {
                guard.check()?;
            }
            let world = world_face(asset, range, fi)?;
            let mut canonical = [[0.0; 3]; 3];
            let mut indices = [0_u32; 3];
            for corner in 0..3 {
                // Signed zero is the same geometric world position. Write and
                // hash the canonical value so the reopened face hash agrees.
                let p = world[corner].map(|v| if v == 0.0 { 0.0 } else { v });
                canonical[corner] = p;
                let key = p.map(f64::to_bits);
                indices[corner] = if let Some(&index) = object_vertices.get(&key) {
                    index
                } else {
                    if vertices.len() >= guard.limits.max_vertices
                        || vertices.len() >= u32::MAX as usize
                    {
                        return Err(budget(
                            "limits.max_vertices",
                            "3MF unique world vertex count exceeds limit",
                        ));
                    }
                    let next = vertices.len() + 1;
                    // Vec growth and hash-table spare buckets are charged;
                    // the map is released at each object boundary.
                    let admitted = triangle_bytes
                        .checked_add(checked_bytes(next, 48, "limits.max_decoded_bytes")?)
                        .and_then(|n| {
                            n.checked_add((object_vertices.len() as u64 + 1).checked_mul(160)?)
                        })
                        .ok_or_else(|| {
                            budget(
                                "limits.max_decoded_bytes",
                                "3MF indexing allocation overflow",
                            )
                        })?;
                    if admitted > guard.limits.max_decoded_bytes {
                        return Err(budget(
                            "limits.max_decoded_bytes",
                            "3MF indexing allocation exceeds limit",
                        ));
                    }
                    vertices.try_reserve(1).map_err(|_| {
                        budget(
                            "limits.max_decoded_bytes",
                            "Cannot reserve unique 3MF vertex",
                        )
                    })?;
                    object_vertices.try_reserve(1).map_err(|_| {
                        budget(
                            "limits.max_decoded_bytes",
                            "Cannot reserve 3MF position index",
                        )
                    })?;
                    let index = vertices.len() as u32;
                    vertices.push(p);
                    object_vertices.insert(key, index);
                    index
                };
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
            triangles.push(indices);
            update_hash(&mut hash, canonical);
        }
    }
    guard.check()?;
    let hit = sink.hit_limit.clone();
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut archive = zip::ZipWriter::new(sink);
    for (name, content) in [(TYPES_PART, TYPES_XML), (RELS_PART, RELS_XML)] {
        archive
            .start_file(name, options)
            .map_err(|e| write_failure(e, &hit))?;
        archive
            .write_all(content.as_bytes())
            .map_err(|e| write_failure(e, &hit))?;
    }
    archive
        .start_file(MODEL_PART, options)
        .map_err(|e| write_failure(e, &hit))?;
    let mut xml_bytes = 0u64;
    write_xml(
        &mut archive,
        &format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><model unit=\"millimeter\" xmlns=\"{CORE_NS}\"{}><resources><object id=\"1\" type=\"model\"><mesh><vertices>",
            if sets.is_empty() { String::new() } else { format!(" xmlns:t=\"{TRIANGLE_SETS_NS}\"") }
        ),
        &mut xml_bytes,
        guard,
        &hit,
    )?;
    let mut line = String::with_capacity(512);
    for (i, p) in vertices.iter().enumerate() {
        if i & 4095 == 0 {
            guard.check()?;
        }
        line.clear();
        write!(
            &mut line,
            "<vertex x=\"{}\" y=\"{}\" z=\"{}\"/>",
            p[0], p[1], p[2]
        )
        .expect("writing to String cannot fail");
        write_xml(&mut archive, &line, &mut xml_bytes, guard, &hit)?;
    }
    write_xml(
        &mut archive,
        "</vertices><triangles>",
        &mut xml_bytes,
        guard,
        &hit,
    )?;
    for (i, indices) in triangles.iter().enumerate() {
        if i & 4095 == 0 {
            guard.check()?;
        }
        line.clear();
        write!(
            &mut line,
            "<triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>",
            indices[0], indices[1], indices[2]
        )
        .expect("writing to String cannot fail");
        write_xml(&mut archive, &line, &mut xml_bytes, guard, &hit)?;
    }
    write_xml(&mut archive, "</triangles>", &mut xml_bytes, guard, &hit)?;
    if !sets.is_empty() {
        write_xml(&mut archive, "<t:trianglesets>", &mut xml_bytes, guard, &hit)?;
        for set in sets {
            guard.check()?;
            line.clear();
            write!(
                &mut line,
                "<t:triangleset name=\"{}\" identifier=\"{}\">",
                xml_escape(&set.name),
                xml_escape(&set.identifier)
            )
            .expect("writing to String cannot fail");
            write_xml(&mut archive, &line, &mut xml_bytes, guard, &hit)?;
            for (i, run) in set.runs.iter().enumerate() {
                if i & 4095 == 0 {
                    guard.check()?;
                }
                line.clear();
                if run[1] - run[0] == 1 {
                    write!(&mut line, "<t:ref index=\"{}\"/>", run[0])
                } else {
                    // endindex is inclusive in the 3MF triangle-set refrange.
                    write!(
                        &mut line,
                        "<t:refrange startindex=\"{}\" endindex=\"{}\"/>",
                        run[0],
                        run[1] - 1
                    )
                }
                .expect("writing to String cannot fail");
                write_xml(&mut archive, &line, &mut xml_bytes, guard, &hit)?;
            }
            write_xml(&mut archive, "</t:triangleset>", &mut xml_bytes, guard, &hit)?;
        }
        write_xml(&mut archive, "</t:trianglesets>", &mut xml_bytes, guard, &hit)?;
    }
    write_xml(
        &mut archive,
        "</mesh></object></resources><build><item objectid=\"1\"/></build></model>",
        &mut xml_bytes,
        guard,
        &hit,
    )?;
    let sink = archive.finish().map_err(|e| write_failure(e, &hit))?;
    guard.check()?;
    Ok(([lo, hi], hash_hex(hash), sink.high, vertices.len()))
}

/// Write geometry into a caller-owned fresh staging sink. A failed call can
/// leave partial bytes; only the caller can atomically publish after reopening.
/// Test-only shorthand: the exporter always calls `write_with_sets`, because it must embed the
/// feature map's triangle sets in the same bytes; the codec tests write plain geometry.
#[cfg(test)]
pub fn write<W: Write + Seek>(
    asset: &ModelAsset,
    format: CodecFormat,
    output: &mut W,
    limits: &CodecLimits,
) -> ModelResult<CodecWriteReport> {
    write_with_sets(asset, format, output, limits, &[])
}

/// The exporter's per-object triangle ranges, exactly as `write_with_sets` will emit them, computed
/// before writing so named triangle sets can be embedded in the same bytes.
pub fn plan_ranges(asset: &ModelAsset, limits: &CodecLimits) -> ModelResult<Vec<ObjectFaceRange>> {
    let guard = Guard::new(limits)?;
    Ok(face_count(asset, &guard)?.0)
}

/// Write geometry with named 3MF triangle sets (refused for STL, which has no place for them).
pub fn write_with_sets<W: Write + Seek>(
    asset: &ModelAsset,
    format: CodecFormat,
    output: &mut W,
    limits: &CodecLimits,
    sets: &[TriangleSet],
) -> ModelResult<CodecWriteReport> {
    if format == CodecFormat::BinaryStl && !sets.is_empty() {
        return Err(invalid("triangle_sets", "Binary STL cannot carry triangle sets"));
    }
    let guard = Guard::new(limits)?;
    let (ranges, count, losses) = face_count(asset, &guard)?;
    let stl_vertices = if format == CodecFormat::BinaryStl {
        count
            .checked_mul(3)
            .ok_or_else(|| budget("limits.max_vertices", "STL vertex count overflow"))?
    } else {
        0
    };
    if stl_vertices > limits.max_vertices || stl_vertices > u32::MAX as usize {
        return Err(budget(
            "limits.max_vertices",
            "Flattened STL vertex count exceeds limit",
        ));
    }
    if format == CodecFormat::BinaryStl {
        let bytes = (count as u64)
            .checked_mul(50)
            .and_then(|n| n.checked_add(84))
            .ok_or_else(|| budget("limits.max_output_bytes", "STL byte count overflow"))?;
        if bytes > limits.max_output_bytes {
            return Err(budget(
                "limits.max_output_bytes",
                "STL exceeds output limit",
            ));
        }
    }
    if output
        .seek(SeekFrom::End(0))
        .map_err(|e| io_error(e.to_string()))?
        != 0
    {
        return Err(invalid(
            "output",
            "Codec requires a fresh empty staging sink",
        ));
    }
    output
        .seek(SeekFrom::Start(0))
        .map_err(|e| io_error(e.to_string()))?;
    let hit = Arc::new(AtomicBool::new(false));
    let mut sink = BoundedWriter {
        inner: output,
        position: 0,
        high: 0,
        limit: limits.max_output_bytes,
        hit_limit: hit,
    };
    let (bounds_mm, geometry_sha256, stl_quantization, bytes_written, vertices) = match format {
        CodecFormat::BinaryStl => {
            let (bounds, hash, quant) = emit_stl(asset, &ranges, count, &mut sink, &guard)?;
            (bounds, hash, Some(quant), sink.high, stl_vertices)
        }
        CodecFormat::Plain3mf => {
            let (bounds, hash, bytes, indexed_vertices) =
                emit_3mf(asset, &ranges, count, sink, &guard, sets)?;
            (bounds, hash, None, bytes, indexed_vertices)
        }
    };
    guard.check()?;
    Ok(CodecWriteReport {
        triangle_sets: sets.len() as u64,
        triangle_set_faces: sets
            .iter()
            .flat_map(|s| s.runs.iter().map(|r| r[1] - r[0]))
            .sum(),
        format,
        bytes_written,
        triangle_count: count as u64,
        vertex_count: vertices as u64,
        object_ranges: ranges,
        bounds_mm,
        geometry_sha256,
        stl_quantization,
        losses,
        frame: "world_mm_z_up",
    })
}

fn decode_stl(bytes: &[u8], guard: &Guard<'_>) -> ModelResult<Vec<[[f64; 3]; 3]>> {
    if bytes.len() < 84 {
        return Err(corrupt("stl", "Binary STL header is truncated"));
    }
    let count = u32::from_le_bytes(bytes[80..84].try_into().expect("four bytes")) as usize;
    if count == 0 || count > guard.limits.max_triangles {
        return Err(budget(
            "limits.max_triangles",
            "STL triangle count is empty or exceeds limit",
        ));
    }
    let expected = count
        .checked_mul(50)
        .and_then(|n| n.checked_add(84))
        .ok_or_else(|| budget("limits.max_input_bytes", "STL byte count overflow"))?;
    if expected != bytes.len() {
        return Err(corrupt("stl", "STL count disagrees with exact byte length"));
    }
    let decoded = checked_bytes(
        count,
        std::mem::size_of::<[[f64; 3]; 3]>(),
        "limits.max_decoded_bytes",
    )?;
    if decoded > guard.limits.max_decoded_bytes {
        return Err(budget(
            "limits.max_decoded_bytes",
            "STL decoded triangles exceed limit",
        ));
    }
    let mut triangles = Vec::new();
    triangles
        .try_reserve_exact(count)
        .map_err(|_| budget("limits.max_decoded_bytes", "Cannot reserve STL triangles"))?;
    for (i, record) in bytes[84..].chunks_exact(50).enumerate() {
        if i & 4095 == 0 {
            guard.check()?;
        }
        if record[48..50] != [0, 0] {
            return Err(corrupt(
                "stl.attribute",
                "Nonzero STL attribute bytes cannot be treated as monochrome",
            ));
        }
        let mut tri = [[0.0; 3]; 3];
        for c in 0..3 {
            for k in 0..3 {
                let at = 12 + (c * 3 + k) * 4;
                tri[c][k] = f64::from(f32::from_le_bytes(
                    record[at..at + 4].try_into().expect("f32 slice"),
                ));
            }
        }
        let geometry_normal = unit_normal(tri, &format!("stl.faces[{i}]"))
            .map_err(|e| corrupt(&format!("stl.faces[{i}]"), e.message))?;
        let saved_normal: [f64; 3] = std::array::from_fn(|k| {
            f64::from(f32::from_le_bytes(
                record[k * 4..k * 4 + 4].try_into().expect("f32 slice"),
            ))
        });
        if saved_normal.iter().any(|v| !v.is_finite())
            || saved_normal
                .iter()
                .zip(geometry_normal.iter())
                .map(|(a, b)| a * b)
                .sum::<f64>()
                <= 0.0
        {
            return Err(corrupt(
                &format!("stl.faces[{i}].normal"),
                "STL normal is nonfinite or disagrees with face winding",
            ));
        }
        triangles.push(tri);
    }
    guard.check()?;
    Ok(triangles)
}

fn xml_attr(e: &BytesStart<'_>, wanted: &[u8]) -> ModelResult<Option<String>> {
    let mut found = None;
    for a in e.attributes() {
        let a = a.map_err(|e| corrupt("3mf.xml", e.to_string()))?;
        if a.key.as_ref() == wanted {
            if found.is_some() {
                return Err(corrupt("3mf.xml", "Duplicate XML attribute"));
            }
            found = Some(
                a.unescape_value()
                    .map_err(|e| corrupt("3mf.xml", e.to_string()))?
                    .into_owned(),
            );
        }
    }
    Ok(found)
}
fn only_attrs(e: &BytesStart<'_>, allowed: &[&[u8]]) -> ModelResult<()> {
    let mut seen = Vec::<Vec<u8>>::new();
    for a in e.attributes() {
        let a = a.map_err(|e| corrupt("3mf.xml", e.to_string()))?;
        let name = a.key.as_ref();
        if !allowed.contains(&name) || seen.iter().any(|old| old == name) {
            return Err(corrupt("3mf.xml", "Unexpected or duplicate 3MF attribute"));
        }
        seen.push(name.to_vec());
    }
    Ok(())
}
fn required_attr(e: &BytesStart<'_>, key: &[u8]) -> ModelResult<String> {
    xml_attr(e, key)?.ok_or_else(|| {
        corrupt(
            "3mf.xml",
            format!("Missing {} attribute", String::from_utf8_lossy(key)),
        )
    })
}
fn number_attr(e: &BytesStart<'_>, key: &[u8]) -> ModelResult<f64> {
    let value = required_attr(e, key)?
        .parse::<f64>()
        .map_err(|_| corrupt("3mf.xml", "Invalid numeric coordinate"))?;
    if !value.is_finite() {
        return Err(corrupt("3mf.xml", "Nonfinite 3MF coordinate"));
    }
    Ok(value)
}
fn index_attr(e: &BytesStart<'_>, key: &[u8]) -> ModelResult<usize> {
    required_attr(e, key)?
        .parse::<usize>()
        .map_err(|_| corrupt("3mf.xml", "Invalid triangle index"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum XmlState {
    Root,
    Model,
    Resources,
    Object,
    Mesh,
    Vertices,
    Triangles,
    AfterMesh,
    TriangleSets,
    TriangleSet,
    AfterSets,
    AfterObject,
    AfterResources,
    Build,
    AfterBuild,
    Done,
}

type ParsedModel = (usize, usize, Option<Vec<[[f64; 3]; 3]>>, Vec<TriangleSet>);

fn parse_model<R: BufRead>(
    source: R,
    guard: &Guard<'_>,
    reserve: Option<(usize, usize)>,
) -> ModelResult<ParsedModel> {
    let mut sets = Vec::<TriangleSet>::new();
    let mut set_refs = 0u64;
    let mut sets_ns = false;
    let mut reader = Reader::from_reader(source);
    let mut buf = Vec::with_capacity(MAX_XML_EVENT_BYTES);
    let mut state = XmlState::Root;
    let mut vertices_count = 0usize;
    let mut triangles_count = 0usize;
    let mut vertices = Vec::<[f64; 3]>::new();
    let mut triangles = Vec::<[[f64; 3]; 3]>::new();
    if let Some((nv, nt)) = reserve {
        vertices
            .try_reserve_exact(nv)
            .map_err(|_| budget("limits.max_decoded_bytes", "Cannot reserve 3MF vertices"))?;
        triangles
            .try_reserve_exact(nt)
            .map_err(|_| budget("limits.max_decoded_bytes", "Cannot reserve 3MF triangles"))?;
    }
    let mut events = 0u64;
    loop {
        if events & 4095 == 0 {
            guard.check()?;
        }
        events += 1;
        buf.clear();
        let event_start = reader.buffer_position();
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| corrupt("3mf.xml", e.to_string()))?;
        if reader.buffer_position() > guard.limits.max_xml_bytes {
            return Err(budget(
                "limits.max_xml_bytes",
                "Expanded 3MF XML exceeds byte limit",
            ));
        }
        // Count the complete consumed XML event, including delimiters, while
        // its borrowed payload keeps the scratch buffer unavailable. This is
        // at least as strict as bounding only the payload bytes.
        if reader.buffer_position().saturating_sub(event_start) > MAX_XML_EVENT_BYTES as u64 {
            return Err(corrupt("3mf.xml", "XML event exceeds 4096 bytes"));
        }
        match event {
            Event::Decl(_) if state == XmlState::Root => {}
            Event::Start(e) => {
                let name = e.name();
                state = match (state, name.as_ref()) {
                    (XmlState::Root, b"model") => {
                        only_attrs(&e, &[b"unit", b"xmlns", b"xmlns:t"])?;
                        if required_attr(&e, b"unit")? != "millimeter"
                            || required_attr(&e, b"xmlns")? != CORE_NS
                        {
                            return Err(corrupt("3mf.unit", "3MF must declare core millimetres"));
                        }
                        if let Some(ns) = xml_attr(&e, b"xmlns:t")? {
                            if ns != TRIANGLE_SETS_NS {
                                return Err(corrupt("3mf.xml", "Prefix t must name the 3MF triangle-sets namespace"));
                            }
                            sets_ns = true;
                        }
                        XmlState::Model
                    }
                    (XmlState::AfterMesh, b"t:trianglesets") if sets_ns => {
                        only_attrs(&e, &[])?;
                        XmlState::TriangleSets
                    }
                    (XmlState::TriangleSets, b"t:triangleset") => {
                        only_attrs(&e, &[b"name", b"identifier"])?;
                        let name = required_attr(&e, b"name")?;
                        let identifier = required_attr(&e, b"identifier")?;
                        if sets.len() >= 4096 {
                            return Err(budget("limits.max_triangles", "Too many 3MF triangle sets"));
                        }
                        if reserve.is_some() {
                            sets.push(TriangleSet { name, identifier, runs: Vec::new() });
                        }
                        XmlState::TriangleSet
                    }
                    (XmlState::Model, b"resources") => {
                        only_attrs(&e, &[])?;
                        XmlState::Resources
                    }
                    (XmlState::Resources, b"object") => {
                        only_attrs(&e, &[b"id", b"type"])?;
                        if required_attr(&e, b"id")? != "1"
                            || required_attr(&e, b"type")? != "model"
                        {
                            return Err(corrupt("3mf.object", "Expected one model object id 1"));
                        }
                        XmlState::Object
                    }
                    (XmlState::Object, b"mesh") => {
                        only_attrs(&e, &[])?;
                        XmlState::Mesh
                    }
                    (XmlState::Mesh, b"vertices") => {
                        only_attrs(&e, &[])?;
                        XmlState::Vertices
                    }
                    (XmlState::Mesh, b"triangles") if vertices_count > 0 => {
                        only_attrs(&e, &[])?;
                        XmlState::Triangles
                    }
                    (XmlState::AfterResources, b"build") => {
                        only_attrs(&e, &[])?;
                        XmlState::Build
                    }
                    _ => return Err(corrupt("3mf.xml", "Unexpected 3MF element or order")),
                };
            }
            Event::Empty(e) => {
                let name = e.name();
                match (state, name.as_ref()) {
                    (XmlState::Vertices, b"vertex") => {
                        only_attrs(&e, &[b"x", b"y", b"z"])?;
                        let p = [
                            number_attr(&e, b"x")?,
                            number_attr(&e, b"y")?,
                            number_attr(&e, b"z")?,
                        ];
                        vertices_count = vertices_count.checked_add(1).ok_or_else(|| {
                            budget("limits.max_vertices", "3MF vertex count overflow")
                        })?;
                        if vertices_count > guard.limits.max_vertices {
                            return Err(budget(
                                "limits.max_vertices",
                                "3MF vertex count exceeds limit",
                            ));
                        }
                        if reserve.is_some_and(|(nv, _)| vertices_count > nv) {
                            return Err(corrupt("3mf.xml", "Vertex count changed between passes"));
                        }
                        if reserve.is_some() {
                            vertices.push(p);
                        }
                    }
                    (XmlState::Triangles, b"triangle") => {
                        only_attrs(&e, &[b"v1", b"v2", b"v3"])?;
                        let indices = [
                            index_attr(&e, b"v1")?,
                            index_attr(&e, b"v2")?,
                            index_attr(&e, b"v3")?,
                        ];
                        if indices.iter().any(|&i| i >= vertices_count) {
                            return Err(corrupt(
                                "3mf.triangle",
                                "Triangle references an absent vertex",
                            ));
                        }
                        triangles_count = triangles_count.checked_add(1).ok_or_else(|| {
                            budget("limits.max_triangles", "3MF triangle count overflow")
                        })?;
                        if triangles_count > guard.limits.max_triangles {
                            return Err(budget(
                                "limits.max_triangles",
                                "3MF triangle count exceeds limit",
                            ));
                        }
                        if reserve.is_some_and(|(_, nt)| triangles_count > nt) {
                            return Err(corrupt(
                                "3mf.xml",
                                "Triangle count changed between passes",
                            ));
                        }
                        if reserve.is_some() {
                            let tri = indices.map(|i| vertices[i]);
                            unit_normal(tri, "3mf.triangle")
                                .map_err(|e| corrupt("3mf.triangle", e.message))?;
                            triangles.push(tri);
                        }
                    }
                    (XmlState::TriangleSet, b"t:ref" | b"t:refrange") => {
                        let run = if name.as_ref() == b"t:ref" {
                            only_attrs(&e, &[b"index"])?;
                            let i = index_attr(&e, b"index")? as u64;
                            [i, i + 1]
                        } else {
                            only_attrs(&e, &[b"startindex", b"endindex"])?;
                            let a = index_attr(&e, b"startindex")? as u64;
                            let b = index_attr(&e, b"endindex")? as u64;
                            if b < a {
                                return Err(corrupt("3mf.triangleset", "refrange endindex precedes startindex"));
                            }
                            [a, b + 1]
                        };
                        if run[1] > triangles_count as u64 {
                            return Err(corrupt("3mf.triangleset", "Triangle set references an absent triangle"));
                        }
                        set_refs += 1;
                        if set_refs > guard.limits.max_triangles as u64 {
                            return Err(budget("limits.max_triangles", "3MF triangle-set references exceed limit"));
                        }
                        if let Some(set) = sets.last_mut() {
                            if set.runs.last().is_some_and(|last| last[1] >= run[0]) {
                                return Err(corrupt("3mf.triangleset", "Triangle set references must be sorted, disjoint and separated"));
                            }
                            set.runs.push(run);
                        }
                    }
                    (XmlState::Build, b"item") => {
                        only_attrs(&e, &[b"objectid"])?;
                        if required_attr(&e, b"objectid")? != "1" {
                            return Err(corrupt("3mf.build", "Build item must reference object 1"));
                        }
                        state = XmlState::AfterBuild;
                    }
                    _ => return Err(corrupt("3mf.xml", "Unexpected empty 3MF element")),
                }
            }
            Event::End(e) => {
                state = match (state, e.name().as_ref()) {
                    (XmlState::Vertices, b"vertices") => XmlState::Mesh,
                    (XmlState::Triangles, b"triangles") if triangles_count > 0 => {
                        XmlState::AfterMesh
                    }
                    (XmlState::TriangleSet, b"t:triangleset") => {
                        if reserve.is_some() && sets.last().is_some_and(|s| s.runs.is_empty()) {
                            return Err(corrupt("3mf.triangleset", "Empty triangle set"));
                        }
                        XmlState::TriangleSets
                    }
                    (XmlState::TriangleSets, b"t:trianglesets") => XmlState::AfterSets,
                    (XmlState::AfterMesh | XmlState::AfterSets, b"mesh") => XmlState::AfterMesh,
                    (XmlState::AfterMesh, b"object") => XmlState::AfterObject,
                    (XmlState::AfterObject, b"resources") => XmlState::AfterResources,
                    (XmlState::AfterBuild, b"build") => XmlState::Model,
                    (XmlState::Model, b"model") if triangles_count > 0 => XmlState::Done,
                    _ => return Err(corrupt("3mf.xml", "Unexpected 3MF closing element")),
                };
            }
            Event::Text(e) if e.iter().all(|byte| byte.is_ascii_whitespace()) => {}
            Event::Eof if state == XmlState::Done => break,
            _ => {
                return Err(corrupt(
                    "3mf.xml",
                    "Unsupported 3MF XML content or incomplete model",
                ));
            }
        }
    }
    guard.check()?;
    if let Some((nv, nt)) = reserve {
        if vertices_count != nv || triangles_count != nt {
            return Err(corrupt("3mf.xml", "3MF changed between count and decode"));
        }
        Ok((nv, nt, Some(triangles), sets))
    } else {
        Ok((vertices_count, triangles_count, None, sets))
    }
}

fn read_exact_part(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    name: &str,
    expected: &str,
) -> ModelResult<()> {
    let file = archive
        .by_name(name)
        .map_err(|e| corrupt("3mf.archive", e.to_string()))?;
    if file.size() != expected.len() as u64 {
        return Err(corrupt(
            "3mf.archive",
            "3MF package metadata length changed",
        ));
    }
    let mut bytes = Vec::with_capacity(expected.len() + 1);
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| corrupt("3mf.archive", e.to_string()))?;
    if bytes != expected.as_bytes() {
        return Err(corrupt("3mf.archive", "3MF package metadata changed"));
    }
    Ok(())
}

fn parse_bounded_model<R: Read>(
    file: R,
    declared: u64,
    guard: &Guard<'_>,
    reserve: Option<(usize, usize)>,
) -> ModelResult<ParsedModel> {
    // ZIP's uncompressed length is only a claim. One extra byte distinguishes
    // a lying header, while the Take prevents quick-xml from growing an event
    // buffer beyond the admitted member size before we reject it.
    let cap = declared
        .checked_add(1)
        .ok_or_else(|| corrupt("3mf.archive", "3MF length overflow"))?;
    let mut bounded = file.take(cap);
    let parsed = {
        let mut reader = BufReader::new(&mut bounded);
        parse_model(&mut reader, guard, reserve)?
    };
    if cap - bounded.limit() != declared {
        return Err(corrupt(
            "3mf.archive",
            "3MF model expanded length disagrees with ZIP header",
        ));
    }
    Ok(parsed)
}
fn decode_3mf(
    bytes: &[u8],
    guard: &Guard<'_>,
) -> ModelResult<(Vec<[[f64; 3]; 3]>, Vec<TriangleSet>)> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| corrupt("3mf.archive", e.to_string()))?;
    if archive.len() != 3 {
        return Err(corrupt(
            "3mf.archive",
            "Plain 3MF requires exactly three package parts",
        ));
    }
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| corrupt("3mf.archive", e.to_string()))?;
        if ![TYPES_PART, RELS_PART, MODEL_PART].contains(&file.name()) {
            return Err(corrupt(
                "3mf.archive",
                "Unknown package part or duplicate name",
            ));
        }
    }
    read_exact_part(&mut archive, TYPES_PART, TYPES_XML)?;
    read_exact_part(&mut archive, RELS_PART, RELS_XML)?;
    let (vertices, faces, xml_bytes) = {
        let file = archive
            .by_name(MODEL_PART)
            .map_err(|e| corrupt("3mf.archive", e.to_string()))?;
        if file.size() > guard.limits.max_xml_bytes {
            return Err(budget(
                "limits.max_xml_bytes",
                "Expanded 3MF XML exceeds limit",
            ));
        }
        // A malformed single XML event can make quick-xml grow its event
        // buffer to the member's full size before we reject its 4096-byte
        // syntax limit. Admit that worst case before the first parse pass.
        if file.size() > guard.limits.max_decoded_bytes {
            return Err(budget(
                "limits.max_decoded_bytes",
                "3MF XML event buffer could exceed decoded-byte limit",
            ));
        }
        let size = file.size();
        let (v, f, _, _) = parse_bounded_model(file, size, guard, None)?;
        (v, f, size)
    };
    let decoded = checked_bytes(
        vertices,
        std::mem::size_of::<[f64; 3]>(),
        "limits.max_decoded_bytes",
    )?
    .checked_add(checked_bytes(
        faces,
        std::mem::size_of::<[[f64; 3]; 3]>(),
        "limits.max_decoded_bytes",
    )?)
    .and_then(|n| n.checked_add(xml_bytes.max(MAX_XML_EVENT_BYTES as u64) + 8192))
    .ok_or_else(|| budget("limits.max_decoded_bytes", "3MF decode byte count overflow"))?;
    if decoded > guard.limits.max_decoded_bytes {
        return Err(budget(
            "limits.max_decoded_bytes",
            "3MF decoded geometry exceeds limit",
        ));
    }
    let file = archive
        .by_name(MODEL_PART)
        .map_err(|e| corrupt("3mf.archive", e.to_string()))?;
    let declared = file.size();
    let (_, _, triangles, sets) =
        parse_bounded_model(file, declared, guard, Some((vertices, faces)))?;
    Ok((triangles.expect("decode pass returns triangles"), sets))
}

/// Reopen exactly the supplied bytes with explicit finite input/decode bounds.
pub fn reopen_bytes(
    bytes: &[u8],
    format: CodecFormat,
    limits: &CodecLimits,
) -> ModelResult<ReopenedExport> {
    let guard = Guard::new(limits)?;
    reopen_slice(bytes, format, &guard)
}

fn reopen_slice(
    bytes: &[u8],
    format: CodecFormat,
    guard: &Guard<'_>,
) -> ModelResult<ReopenedExport> {
    let limits = guard.limits;
    if bytes.len() as u64 > limits.max_input_bytes {
        return Err(budget(
            "limits.max_input_bytes",
            "Export input exceeds byte limit",
        ));
    }
    let (triangles, triangle_sets) = match format {
        CodecFormat::BinaryStl => (decode_stl(bytes, &guard)?, Vec::new()),
        CodecFormat::Plain3mf => decode_3mf(bytes, &guard)?,
    };
    let mut hash = Sha256::new();
    for (i, &triangle) in triangles.iter().enumerate() {
        if i & 4095 == 0 {
            guard.check()?;
        }
        update_hash(&mut hash, triangle);
    }
    let result = ReopenedExport {
        format,
        bytes_sha256: evidence::digest_bytes(bytes),
        geometry_sha256: hash_hex(hash),
        bounds_mm: bounds(triangles.iter().copied()),
        triangles,
        triangle_sets,
    };
    guard.check()?;
    Ok(result)
}

/// Read and hash the same bounded file bytes used by the decoder. This does
/// not assert immutable publication; the caller binds the staged file/hash.
pub fn reopen_file(
    path: &Path,
    format: CodecFormat,
    limits: &CodecLimits,
) -> ModelResult<ReopenedExport> {
    let guard = Guard::new(limits)?;
    let prior =
        fs::metadata(path).map_err(|e| err("model_export_io", "input", e.to_string(), 4))?;
    if !prior.is_file() || prior.len() > limits.max_input_bytes {
        return Err(budget(
            "limits.max_input_bytes",
            "Expected bounded regular export file",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|e| err("model_export_io", "input", e.to_string(), 4))?;
    let size = file
        .metadata()
        .map_err(|e| err("model_export_io", "input", e.to_string(), 4))?;
    if !size.is_file() || size.len() > limits.max_input_bytes {
        return Err(budget(
            "limits.max_input_bytes",
            "Expected bounded regular export file",
        ));
    }
    let capacity = size
        .len()
        .checked_add(1)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(|| {
            budget(
                "limits.max_input_bytes",
                "Input allocation is not addressable",
            )
        })?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| budget("limits.max_input_bytes", "Cannot reserve export input"))?;
    file.take(capacity as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| err("model_export_io", "input", e.to_string(), 4))?;
    if bytes.len() as u64 != size.len() {
        return Err(corrupt("input", "Export file changed during bounded read"));
    }
    guard.check()?;
    reopen_slice(&bytes, format, &guard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelObject, Texture};
    use std::{
        collections::BTreeMap,
        fs::{self, File},
        path::PathBuf,
    };

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-codec-tests"));
            fs::create_dir_all(&base).unwrap();
            let path = base.join(format!("codec-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn one_triangle() -> ModelAsset {
        ModelAsset {
            meshes: vec![Mesh {
                id: "m".into(),
                positions: vec![[0., 0., 0.], [1.1, 0., 0.], [0., 2., 0.]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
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
        }
    }

    fn duplicated_corner_box() -> ModelAsset {
        let mut asset = one_triangle();
        let quads = [
            [[0., 0., 0.], [0., 1., 0.], [1., 1., 0.], [1., 0., 0.]],
            [[0., 0., 1.], [1., 0., 1.], [1., 1., 1.], [0., 1., 1.]],
            [[0., 0., 0.], [1., 0., 0.], [1., 0., 1.], [0., 0., 1.]],
            [[0., 1., 0.], [0., 1., 1.], [1., 1., 1.], [1., 1., 0.]],
            [[0., 0., 0.], [0., 0., 1.], [0., 1., 1.], [0., 1., 0.]],
            [[1., 0., 0.], [1., 1., 0.], [1., 1., 1.], [1., 0., 1.]],
        ];
        let mesh = &mut asset.meshes[0];
        mesh.positions.clear();
        mesh.triangles.clear();
        mesh.face_materials.clear();
        for quad in quads {
            for corner_indices in [[0, 1, 2], [0, 2, 3]] {
                let first = mesh.positions.len() as u32;
                mesh.positions.extend(corner_indices.map(|i| quad[i]));
                mesh.triangles.push([first, first + 1, first + 2]);
                mesh.face_materials.push(None);
            }
        }
        assert_eq!(mesh.positions.len(), 36); // STL-style duplicated local vertices.
        asset
    }

    fn patch_zip_declared_length(bytes: &mut [u8], name: &str, declared: u32) {
        let mut local = 0;
        let mut central = 0;
        for offset in 0..bytes.len() {
            if bytes[offset..].starts_with(b"PK\x03\x04") && offset + 30 <= bytes.len() {
                let len = u16::from_le_bytes([bytes[offset + 26], bytes[offset + 27]]) as usize;
                if offset + 30 + len <= bytes.len()
                    && &bytes[offset + 30..offset + 30 + len] == name.as_bytes()
                {
                    bytes[offset + 22..offset + 26].copy_from_slice(&declared.to_le_bytes());
                    local += 1;
                }
            }
            if bytes[offset..].starts_with(b"PK\x01\x02") && offset + 46 <= bytes.len() {
                let len = u16::from_le_bytes([bytes[offset + 28], bytes[offset + 29]]) as usize;
                if offset + 46 + len <= bytes.len()
                    && &bytes[offset + 46..offset + 46 + len] == name.as_bytes()
                {
                    bytes[offset + 24..offset + 28].copy_from_slice(&declared.to_le_bytes());
                    central += 1;
                }
            }
        }
        assert_eq!((local, central), (1, 1));
    }

    #[test]
    fn plain_3mf_welds_duplicate_local_corners_into_index_manifold_box() {
        let asset = duplicated_corner_box();
        let (bytes, report) = written(&asset, CodecFormat::Plain3mf);
        assert_eq!(report.triangle_count, 12);
        assert_eq!(report.vertex_count, 8);
        let reopened =
            reopen_bytes(&bytes, CodecFormat::Plain3mf, &CodecLimits::default()).unwrap();
        assert_eq!(reopened.triangles.len(), 12);
        assert_eq!(reopened.geometry_sha256, report.geometry_sha256);
        let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let mut xml = String::new();
        archive
            .by_name(MODEL_PART)
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        let mut reader = Reader::from_str(&xml);
        let mut vertices = Vec::new();
        let mut triangles = Vec::new();
        loop {
            match reader.read_event().unwrap() {
                Event::Empty(e) if e.name().as_ref() == b"vertex" => vertices.push([
                    number_attr(&e, b"x").unwrap(),
                    number_attr(&e, b"y").unwrap(),
                    number_attr(&e, b"z").unwrap(),
                ]),
                Event::Empty(e) if e.name().as_ref() == b"triangle" => triangles.push([
                    index_attr(&e, b"v1").unwrap(),
                    index_attr(&e, b"v2").unwrap(),
                    index_attr(&e, b"v3").unwrap(),
                ]),
                Event::Eof => break,
                _ => {}
            }
        }
        assert_eq!(vertices.len(), 8);
        assert_eq!(triangles.len(), 12);
        let mut edges = BTreeMap::<(usize, usize), Vec<(usize, usize)>>::new();
        for [a, b, c] in triangles {
            for (u, v) in [(a, b), (b, c), (c, a)] {
                assert!(u < vertices.len() && v < vertices.len() && u != v);
                edges.entry((u.min(v), u.max(v))).or_default().push((u, v));
            }
        }
        assert_eq!(edges.len(), 18);
        for uses in edges.values() {
            assert_eq!(uses.len(), 2);
            assert_eq!(uses[0], (uses[1].1, uses[1].0));
        }
    }

    #[test]
    fn lying_zip_model_and_metadata_lengths_refuse_before_unbounded_decode() {
        let (mut bytes, _) = written(&one_triangle(), CodecFormat::Plain3mf);
        let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let declared = archive.by_name(MODEL_PART).unwrap().size() as u32;
        drop(archive);
        patch_zip_declared_length(&mut bytes, MODEL_PART, declared - 1);
        let error =
            reopen_bytes(&bytes, CodecFormat::Plain3mf, &CodecLimits::default()).unwrap_err();
        assert_eq!(error.code, "model_export_corrupt");

        let mut out = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, content) in [
                (TYPES_PART, format!("{TYPES_XML}{}", " ".repeat(16 * 1024))),
                (RELS_PART, RELS_XML.to_string()),
                (MODEL_PART, "<model/>".to_string()),
            ] {
                zip.start_file(name, options).unwrap();
                zip.write_all(content.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        let mut bytes = out.into_inner();
        patch_zip_declared_length(&mut bytes, TYPES_PART, TYPES_XML.len() as u32);
        let error =
            reopen_bytes(&bytes, CodecFormat::Plain3mf, &CodecLimits::default()).unwrap_err();
        assert_eq!(error.code, "model_export_corrupt");
        assert_eq!(error.field.as_deref(), Some("3mf.archive"));
    }
    fn translated_reflected() -> ModelAsset {
        let mut asset = one_triangle();
        asset.meshes[0].positions = vec![[0., 0., 0.], [1., 0., 0.], [0., 2., 0.]];
        let mut first = IDENTITY;
        first[0][3] = 10.;
        first[2][3] = 5.;
        asset.objects[0].transform = first;
        let mut second = IDENTITY;
        second[0][0] = -1.;
        second[0][3] = 20.;
        second[2][3] = 5.;
        asset.objects.push(ModelObject {
            id: "mirror".into(),
            name: "mirror".into(),
            mesh: 0,
            transform: second,
        });
        // These are provenance, already reflected in object transforms. Reapplying
        // either would move the checked world geometry and fail this oracle.
        asset.source_to_mm_z_up[0][3] = 100.;
        asset.normalization[2][3] = 200.;
        asset
    }
    fn written(asset: &ModelAsset, format: CodecFormat) -> (Vec<u8>, CodecWriteReport) {
        let mut cursor = Cursor::new(Vec::new());
        let report = write(asset, format, &mut cursor, &CodecLimits::default()).unwrap();
        (cursor.into_inner(), report)
    }

    #[test]
    fn plain_3mf_reopens_exact_world_corners_ranges_and_reflected_winding() {
        let scratch = Scratch::new();
        let asset = translated_reflected();
        let (bytes, report) = written(&asset, CodecFormat::Plain3mf);
        assert_eq!(report.triangle_count, 2);
        assert_eq!(report.vertex_count, 6);
        assert_eq!(
            report.object_ranges,
            vec![
                ObjectFaceRange {
                    object: 0,
                    mesh: 0,
                    first_face: 0,
                    face_count: 1,
                    winding_reversed: false
                },
                ObjectFaceRange {
                    object: 1,
                    mesh: 0,
                    first_face: 1,
                    face_count: 1,
                    winding_reversed: false
                },
            ]
        );
        let path = scratch.0.join("actual.3mf");
        fs::write(&path, &bytes).unwrap();
        let reopened = reopen_file(&path, CodecFormat::Plain3mf, &CodecLimits::default()).unwrap();
        assert_eq!(
            reopened.triangles,
            vec![
                [[10., 0., 5.], [11., 0., 5.], [10., 2., 5.]],
                [[20., 0., 5.], [19., 0., 5.], [20., 2., 5.]],
            ]
        );
        assert_eq!(reopened.bounds_mm, [[10., 0., 5.], [20., 2., 5.]]);
        assert_eq!(reopened.geometry_sha256, report.geometry_sha256);
        assert_eq!(reopened.bytes_sha256, evidence::digest_bytes(&bytes));
        assert!(
            cross(
                sub(reopened.triangles[0][1], reopened.triangles[0][0]),
                sub(reopened.triangles[0][2], reopened.triangles[0][0])
            )[2] > 0.
        );
        assert!(
            cross(
                sub(reopened.triangles[1][1], reopened.triangles[1][0]),
                sub(reopened.triangles[1][2], reopened.triangles[1][0])
            )[2] < 0.
        );
        let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        assert_eq!(archive.len(), 3);
        let mut xml = String::new();
        archive
            .by_name(MODEL_PART)
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        assert!(xml.contains("unit=\"millimeter\""));
        assert!(!xml.contains("<material"));
    }

    #[test]
    fn stl_reopens_actual_file_and_reports_f32_loss_and_attribute_loss() {
        let scratch = Scratch::new();
        let mut asset = one_triangle();
        asset.meshes[0].corner_colours = Some(vec![[1., 0., 0., 1.]; 3]);
        asset.meshes[0].face_materials = vec![Some(0)];
        asset.materials.push(crate::modeller::mesh::Material {
            name: "red".into(),
            definition: serde_json::json!({"base_color_factor":[1,0,0,1]}),
        });
        asset.textures.push(Texture {
            name: "source".into(),
            mime_type: "image/png".into(),
            bytes: vec![1, 2, 3],
        });
        let path = scratch.0.join("actual.stl");
        let mut file = File::create(&path).unwrap();
        let report = write(
            &asset,
            CodecFormat::BinaryStl,
            &mut file,
            &CodecLimits::default(),
        )
        .unwrap();
        file.sync_all().unwrap();
        assert_eq!(report.bytes_written, 134);
        assert_eq!(report.losses.corner_colours, 3);
        assert_eq!(report.losses.face_material_assignments, 1);
        assert_eq!(report.losses.material_definitions, 1);
        assert_eq!(report.losses.textures, 1);
        assert_eq!(report.losses.texture_bytes, 3);
        assert!(
            report
                .stl_quantization
                .as_ref()
                .unwrap()
                .max_position_error_mm
                > 0.
        );
        let reopened = reopen_file(&path, CodecFormat::BinaryStl, &CodecLimits::default()).unwrap();
        assert_eq!(reopened.triangles[0][1][0], f64::from(1.1_f32));
        assert_eq!(reopened.geometry_sha256, report.geometry_sha256);
        assert_eq!(
            reopened.bytes_sha256,
            evidence::digest_bytes(&fs::read(&path).unwrap())
        );
        let raw = fs::read(&path).unwrap();
        assert_eq!(&raw[132..134], &[0, 0]);
    }

    #[test]
    fn stl_quantization_collapse_nonfinite_and_corrupt_actual_bytes_refuse() {
        let mut asset = one_triangle();
        asset.meshes[0].positions = vec![
            [100_000_000., 0., 0.],
            [100_000_001., 0., 0.],
            [100_000_000., 1., 0.],
        ];
        let mut output = Cursor::new(Vec::new());
        let error = write(
            &asset,
            CodecFormat::BinaryStl,
            &mut output,
            &CodecLimits::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "model_export_invalid");
        assert!(error.field.as_deref().unwrap().contains("faces[0]"));
        asset.meshes[0].positions[1][0] = f64::NAN;
        let error = write(
            &asset,
            CodecFormat::Plain3mf,
            &mut Cursor::new(Vec::new()),
            &CodecLimits::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "model_export_invalid");
        let (mut bytes, _) = written(&one_triangle(), CodecFormat::BinaryStl);
        bytes[132] = 1;
        assert_eq!(
            reopen_bytes(&bytes, CodecFormat::BinaryStl, &CodecLimits::default())
                .unwrap_err()
                .code,
            "model_export_corrupt"
        );
        let (mut bytes, _) = written(&one_triangle(), CodecFormat::BinaryStl);
        bytes.truncate(bytes.len() - 1);
        assert_eq!(
            reopen_bytes(&bytes, CodecFormat::BinaryStl, &CodecLimits::default())
                .unwrap_err()
                .code,
            "model_export_corrupt"
        );
    }

    #[test]
    fn plain_3mf_carries_named_triangle_sets_and_reopens_them() {
        let asset = duplicated_corner_box();
        let sets = vec![
            TriangleSet { name: "ear <left> & \"tip\"".into(), identifier: "f0001".into(), runs: vec![[0, 3], [5, 6]] },
            TriangleSet { name: "base".into(), identifier: "f0002".into(), runs: vec![[10, 12]] },
        ];
        let mut out = Cursor::new(Vec::new());
        let report = write_with_sets(&asset, CodecFormat::Plain3mf, &mut out, &CodecLimits::default(), &sets).unwrap();
        assert_eq!((report.triangle_sets, report.triangle_set_faces), (2, 6));
        let bytes = out.into_inner();
        let reopened = reopen_bytes(&bytes, CodecFormat::Plain3mf, &CodecLimits::default()).unwrap();
        assert_eq!(reopened.triangle_sets, sets);
        assert_eq!(reopened.triangles.len(), 12);
        // The XML uses the core 1.3 triangle-sets namespace with an inclusive refrange end.
        let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let mut xml = String::new();
        archive.by_name(MODEL_PART).unwrap().read_to_string(&mut xml).unwrap();
        assert!(xml.contains(&format!("xmlns:t=\"{TRIANGLE_SETS_NS}\"")));
        assert!(xml.contains("<t:refrange startindex=\"0\" endindex=\"2\"/><t:ref index=\"5\"/>"));
        assert!(xml.contains("name=\"ear &lt;left&gt; &amp; &quot;tip&quot;\""));
        // Without sets the bytes carry no triangle-set namespace (old exports unchanged).
        let (plain, _) = written(&asset, CodecFormat::Plain3mf);
        let mut archive = zip::ZipArchive::new(Cursor::new(&plain)).unwrap();
        let mut xml = String::new();
        archive.by_name(MODEL_PART).unwrap().read_to_string(&mut xml).unwrap();
        assert!(!xml.contains("trianglesets"));
        assert!(reopen_bytes(&plain, CodecFormat::Plain3mf, &CodecLimits::default()).unwrap().triangle_sets.is_empty());
        // Refusals: STL cannot carry sets; runs past the end, overlapping or touching runs.
        let mut sink = Cursor::new(Vec::new());
        assert!(write_with_sets(&asset, CodecFormat::BinaryStl, &mut sink, &CodecLimits::default(), &sets).is_err());
        for runs in [vec![[0, 13]], vec![[0, 3], [2, 5]], vec![[0, 3], [3, 5]], vec![[4, 4]]] {
            let bad = [TriangleSet { name: "x".into(), identifier: "f0001".into(), runs }];
            let mut sink = Cursor::new(Vec::new());
            assert!(write_with_sets(&asset, CodecFormat::Plain3mf, &mut sink, &CodecLimits::default(), &bad).is_err());
        }
    }

    #[test]
    fn plain_3mf_rejects_material_semantics_and_changed_zip_bytes() {
        let (mut bytes, _) = written(&one_triangle(), CodecFormat::Plain3mf);
        bytes.pop();
        assert_eq!(
            reopen_bytes(&bytes, CodecFormat::Plain3mf, &CodecLimits::default())
                .unwrap_err()
                .code,
            "model_export_corrupt"
        );
        let xml = format!(
            "<model unit=\"millimeter\" xmlns=\"{CORE_NS}\"><resources><object id=\"1\" type=\"model\"><mesh><vertices><vertex x=\"0\" y=\"0\" z=\"0\"/><vertex x=\"1\" y=\"0\" z=\"0\"/><vertex x=\"0\" y=\"1\" z=\"0\"/></vertices><triangles><triangle v1=\"0\" v2=\"1\" v3=\"2\" pid=\"1\"/></triangles></mesh></object></resources><build><item objectid=\"1\"/></build></model>"
        );
        let mut out = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default();
            for (name, content) in [
                (TYPES_PART, TYPES_XML),
                (RELS_PART, RELS_XML),
                (MODEL_PART, xml.as_str()),
            ] {
                zip.start_file(name, options).unwrap();
                zip.write_all(content.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        let error = reopen_bytes(
            out.get_ref(),
            CodecFormat::Plain3mf,
            &CodecLimits::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "model_export_corrupt");
        assert_eq!(error.field.as_deref(), Some("3mf.xml"));
    }

    #[test]
    fn oversized_xml_event_refuses_before_attribute_parsing() {
        let xml = format!(
            "<model {}unit=\"millimeter\" xmlns=\"{CORE_NS}\">",
            " ".repeat(MAX_XML_EVENT_BYTES)
        );
        let limits = CodecLimits::default();
        let guard = Guard::new(&limits).unwrap();
        let error = parse_model(Cursor::new(xml.as_bytes()), &guard, None).unwrap_err();
        assert_eq!(error.code, "model_export_corrupt");
        assert_eq!(error.field.as_deref(), Some("3mf.xml"));
        assert_eq!(error.message, "XML event exceeds 4096 bytes");
    }

    #[test]
    fn byte_limits_and_cancellation_refuse_without_claiming_export() {
        let asset = one_triangle();
        let small = CodecLimits {
            max_output_bytes: 133,
            ..CodecLimits::default()
        };
        let error = write(
            &asset,
            CodecFormat::BinaryStl,
            &mut Cursor::new(Vec::new()),
            &small,
        )
        .unwrap_err();
        assert_eq!(error.code, "model_export_budget");
        let (bytes, _) = written(&asset, CodecFormat::BinaryStl);
        let small = CodecLimits {
            max_decoded_bytes: 71,
            ..CodecLimits::default()
        };
        assert_eq!(
            reopen_bytes(&bytes, CodecFormat::BinaryStl, &small)
                .unwrap_err()
                .field
                .as_deref(),
            Some("limits.max_decoded_bytes")
        );
        let cancelled = CodecLimits {
            cancellation: Some(Arc::new(AtomicBool::new(true))),
            ..CodecLimits::default()
        };
        assert_eq!(
            write(
                &asset,
                CodecFormat::Plain3mf,
                &mut Cursor::new(Vec::new()),
                &cancelled
            )
            .unwrap_err()
            .exit_code,
            130
        );
    }
}
