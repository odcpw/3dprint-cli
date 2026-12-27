use super::{AccuracyPolicy, Quantizer, Result, WorkBudget, error, located};
use crate::{
    evidence,
    manufacturing::{Feature, FeatureMapping, IDENTITY, ManufacturingObject, Selector, Transform},
};
use rayon::prelude::*;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io::{Cursor, Read},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// No neighbour / no edge sentinel in the packed adjacency tables.
pub(crate) const NONE: u32 = u32::MAX;

/// Packed per-face Z interval on the quantum grid (the even Z lattice is
/// twice these values). Sorted by `(zmin, face)` for the section sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FaceInterval {
    pub zmin: i64,
    pub zmax: i64,
    pub face: u32,
}

/// Which topological defects mesh admission refuses. `Strict` is the FS04
/// source contract (every edge has exactly two consistently oriented faces,
/// every vertex fan is connected). `Tolerant` is the slicing substrate: open
/// and non-manifold edges and vertices are counted and located instead of
/// refused, and sectioning repairs or refuses them per layer with located
/// diagnostics. Degenerate and duplicate faces, inconsistent orientation
/// across a two-face edge and self-intersection are refused in both modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Admission {
    Strict,
    Tolerant,
}

/// One located topology defect admitted by tolerant mesh admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeshDefect {
    pub code: &'static str,
    /// Source faces incident to the defect (all of them for an edge).
    pub faces: Vec<u64>,
    /// Welded vertex ids of the defective edge or vertex.
    pub vertices: Vec<u64>,
}

/// Whole-mesh admission counts. Every defect is counted; at most
/// `MeshAdmission::LOCATED_LIMIT` are listed with their faces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeshAdmission {
    pub mode: Admission,
    pub faces: u64,
    pub vertices: u64,
    pub edges: u64,
    /// Edges with exactly one incident face (open boundary).
    pub boundary_edges: u64,
    /// Edges with more than two incident faces.
    pub nonmanifold_edges: u64,
    /// Vertices whose incident faces form more than one edge-connected fan.
    pub nonmanifold_vertices: u64,
    pub located: Vec<MeshDefect>,
    /// Verdict of the exact self-intersection check ("clear"). The check runs
    /// once per process for an identical source/transform/policy/admission;
    /// a reuse is visible only in the opt-in FSLICER_PROFILE_MESH stage line
    /// `intersections_reused`, so repeated loads stay byte-identical.
    pub self_intersection: &'static str,
}
impl MeshAdmission {
    pub const LOCATED_LIMIT: usize = 64;
    pub fn is_closed_manifold(&self) -> bool {
        self.boundary_edges == 0 && self.nonmanifold_edges == 0 && self.nonmanifold_vertices == 0
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FeatureReference {
    pub feature_id: String,
    pub relation: String,
}
#[derive(Debug, Clone)]
pub struct SurfaceMesh {
    pub implementation: super::ImplementationIdentity,
    pub object: ManufacturingObject,
    pub bounds_mm: [[f64; 3]; 2],
    pub numerical_error_bound_mm: f64,
    pub(crate) construction_error_bound_mm: f64,
    pub source_tessellation_error_mm: Option<f64>,
    pub source_format: String,
    pub inherited_features: Vec<Feature>,
    pub(crate) vertices: Vec<[f64; 3]>,
    pub(crate) faces: Vec<[usize; 3]>,
    pub(crate) components: Vec<u32>,
    pub(crate) face_features: Vec<Vec<FeatureReference>>,
    /// Vertex Z on the quantum grid (even Z lattice = 2x).
    pub(crate) z_ticks: Vec<i64>,
    /// Unique undirected edges `[low, high]` in ascending order.
    pub(crate) edges: Vec<[u32; 2]>,
    /// Edge id of face edge `j = (face[j], face[(j + 1) % 3])`.
    pub(crate) face_edges: Vec<[u32; 3]>,
    /// Incident face count per edge, saturating at 255.
    pub(crate) edge_faces: Vec<u8>,
    /// Face across face edge `j` when that edge is a consistent two-face
    /// edge, else `NONE`.
    pub(crate) face_neighbours: Vec<[u32; 3]>,
    pub(crate) intervals: Vec<FaceInterval>,
    pub admission: MeshAdmission,
}
impl SurfaceMesh {
    pub fn vertices(&self) -> &[[f64; 3]] {
        &self.vertices
    }
    pub fn triangles(&self) -> &[[usize; 3]] {
        &self.faces
    }
    pub fn component_ids(&self) -> &[u32] {
        &self.components
    }
}

pub(crate) fn read_bound(
    artifact: &evidence::Artifact,
    budget: &mut WorkBudget,
) -> Result<Vec<u8>> {
    let metadata =
        crate::native_slice::resolver::metadata(&artifact.path).map_err(|e| error("geometry_io", e.to_string()))?;
    if !metadata.is_file() {
        return Err(error(
            "geometry_io",
            "Bounded native input must be a regular file.",
        ));
    }
    budget.checkpoint()?;
    let mut file =
        crate::native_slice::resolver::open(&artifact.path).map_err(|e| error("geometry_io", e.to_string()))?;
    let size = file
        .metadata()
        .map_err(|e| error("geometry_io", e.to_string()))?
        .len();
    budget.input(size)?;
    let cap = usize::try_from(size)
        .map_err(|_| error("resource_budget", "Input does not fit address space."))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(cap)
        .map_err(|_| error("resource_budget", "Input allocation failed."))?;
    Read::by_ref(&mut file)
        .take(
            size.checked_add(1)
                .ok_or_else(|| error("resource_budget", "Input length overflow."))?,
        )
        .read_to_end(&mut bytes)
        .map_err(|e| error("geometry_io", e.to_string()))?;
    if bytes.len() != cap || evidence::digest_bytes(&bytes) != artifact.sha256 {
        return Err(error(
            "source_changed",
            "Geometry bytes disagree with bound source identity.",
        ));
    }
    Ok(bytes)
}
fn affine(p: [f64; 3], m: &Transform) -> Result<[f64; 3]> {
    if m.iter().flatten().any(|v| !v.is_finite())
        || m[3] != [0., 0., 0., 1.]
        || determinant(m) == 0.
        || !determinant(m).is_finite()
    {
        return Err(error(
            "invalid_transform",
            "Expected a finite nonsingular affine transform.",
        ));
    }
    let out = std::array::from_fn(|i| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3]);
    if out.iter().any(|v| !v.is_finite()) {
        return Err(error("invalid_transform", "Transform overflow."));
    }
    Ok(out)
}
fn determinant(m: &Transform) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}
/// Welding map keyed by exact coordinate bits. The hasher only chooses
/// buckets: vertex ids follow first occurrence, so it cannot change any id.
type CoordMap = HashMap<[u64; 3], usize, std::hash::BuildHasherDefault<CoordHasher>>;
/// Multiply-rotate word hasher with a 64-bit avalanche finalizer (the
/// constants are the well-known MurmurHash3 fmix64 ones), several times
/// cheaper than the default keyed hasher on 24-byte keys. Not DoS resistant;
/// the keys are the caller's own mesh coordinates.
#[derive(Default, Clone, Copy)]
struct CoordHasher(u64);
impl std::hash::Hasher for CoordHasher {
    fn finish(&self) -> u64 {
        let mut x = self.0;
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 33;
        x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        x ^ (x >> 33)
    }
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(23) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}
fn coord(p: [f64; 3]) -> [u64; 3] {
    p.map(|v| if v == 0. { 0 } else { v.to_bits() })
}
fn parse_stl(bytes: &[u8], budget: &mut WorkBudget) -> Result<Vec<[[f64; 3]; 3]>> {
    let mut triangles = Vec::new();
    if bytes.len() >= 84 {
        let count = u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize;
        if count > 0 && count.checked_mul(50).and_then(|n| n.checked_add(84)) == Some(bytes.len()) {
            budget.charge(count as u64 * 256, count as u64)?;
            for chunk in bytes[84..].chunks_exact(50) {
                // Nonzero STL attribute bytes have no standard material meaning.
                if chunk[48..50] != [0, 0] {
                    return Err(error(
                        "unsupported_stl_attribute",
                        "Binary STL material/colour attributes are not discarded.",
                    ));
                }
                let mut t = [[0.; 3]; 3];
                for (i, value) in t.iter_mut().flatten().enumerate() {
                    *value = f32::from_le_bytes(chunk[12 + i * 4..16 + i * 4].try_into().unwrap())
                        as f64;
                }
                triangles.push(t);
            }
            return Ok(triangles);
        }
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        error(
            "invalid_stl",
            "Neither bounded binary STL nor UTF-8 ASCII STL.",
        )
    })?;
    let mut state = 0;
    let mut tri = [[0.; 3]; 3];
    let mut vertices = 0;
    for line in text.lines() {
        budget.charge(0, 1)?;
        if line.len() > 4096 {
            return Err(error("invalid_stl", "ASCII STL line exceeds 4096 bytes."));
        }
        let words = line.split_whitespace().collect::<Vec<_>>();
        if words.is_empty() {
            continue;
        }
        match (state, words[0]) {
            (0, "solid") => state = 1,
            (1, "facet") if words.len() == 5 && words[1] == "normal" => {
                state = 2;
                vertices = 0;
            }
            (2, "outer") if words == ["outer", "loop"] => state = 3,
            (3, "vertex") if words.len() == 4 && vertices < 3 => {
                for i in 0..3 {
                    tri[vertices][i] = words[i + 1]
                        .parse()
                        .map_err(|_| error("invalid_stl", "Invalid vertex number."))?;
                }
                vertices += 1;
            }
            (3, "endloop") if vertices == 3 => state = 4,
            (4, "endfacet") => {
                budget.charge(256, 1)?;
                triangles.push(tri);
                state = 1;
            }
            (1, "endsolid") => state = 5,
            _ => {
                return Err(error(
                    "invalid_stl",
                    "Malformed ASCII STL grammar or trailing data.",
                ));
            }
        }
    }
    if state != 5 || triangles.is_empty() {
        return Err(error("invalid_stl", "Incomplete or empty ASCII STL."));
    }
    Ok(triangles)
}
fn attrs(e: &quick_xml::events::BytesStart<'_>) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for a in e.attributes() {
        let a = a.map_err(|e| error("invalid_3mf", e.to_string()))?;
        let name = std::str::from_utf8(a.key.as_ref())
            .map_err(|e| error("invalid_3mf", e.to_string()))?
            .to_string();
        let value = a
            .unescape_value()
            .map_err(|e| error("invalid_3mf", e.to_string()))?
            .into_owned();
        out.insert(name, value);
    }
    Ok(out)
}
fn number(a: &BTreeMap<String, String>, key: &str) -> Result<f64> {
    a.get(key)
        .ok_or_else(|| error("invalid_3mf", format!("Missing {key}.")))?
        .parse()
        .map_err(|_| error("invalid_3mf", format!("Invalid {key}.")))
}
fn index(a: &BTreeMap<String, String>, key: &str) -> Result<usize> {
    a.get(key)
        .ok_or_else(|| error("invalid_3mf", format!("Missing {key}.")))?
        .parse()
        .map_err(|_| error("invalid_3mf", format!("Invalid {key}.")))
}
fn parse_3mf(
    bytes: &[u8],
    object: &ManufacturingObject,
    budget: &mut WorkBudget,
) -> Result<Vec<[[f64; 3]; 3]>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| error("invalid_3mf", e.to_string()))?;
    let mut members = BTreeSet::new();
    for i in 0..zip.len() {
        let file = zip
            .by_index(i)
            .map_err(|e| error("invalid_3mf", e.to_string()))?;
        if !members.insert(file.name().to_string()) {
            return Err(error(
                "invalid_3mf",
                "Duplicate archive member names are ambiguous.",
            ));
        }
        if !["3D/3dmodel.model", "[Content_Types].xml", "_rels/.rels"].contains(&file.name()) {
            return Err(error(
                "unsupported_3mf",
                "Only plain core mesh 3MF is admitted; vendor settings, extensions and extra parts remain on the reference route.",
            ));
        }
    }
    let mut entry = zip
        .by_name("3D/3dmodel.model")
        .map_err(|e| error("invalid_3mf", e.to_string()))?;
    budget.input(entry.size())?;
    let limit = entry.size();
    let mut xml = Vec::new();
    Read::by_ref(&mut entry)
        .take(limit + 1)
        .read_to_end(&mut xml)
        .map_err(|e| error("invalid_3mf", e.to_string()))?;
    if xml.len() as u64 != limit {
        return Err(error("invalid_3mf", "Expanded XML size changed."));
    }
    let mut reader = quick_xml::Reader::from_reader(xml.as_slice());
    let mut objects: BTreeMap<usize, (String, Vec<[f64; 3]>, Vec<[usize; 3]>)> = BTreeMap::new();
    let mut current = None;
    let mut items = Vec::new();
    let mut seen_model = false;
    loop {
        budget.charge(0, 1)?;
        match reader
            .read_event()
            .map_err(|e| error("invalid_3mf", e.to_string()))?
        {
            quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e) => {
                let a = attrs(&e)?;
                let name = e.local_name();
                let allowed: &[&str] = match name.as_ref() {
                    b"model" => &["unit", "xml:lang", "xmlns"],
                    b"object" => &["id", "name", "type"],
                    b"vertex" => &["x", "y", "z"],
                    b"triangle" => &["v1", "v2", "v3"],
                    b"item" => &["objectid", "transform"],
                    b"metadata" => &["name"],
                    b"resources" | b"build" | b"mesh" | b"vertices" | b"triangles" => &[],
                    _ => {
                        return Err(error(
                            "unsupported_3mf",
                            "Unknown core/extension semantics cannot be erased by native ingestion.",
                        ));
                    }
                };
                if a.keys().any(|k| !allowed.contains(&k.as_str())) {
                    return Err(error(
                        "unsupported_3mf",
                        "Unknown 3MF attribute/modifier/material mapping.",
                    ));
                }
                match name.as_ref() {
                    b"model" => {
                        if seen_model
                            || a.get("unit").is_some_and(|u| u != "millimeter")
                            || a.get("xmlns").is_none_or(|v| {
                                v != "http://schemas.microsoft.com/3dmanufacturing/core/2015/02"
                            })
                        {
                            return Err(error(
                                "unit_mismatch",
                                "3MF must declare the core millimetre frame exactly once.",
                            ));
                        }
                        seen_model = true;
                    }
                    b"object" => {
                        if current.is_some() || a.get("type").is_some_and(|v| v != "model") {
                            return Err(error(
                                "unsupported_3mf",
                                "Nested/non-model objects are unsupported.",
                            ));
                        }
                        let id = index(&a, "id")?;
                        if id == 0
                            || objects
                                .insert(
                                    id,
                                    (a.get("name").cloned().unwrap_or_default(), vec![], vec![]),
                                )
                                .is_some()
                        {
                            return Err(error("invalid_3mf", "Duplicate/zero object id."));
                        }
                        current = Some(id);
                    }
                    b"vertex" => {
                        budget.charge(80, 1)?;
                        objects
                            .get_mut(
                                &current.ok_or_else(|| {
                                    error("invalid_3mf", "Vertex outside object.")
                                })?,
                            )
                            .unwrap()
                            .1
                            .push([number(&a, "x")?, number(&a, "y")?, number(&a, "z")?]);
                    }
                    b"triangle" => {
                        budget.charge(64, 1)?;
                        objects
                            .get_mut(
                                &current.ok_or_else(|| {
                                    error("invalid_3mf", "Triangle outside object.")
                                })?,
                            )
                            .unwrap()
                            .2
                            .push([index(&a, "v1")?, index(&a, "v2")?, index(&a, "v3")?]);
                    }
                    b"item" => {
                        let mut transform = IDENTITY;
                        if let Some(t) = a.get("transform") {
                            let values = t
                                .split_whitespace()
                                .map(str::parse::<f64>)
                                .collect::<std::result::Result<Vec<_>, _>>()
                                .map_err(|_| error("invalid_3mf", "Invalid item transform."))?;
                            if values.len() != 12 {
                                return Err(error(
                                    "invalid_3mf",
                                    "Item transform needs 12 entries.",
                                ));
                            }
                            for row in 0..3 {
                                for col in 0..4 {
                                    transform[row][col] = values[col * 3 + row];
                                }
                            }
                        }
                        budget.charge(160, 1)?;
                        items.push((index(&a, "objectid")?, transform));
                    }
                    _ => {}
                }
            }
            quick_xml::events::Event::End(e) if e.local_name().as_ref() == b"object" => {
                current = None
            }
            quick_xml::events::Event::DocType(_) => {
                return Err(error(
                    "unsupported_3mf",
                    "DTD/entity expansion is not admitted.",
                ));
            }
            quick_xml::events::Event::Eof => break,
            _ => {}
        }
    }
    if !seen_model {
        return Err(error("invalid_3mf", "No model root."));
    }
    let matches = items
        .iter()
        .filter(|(id, _)| {
            objects.get(id).is_some_and(|(name, _, _)| {
                name == &object.id || (objects.len() == 1 && items.len() == 1)
            })
        })
        .collect::<Vec<_>>();
    if matches.len() != 1 {
        return Err(error(
            "ambiguous_3mf_object",
            "Manufacturing object id must exactly select one named build item; no merged object/instance inference.",
        ));
    }
    let (id, t) = matches[0];
    let (_, vertices, faces) = &objects[id];
    let mut triangles = Vec::new();
    for face in faces {
        budget.charge(256, 1)?;
        let mut tri = [[0.; 3]; 3];
        for i in 0..3 {
            tri[i] = affine(
                *vertices
                    .get(face[i])
                    .ok_or_else(|| error("invalid_3mf", "Triangle index out of range."))?,
                t,
            )?;
        }
        if determinant(t) < 0. {
            tri.swap(1, 2);
        }
        triangles.push(tri);
    }
    Ok(triangles)
}

/// Strict FS04 source admission (see `Admission::Strict`).
pub fn load_object(
    object: &ManufacturingObject,
    features: &[Feature],
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<SurfaceMesh> {
    load_object_with(object, features, policy, Admission::Strict, budget)
}

/// Load, weld and admit one object mesh under the chosen admission mode.
pub fn load_object_with(
    object: &ManufacturingObject,
    features: &[Feature],
    policy: &AccuracyPolicy,
    admission: Admission,
    budget: &mut WorkBudget,
) -> Result<SurfaceMesh> {
    // Opt-in diagnostic instrumentation, never a benchmark or qualification.
    let profiling = std::env::var_os("FSLICER_PROFILE_MESH").map(|_| std::time::Instant::now());
    profile_stage(profiling.as_ref(), "load_start", &object.id);
    let q = Quantizer::new(policy)?;
    budget.metadata(object)?;
    for feature in features.iter().filter(|f| f.object_id == object.id) {
        budget.metadata(feature)?;
    }
    if object.geometry.units != "mm" {
        return Err(error(
            "unit_mismatch",
            "FS01 geometry is already in explicit mm units; convert at authoring, never relabel input.",
        ));
    }
    let bytes = read_bound(&object.geometry.artifact, budget)?;
    let (triangles, format) = match object
        .geometry
        .artifact
        .path
        .extension()
        .and_then(|s| s.to_str())
    {
        Some("stl") => (
            parse_stl(&bytes, budget)?,
            "stl (original f32 precision retained for binary)",
        ),
        Some("3mf") => (
            parse_3mf(&bytes, object, budget)?,
            "core 3mf named mesh/build item",
        ),
        _ => {
            return Err(error(
                "unsupported_geometry",
                "Only strict STL and bounded plain core mesh 3MF are admitted.",
            ));
        }
    };
    if triangles.is_empty() {
        return Err(error("empty_mesh", "No source triangles."));
    }
    profile_stage(profiling.as_ref(), "decoded", &object.id);
    // Welding by exact coordinate bits; ids follow first occurrence, so the
    // map type does not influence any id.
    let mut ids: CoordMap = CoordMap::with_capacity_and_hasher(triangles.len() / 2 + 16, Default::default());
    let mut transformed_ids: CoordMap =
        CoordMap::with_capacity_and_hasher(triangles.len() / 2 + 16, Default::default());
    let mut vertices = Vec::new();
    let mut faces = Vec::new();
    let mut scale = 1f64;
    let mut bounds = [[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]];
    let handedness =
        determinant(&object.geometry.source_to_part) * determinant(&object.geometry.part_to_plate);
    // 512 bytes and one work unit per face, charged once for all faces.
    budget.charge(
        (triangles.len() as u64)
            .checked_mul(512)
            .ok_or_else(|| error("resource_budget", "Face welding size overflow."))?,
        triangles.len() as u64,
    )?;
    for (fi, tri) in triangles.into_iter().enumerate() {
        let mut face = [0; 3];
        for (j, p) in tri.into_iter().enumerate() {
            if p.iter().any(|v| !v.is_finite()) {
                return Err(located(
                    "nonfinite_vertex",
                    "Nonfinite source coordinate.",
                    &object.id,
                    &[fi],
                ));
            }
            let key = coord(p);
            let id = if let Some(&id) = ids.get(&key) {
                id
            } else {
                let part = affine(p, &object.geometry.source_to_part)?;
                let plate = affine(part, &object.geometry.part_to_plate)?;
                for row in 0..3 {
                    // Conservative arithmetic error allowance for both affine maps,
                    // including cancellation of a large explicit source origin.
                    scale = scale.max(
                        object.geometry.source_to_part[row][3].abs()
                            + object.geometry.source_to_part[row][..3]
                                .iter()
                                .zip(p)
                                .map(|(a, b)| a.abs() * b.abs())
                                .sum::<f64>(),
                    );
                    scale = scale.max(
                        object.geometry.part_to_plate[row][3].abs()
                            + object.geometry.part_to_plate[row][..3]
                                .iter()
                                .zip(part)
                                .map(|(a, b)| a.abs() * b.abs())
                                .sum::<f64>(),
                    );
                    q.tick(plate[row])?;
                    bounds[0][row] = bounds[0][row].min(plate[row]);
                    bounds[1][row] = bounds[1][row].max(plate[row]);
                }
                let id = vertices.len();
                if transformed_ids.insert(coord(plate), id).is_some() {
                    return Err(located(
                        "transform_collapse",
                        "Distinct source vertices collapse under the declared floating transform.",
                        &object.id,
                        &[fi],
                    ));
                }
                vertices.push(plate);
                ids.insert(key, id);
                id
            };
            face[j] = id;
        }
        if handedness < 0. {
            face.swap(1, 2);
        } // inverse handedness, not repair or volume normalization
        faces.push(face);
    }
    let amplification = object.geometry.part_to_plate[..3]
        .iter()
        .map(|r| r[..3].iter().map(|v| v.abs()).sum::<f64>())
        .fold(1., f64::max);
    let construction_error_bound_mm = scale * amplification * 128. * f64::EPSILON;
    let error_bound = construction_error_bound_mm + q.rounding_bound_mm();
    if !error_bound.is_finite() || error_bound > policy.max_boundary_error_mm {
        return Err(error(
            "numeric_uncertainty",
            "Transform/intersection/rounding uncertainty exceeds allowed boundary error.",
        ));
    }
    profile_stage(profiling.as_ref(), "vertices_interned", &object.id);
    let mut z_ticks = Vec::new();
    z_ticks
        .try_reserve_exact(vertices.len())
        .map_err(|_| error("resource_budget", "Vertex lattice allocation failed."))?;
    for v in &vertices {
        z_ticks.push(q.tick(v[2])?);
    }
    let self_intersection_key = admission_cache_key(object, policy, admission);
    let topology = topology(
        &vertices,
        &faces,
        &object.id,
        admission,
        self_intersection_key,
        budget,
    )?;
    profile_stage(profiling.as_ref(), "topology_checked", &object.id);
    let inherited_features = features
        .iter()
        .filter(|f| f.object_id == object.id)
        .cloned()
        .collect::<Vec<_>>();
    let mut face_features = vec![vec![]; faces.len()];
    for feature in &inherited_features {
        budget.charge(256, 1)?;
        match &feature.mapping {
            FeatureMapping::UnresolvedRemesh { .. } => {
                return Err(error(
                    "unresolved_feature",
                    format!("Feature {} has no current source mapping.", feature.id),
                ));
            }
            FeatureMapping::Direct { geometry, selector } => {
                if geometry != &object.geometry {
                    return Err(error(
                        "feature_binding",
                        format!(
                            "Feature {} is bound to a different geometry/frame.",
                            feature.id
                        ),
                    ));
                }
                match selector {
                    Selector::Faces { indices } => {
                        for &i in indices {
                            let i = usize::try_from(i)
                                .map_err(|_| error("feature_binding", "Face index overflow."))?;
                            let refs = face_features.get_mut(i).ok_or_else(|| {
                                error("feature_binding", "Feature face index outside source.")
                            })?;
                            budget.charge(128, 1)?;
                            refs.push(FeatureReference {
                                feature_id: feature.id.clone(),
                                relation: "exact_source_face".into(),
                            });
                        }
                    }
                    Selector::Bounds { .. } => {
                        // Bounds are a spatial declaration, not a surface selector.
                        // Preserve the complete selector separately, never invent a
                        // face mapping from an overlapping triangle bounding box.
                    }
                    _ => {
                        return Err(error(
                            "unsupported_feature_mapping",
                            "Saved/scene selectors need explicit source-face or spatial rebinding for native mesh ingestion.",
                        ));
                    }
                }
            }
        }
    }
    let mut intervals = faces
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let zs = f.map(|j| z_ticks[j]);
            FaceInterval {
                zmin: zs[0].min(zs[1]).min(zs[2]),
                zmax: zs[0].max(zs[1]).max(zs[2]),
                face: i as u32,
            }
        })
        .collect::<Vec<_>>();
    intervals.sort_unstable_by_key(|v| (v.zmin, v.face));
    profile_stage(profiling.as_ref(), "load_complete", &object.id);
    let Topology {
        components,
        edges,
        face_edges,
        edge_faces,
        face_neighbours,
        admission,
    } = topology;
    Ok(SurfaceMesh {
        implementation: super::implementation_identity(),
        object: object.clone(),
        bounds_mm: bounds,
        numerical_error_bound_mm: error_bound,
        construction_error_bound_mm,
        source_tessellation_error_mm: None,
        source_format: format.into(),
        inherited_features,
        vertices,
        faces,
        components,
        face_features,
        z_ticks,
        edges,
        face_edges,
        edge_faces,
        face_neighbours,
        intervals,
        admission,
    })
}

/// Identity of one admitted mesh: the verified source bytes, both transforms,
/// the numeric policy and the admission mode. Only a mesh that passed the
/// exact self-intersection check is ever recorded under this key.
fn admission_cache_key(
    object: &ManufacturingObject,
    policy: &AccuracyPolicy,
    admission: Admission,
) -> String {
    evidence::digest_bytes(
        serde_json::json!({
            "source_sha256": object.geometry.artifact.sha256,
            "source_to_part": object.geometry.source_to_part,
            "part_to_plate": object.geometry.part_to_plate,
            "policy": policy,
            "admission": admission,
        })
        .to_string()
        .as_bytes(),
    )
}
static SELF_INTERSECTION_CLEAR: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn coord3(p: [f64; 3]) -> robust::Coord3D<f64> {
    robust::Coord3D {
        x: p[0],
        y: p[1],
        z: p[2],
    }
}
fn plane(t: [[f64; 3]; 3], p: [f64; 3]) -> f64 {
    robust::orient3d(coord3(t[0]), coord3(t[1]), coord3(t[2]), coord3(p))
}
fn projected(p: [f64; 3], drop: usize) -> robust::Coord<f64> {
    robust::Coord {
        x: p[(drop + 1) % 3],
        y: p[(drop + 2) % 3],
    }
}
fn o2(a: [f64; 3], b: [f64; 3], c: [f64; 3], drop: usize) -> f64 {
    robust::orient2d(projected(a, drop), projected(b, drop), projected(c, drop))
}
fn projection(t: [[f64; 3]; 3]) -> Option<usize> {
    (0..3).find(|&d| o2(t[0], t[1], t[2], d) != 0.)
}
fn between(p: [f64; 3], a: [f64; 3], b: [f64; 3], d: usize) -> bool {
    o2(a, b, p, d) == 0.
        && (0..3)
            .filter(|&k| k != d)
            .all(|k| p[k] >= a[k].min(b[k]) && p[k] <= a[k].max(b[k]))
}
fn in_triangle(p: [f64; 3], t: [[f64; 3]; 3], d: usize) -> bool {
    let s = [
        o2(t[0], t[1], p, d),
        o2(t[1], t[2], p, d),
        o2(t[2], t[0], p, d),
    ];
    s.iter().all(|&v| v >= 0.) || s.iter().all(|&v| v <= 0.)
}
fn conflict(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> bool {
    let distances = b.map(|p| plane(a, p));
    if distances.iter().all(|&d| d > 0.) || distances.iter().all(|&d| d < 0.) {
        return false;
    }
    if distances.iter().all(|&d| d == 0.) {
        let drop = projection(a).unwrap();
        for (t, u) in [(a, b), (b, a)] {
            for p in t {
                if !u.contains(&p) && in_triangle(p, u, drop) {
                    return true;
                }
            }
        }
        for i in 0..3 {
            for j in 0..3 {
                let (p, q, r, s) = (a[i], a[(i + 1) % 3], b[j], b[(j + 1) % 3]);
                let (c, d, e, f) = (
                    o2(p, q, r, drop),
                    o2(p, q, s, drop),
                    o2(r, s, p, drop),
                    o2(r, s, q, drop),
                );
                if c * d < 0. && e * f < 0. {
                    return true;
                }
                if c == 0.
                    && d == 0.
                    && !((p == r && q == s) || (p == s && q == r))
                    && [(p, r, s), (q, r, s), (r, p, q), (s, p, q)]
                        .iter()
                        .any(|&(v, x, y)| v != x && v != y && between(v, x, y, drop))
                {
                    return true;
                }
            }
        }
        return false;
    }
    for (t, u) in [(a, b), (b, a)] {
        let drop = projection(u).unwrap();
        for i in 0..3 {
            let (p, q) = (t[i], t[(i + 1) % 3]);
            let (d, e) = (plane(u, p), plane(u, q));
            if d == 0. && !u.contains(&p) && in_triangle(p, u, drop) {
                return true;
            }
            if d.signum() != e.signum() && d != 0. && e != 0. {
                let s = [
                    plane([p, q, u[0]], u[1]),
                    plane([p, q, u[1]], u[2]),
                    plane([p, q, u[2]], u[0]),
                ];
                if s.iter().all(|&v| v >= 0.) || s.iter().all(|&v| v <= 0.) {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
struct FaceBounds {
    min: [f64; 3],
    max: [f64; 3],
}
impl FaceBounds {
    fn triangle(points: [[f64; 3]; 3]) -> Self {
        Self {
            min: std::array::from_fn(|k| points.iter().map(|p| p[k]).fold(f64::INFINITY, f64::min)),
            max: std::array::from_fn(|k| {
                points
                    .iter()
                    .map(|p| p[k])
                    .fold(f64::NEG_INFINITY, f64::max)
            }),
        }
    }
    fn overlaps(self, other: Self) -> bool {
        // Closed boxes: even a shared point/edge or coplanar, zero-thickness
        // interval is a candidate. No epsilon, quantization or geometry repair.
        (0..3).all(|k| self.max[k] >= other.min[k] && other.max[k] >= self.min[k])
    }
    fn center(self, axis: usize) -> f64 {
        self.min[axis] / 2. + self.max[axis] / 2.
    }
}

/// Face count from which the face hierarchy is built with rayon::join.
const PARALLEL_BUILD_FACES: usize = 1 << 15;

/// One subtree of the face hierarchy over `order` (whose first element is at
/// absolute position `offset`), in parent-first order with child indices
/// relative to the returned vector. Identical splits to
/// `IntersectionIndex::build`; `work` receives the same units it charges.
fn build_subtree(
    boxes: &[FaceBounds],
    order: &mut [usize],
    offset: usize,
    work: &mut u64,
    parallel: bool,
) -> Vec<BoundsNode> {
    let n = order.len();
    let mut bounds = boxes[order[0]];
    let mut centers_min = std::array::from_fn::<_, 3, _>(|k| bounds.center(k));
    let mut centers_max = centers_min;
    *work += n as u64;
    for &i in order.iter() {
        let next = boxes[i];
        for k in 0..3 {
            bounds.min[k] = bounds.min[k].min(next.min[k]);
            bounds.max[k] = bounds.max[k].max(next.max[k]);
            centers_min[k] = centers_min[k].min(next.center(k));
            centers_max[k] = centers_max[k].max(next.center(k));
        }
    }
    let mut nodes = vec![BoundsNode {
        bounds,
        first: offset,
        end: offset + n,
        left: usize::MAX,
        right: usize::MAX,
    }];
    if n > 8 {
        let mut axis = 0;
        for k in 1..3 {
            if centers_max[k] - centers_min[k] > centers_max[axis] - centers_min[axis] {
                axis = k;
            }
        }
        *work += 4 * n as u64;
        let mid = n / 2;
        order.select_nth_unstable_by(mid, |&a, &b| {
            boxes[a]
                .center(axis)
                .total_cmp(&boxes[b].center(axis))
                .then(a.cmp(&b))
        });
        let (lo, hi) = order.split_at_mut(mid);
        let (mut lw, mut rw) = (0u64, 0u64);
        let (left, right) = if parallel && n >= PARALLEL_BUILD_FACES {
            rayon::join(
                || build_subtree(boxes, lo, offset, &mut lw, true),
                || build_subtree(boxes, hi, offset + mid, &mut rw, true),
            )
        } else {
            (
                build_subtree(boxes, lo, offset, &mut lw, false),
                build_subtree(boxes, hi, offset + mid, &mut rw, false),
            )
        };
        *work += lw + rw;
        let shift = |node: BoundsNode, by: usize| BoundsNode {
            left: if node.left == usize::MAX { usize::MAX } else { node.left + by },
            right: if node.right == usize::MAX { usize::MAX } else { node.right + by },
            ..node
        };
        nodes[0].left = 1;
        nodes[0].right = 1 + left.len();
        nodes.reserve(left.len() + right.len());
        nodes.extend(left.into_iter().map(|node| shift(node, 1)));
        let by = nodes.len();
        nodes.extend(right.into_iter().map(|node| shift(node, by)));
    }
    nodes
}

struct BoundsNode {
    bounds: FaceBounds,
    first: usize,
    end: usize,
    left: usize,
    right: usize,
}
impl BoundsNode {
    fn is_leaf(&self) -> bool {
        self.left == usize::MAX
    }
    #[cfg_attr(not(test), allow(dead_code))]
    fn len(&self) -> usize {
        self.end - self.first
    }
}

/// Balanced spatial hierarchy of source-face boxes. The partition changes only
/// candidate enumeration; every overlapping face pair still uses `conflict`.
/// Build/storage are O(n log n)/O(n). Traversal prunes whole disjoint subtrees;
/// pathological overlapping boxes can still require O(n^2), bounded by work.
struct IntersectionIndex {
    boxes: Vec<FaceBounds>,
    order: Vec<usize>,
    nodes: Vec<BoundsNode>,
}
impl IntersectionIndex {
    fn new(
        count: usize,
        bounds: impl Fn(usize) -> FaceBounds,
        budget: &mut WorkBudget,
    ) -> Result<Self> {
        let node_limit = count
            .checked_mul(2)
            .and_then(|n| n.checked_sub(usize::from(count > 0)))
            .ok_or_else(|| error("resource_budget", "Triangle index size overflow."))?;
        let bytes = count
            .checked_mul(std::mem::size_of::<FaceBounds>() + std::mem::size_of::<usize>())
            .and_then(|n| {
                node_limit
                    .checked_mul(std::mem::size_of::<BoundsNode>())
                    .and_then(|m| n.checked_add(m))
            })
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| error("resource_budget", "Triangle index allocation overflow."))?;
        budget.charge(bytes, 0)?;
        let mut index = Self {
            boxes: Vec::new(),
            order: Vec::new(),
            nodes: Vec::new(),
        };
        index
            .boxes
            .try_reserve_exact(count)
            .map_err(|_| error("resource_budget", "Triangle bounds allocation failed."))?;
        index
            .order
            .try_reserve_exact(count)
            .map_err(|_| error("resource_budget", "Triangle index allocation failed."))?;
        index
            .nodes
            .try_reserve_exact(node_limit)
            .map_err(|_| error("resource_budget", "Triangle hierarchy allocation failed."))?;
        // One work unit per face, charged once (no per-face clock read).
        budget.charge(0, count as u64)?;
        for i in 0..count {
            index.boxes.push(bounds(i));
            index.order.push(i);
        }
        if count > 0 {
            if count >= PARALLEL_BUILD_FACES {
                // Same median splits, same parent-first node order as the
                // sequential build; subtrees are built concurrently and the
                // identical work units are charged once afterwards.
                let mut work = 0u64;
                let nodes =
                    build_subtree(&index.boxes, &mut index.order, 0, &mut work, true);
                budget.charge(0, work)?;
                index.nodes = nodes;
            } else {
                index.build(0, count, budget)?;
            }
        }
        Ok(index)
    }

    fn build(&mut self, first: usize, end: usize, budget: &mut WorkBudget) -> Result<usize> {
        let mut bounds = self.boxes[self.order[first]];
        let mut centers_min = std::array::from_fn::<_, 3, _>(|k| bounds.center(k));
        let mut centers_max = centers_min;
        budget.charge(0, (end - first) as u64)?;
        for &i in &self.order[first..end] {
            let next = self.boxes[i];
            for k in 0..3 {
                bounds.min[k] = bounds.min[k].min(next.min[k]);
                bounds.max[k] = bounds.max[k].max(next.max[k]);
                centers_min[k] = centers_min[k].min(next.center(k));
                centers_max[k] = centers_max[k].max(next.center(k));
            }
        }
        let id = self.nodes.len();
        self.nodes.push(BoundsNode {
            bounds,
            first,
            end,
            left: usize::MAX,
            right: usize::MAX,
        });
        if end - first > 8 {
            let mut axis = 0;
            for k in 1..3 {
                if centers_max[k] - centers_min[k] > centers_max[axis] - centers_min[axis] {
                    axis = k;
                }
            }
            // Precharge linear partition work and checkpoint immediately after
            // the standard-library selection. Median splits bound stack depth
            // even when all centers coincide; face ID breaks ties deterministically.
            let work = u64::try_from(end - first)
                .ok()
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| error("resource_budget", "Triangle partition work overflow."))?;
            budget.charge(0, work)?;
            let mid = first + (end - first) / 2;
            let boxes = &self.boxes;
            self.order[first..end].select_nth_unstable_by(mid - first, |&a, &b| {
                boxes[a]
                    .center(axis)
                    .total_cmp(&boxes[b].center(axis))
                    .then(a.cmp(&b))
            });
            budget.checkpoint()?;
            let left = self.build(first, mid, budget)?;
            let right = self.build(mid, end, budget)?;
            self.nodes[id].left = left;
            self.nodes[id].right = right;
        }
        Ok(id)
    }

    /// Parallel exact self-intersection scan, one hierarchy query per face for
    /// later faces with overlapping closed boxes (each unordered pair once).
    /// Returns the lexicographically smallest conflicting `(i, j)`, `i < j`,
    /// so the verdict and the located pair do not depend on thread count.
    /// Deadline and cancellation are polled every 4096 faces.
    fn first_conflict(
        &self,
        faces: &[[usize; 3]],
        vertices: &[[f64; 3]],
        budget: &mut WorkBudget,
    ) -> Result<Option<(usize, usize)>> {
        budget.checkpoint()?;
        budget.charge(0, faces.len() as u64)?;
        if self.nodes.is_empty() {
            return Ok(None);
        }
        let (_, deadline, cancelled) = budget.backend_allowance();
        // Largest face id below each node: nodes are stored parent-first.
        let mut max_face = vec![0usize; self.nodes.len()];
        for n in (0..self.nodes.len()).rev() {
            let node = &self.nodes[n];
            max_face[n] = if node.is_leaf() {
                self.order[node.first..node.end]
                    .iter()
                    .copied()
                    .max()
                    .unwrap_or(0)
            } else {
                max_face[node.left].max(max_face[node.right])
            };
        }
        let best = AtomicUsize::new(usize::MAX);
        let stop = AtomicBool::new(false);
        let found = (0..faces.len())
            .into_par_iter()
            .with_min_len(512)
            .map_init(
                || Vec::with_capacity(4 * usize::BITS as usize),
                |stack: &mut Vec<usize>, i| {
                    if i % 4096 == 0
                        && (cancelled.load(Ordering::Relaxed)
                            || std::time::Instant::now() >= deadline)
                    {
                        stop.store(true, Ordering::Relaxed);
                    }
                    if i > best.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                        return None;
                    }
                    let own = self.boxes[i];
                    let mut hit: Option<usize> = None;
                    stack.clear();
                    stack.push(0);
                    while let Some(n) = stack.pop() {
                        let node = &self.nodes[n];
                        if max_face[n] <= i || !node.bounds.overlaps(own) {
                            continue;
                        }
                        if node.is_leaf() {
                            for &j in &self.order[node.first..node.end] {
                                if j > i
                                    && hit.is_none_or(|h| j < h)
                                    && self.boxes[j].overlaps(own)
                                    && face_pair_conflict(faces[i], faces[j], vertices)
                                {
                                    hit = Some(j);
                                }
                            }
                        } else {
                            stack.push(node.right);
                            stack.push(node.left);
                        }
                    }
                    hit.map(|j| {
                        best.fetch_min(i, Ordering::Relaxed);
                        (i, j)
                    })
                },
            )
            .flatten()
            .min();
        if stop.load(Ordering::Relaxed) {
            budget.checkpoint()?;
        }
        Ok(found)
    }

    /// Sequential dual-tree candidate enumeration; admission now uses
    /// `first_conflict`, this remains the exhaustive-oracle reference.
    #[cfg_attr(not(test), allow(dead_code))]
    fn candidates(
        &self,
        budget: &mut WorkBudget,
        mut visit: impl FnMut(usize, usize) -> Result<()>,
    ) -> Result<()> {
        budget.checkpoint()?;
        if self.nodes.is_empty() {
            return Ok(());
        }
        // Self-pairs push three children; distinct pairs split one node at a
        // time. Median depth is <= usize::BITS, so this bounds pending DFS work
        // without storing O(candidate pairs). Refuse instead of reallocating.
        let stack_limit = 4 * usize::BITS as usize + 1;
        budget.charge(
            (stack_limit * std::mem::size_of::<(usize, usize)>()) as u64,
            0,
        )?;
        let mut pending: Vec<(usize, usize)> = Vec::new();
        pending
            .try_reserve_exact(stack_limit)
            .map_err(|_| error("resource_budget", "Triangle traversal allocation failed."))?;
        pending.push((0, 0));
        while let Some((a, b)) = pending.pop() {
            budget.charge(0, 1)?;
            let (left, right) = (&self.nodes[a], &self.nodes[b]);
            if !left.bounds.overlaps(right.bounds) {
                continue;
            }
            if left.is_leaf() && right.is_leaf() {
                for i in left.first..left.end {
                    // Distinct nodes here are disjoint subtrees. Self-node
                    // pairs use only the upper triangle: each face pair once.
                    let start = if a == b { i + 1 } else { right.first };
                    for j in start..right.end {
                        budget.charge(0, 1)?;
                        let (mut fi, mut fj) = (self.order[i], self.order[j]);
                        if !self.boxes[fi].overlaps(self.boxes[fj]) {
                            continue;
                        }
                        // Keep the former X-sweep's predicate argument order,
                        // including equal-X source-index ties. Defect discovery
                        // order may differ; located source face IDs stay exact.
                        if self.boxes[fi].min[0]
                            .total_cmp(&self.boxes[fj].min[0])
                            .then(fi.cmp(&fj))
                            .is_gt()
                        {
                            std::mem::swap(&mut fi, &mut fj);
                        }
                        visit(fi, fj)?;
                    }
                }
            } else {
                if pending.len() + 3 > stack_limit {
                    return Err(error(
                        "resource_budget",
                        "Triangle traversal depth exceeds its bounded stack.",
                    ));
                }
                if a == b {
                    pending.extend([
                        (left.right, left.right),
                        (left.left, left.right),
                        (left.left, left.left),
                    ]);
                } else if !left.is_leaf() && (right.is_leaf() || left.len() >= right.len()) {
                    pending.extend([(left.right, b), (left.left, b)]);
                } else {
                    pending.extend([(a, right.right), (a, right.left)]);
                }
            }
        }
        Ok(())
    }
}

fn profile_stage(start: Option<&std::time::Instant>, stage: &str, object: &str) {
    if let Some(start) = start {
        eprintln!(
            "fslicer_mesh_profile {}",
            serde_json::json!({"object":object,"stage":stage,"elapsed_s":start.elapsed().as_secs_f64()})
        );
    }
}

struct Topology {
    components: Vec<u32>,
    edges: Vec<[u32; 2]>,
    face_edges: Vec<[u32; 3]>,
    edge_faces: Vec<u8>,
    face_neighbours: Vec<[u32; 3]>,
    admission: MeshAdmission,
}

/// Push a located defect while below the listing limit; every defect is
/// counted by the caller regardless.
fn locate(admission: &mut MeshAdmission, code: &'static str, faces: Vec<u64>, vertices: Vec<u64>) {
    if admission.located.len() < MeshAdmission::LOCATED_LIMIT {
        admission.located.push(MeshDefect {
            code,
            faces,
            vertices,
        });
    }
}

fn topology(
    vertices: &[[f64; 3]],
    faces: &[[usize; 3]],
    object: &str,
    mode: Admission,
    self_intersection_key: String,
    budget: &mut WorkBudget,
) -> Result<Topology> {
    let profiling = std::env::var_os("FSLICER_PROFILE_MESH").map(|_| std::time::Instant::now());
    if faces.len() >= NONE as usize || vertices.len() >= NONE as usize {
        return Err(error(
            "resource_budget",
            "Mesh exceeds the 32-bit face/vertex index range.",
        ));
    }
    budget.charge(
        (faces.len() as u64)
            .checked_mul(96)
            .ok_or_else(|| error("resource_budget", "Topology allocation overflow."))?,
        faces.len() as u64,
    )?;
    // Degenerate faces (robust predicates) and duplicate faces (including
    // reversed duplicates). The former per-face loop refused at the first face
    // that was degenerate or repeated an earlier face; keep that precedence.
    let degenerate = faces
        .par_iter()
        .enumerate()
        .find_first(|(_, face)| projection(face.map(|j| vertices[j])).is_none())
        .map(|(i, _)| i);
    let mut keys = faces
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let mut key = *f;
            key.sort_unstable();
            (key, i as u32)
        })
        .collect::<Vec<_>>();
    keys.par_sort_unstable();
    // Within one key group indices ascend: the group's second face is the
    // first to repeat, reported with the occurrence immediately before it.
    let duplicate = keys
        .chunk_by(|x, y| x.0 == y.0)
        .filter(|group| group.len() > 1)
        .map(|group| (group[0].1 as usize, group[1].1 as usize))
        .min_by_key(|pair| pair.1);
    drop(keys);
    match (degenerate, duplicate) {
        (Some(i), d) if d.is_none_or(|(_, j)| i <= j) => {
            return Err(located(
                "degenerate_triangle",
                "Zero-area triangle under robust source predicates.",
                object,
                &[i],
            ));
        }
        (_, Some((previous, i))) => {
            return Err(located(
                "duplicate_face",
                "Duplicate source face, including reversed duplicates.",
                object,
                &[previous, i],
            ));
        }
        _ => {}
    }
    // Undirected edges: (low, high, face, forward) sorted, grouped in edge order.
    let mut incidences = Vec::new();
    incidences
        .try_reserve_exact(faces.len() * 3)
        .map_err(|_| error("resource_budget", "Edge index allocation failed."))?;
    for (i, face) in faces.iter().enumerate() {
        for j in 0..3 {
            let (a, b) = (face[j] as u32, face[(j + 1) % 3] as u32);
            incidences.push((a.min(b), a.max(b), i as u32, j as u8, a < b));
        }
    }
    incidences.par_sort_unstable();
    profile_stage(profiling.as_ref(), "edges_indexed", object);
    let mut admission = MeshAdmission {
        mode,
        faces: faces.len() as u64,
        vertices: vertices.len() as u64,
        edges: 0,
        boundary_edges: 0,
        nonmanifold_edges: 0,
        nonmanifold_vertices: 0,
        located: vec![],
        self_intersection: "clear",
    };
    let mut edges = Vec::new();
    let mut edge_faces = Vec::new();
    let mut face_edges = vec![[NONE; 3]; faces.len()];
    let mut face_neighbours = vec![[NONE; 3]; faces.len()];
    let mut start = 0;
    while start < incidences.len() {
        let (a, b) = (incidences[start].0, incidences[start].1);
        let mut end = start + 1;
        while end < incidences.len() && (incidences[end].0, incidences[end].1) == (a, b) {
            end += 1;
        }
        let group = &incidences[start..end];
        let edge = edges.len() as u32;
        edges.push([a, b]);
        edge_faces.push(u8::try_from(group.len()).unwrap_or(u8::MAX));
        for &(_, _, face, j, _) in group {
            face_edges[face as usize][j as usize] = edge;
        }
        let incident = || group.iter().map(|g| u64::from(g.2)).collect::<Vec<_>>();
        if group.len() != 2 {
            let code = if group.len() == 1 {
                admission.boundary_edges += 1;
                "boundary_edge"
            } else {
                admission.nonmanifold_edges += 1;
                "nonmanifold_edge"
            };
            if mode == Admission::Strict {
                // Count every defect before refusing, so the refusal reports
                // the whole mesh rather than only its first edge.
                for rest in incidences[end..].chunk_by(|x, y| (x.0, x.1) == (y.0, y.1)) {
                    match rest.len() {
                        1 => admission.boundary_edges += 1,
                        2 => {}
                        _ => admission.nonmanifold_edges += 1,
                    }
                }
                return Err(located(
                    code,
                    format!(
                        "Every source edge needs exactly two incident triangles; the mesh has {} boundary edge(s) and {} non-manifold edge(s) (>2 faces); first at vertices ({a}, {b}).",
                        admission.boundary_edges, admission.nonmanifold_edges
                    ),
                    object,
                    &group.iter().map(|g| g.2 as usize).collect::<Vec<_>>(),
                ));
            }
            locate(&mut admission, code, incident(), vec![u64::from(a), u64::from(b)]);
        } else if group[0].4 == group[1].4 {
            return Err(located(
                "inconsistent_orientation",
                "Adjacent faces traverse their shared edge in the same direction.",
                object,
                &[group[0].2 as usize, group[1].2 as usize],
            ));
        } else {
            let (f, g) = (group[0], group[1]);
            face_neighbours[f.2 as usize][f.3 as usize] = g.2;
            face_neighbours[g.2 as usize][g.3 as usize] = f.2;
        }
        start = end;
    }
    drop(incidences);
    admission.edges = edges.len() as u64;
    // Components over consistent two-face edges.
    let mut component = vec![u32::MAX; faces.len()];
    let mut next = 0;
    let mut stack = Vec::new();
    for i in 0..faces.len() {
        if component[i] != u32::MAX {
            continue;
        }
        component[i] = next;
        stack.push(i as u32);
        while let Some(j) = stack.pop() {
            for &k in &face_neighbours[j as usize] {
                if k != NONE && component[k as usize] == u32::MAX {
                    component[k as usize] = next;
                    stack.push(k);
                }
            }
        }
        next += 1;
    }
    budget.charge(0, faces.len() as u64)?;
    // Vertex fans: incident faces of one vertex must be connected through
    // neighbours that also contain the vertex. CSR incidence, stamp marks.
    let mut offsets = vec![0u32; vertices.len() + 1];
    for f in faces {
        for &v in f {
            offsets[v + 1] += 1;
        }
    }
    for v in 0..vertices.len() {
        offsets[v + 1] += offsets[v];
    }
    let mut fill = offsets.clone();
    let mut incident = vec![0u32; faces.len() * 3];
    for (i, f) in faces.iter().enumerate() {
        for &v in f {
            incident[fill[v] as usize] = i as u32;
            fill[v] += 1;
        }
    }
    drop(fill);
    let mut seen = vec![u32::MAX; faces.len()];
    for v in 0..vertices.len() {
        let around = &incident[offsets[v] as usize..offsets[v + 1] as usize];
        if around.is_empty() {
            continue;
        }
        let mut reached = 0;
        stack.clear();
        stack.push(around[0]);
        seen[around[0] as usize] = v as u32;
        while let Some(f) = stack.pop() {
            reached += 1;
            for &g in &face_neighbours[f as usize] {
                if g != NONE && seen[g as usize] != v as u32 && faces[g as usize].contains(&v) {
                    seen[g as usize] = v as u32;
                    stack.push(g);
                }
            }
        }
        if reached != around.len() {
            admission.nonmanifold_vertices += 1;
            let faces_around = around.iter().map(|&f| f as usize).collect::<Vec<_>>();
            if mode == Admission::Strict {
                return Err(located(
                    "nonmanifold_vertex",
                    "Disconnected incident face fans share one vertex.",
                    object,
                    &faces_around,
                ));
            }
            locate(
                &mut admission,
                "nonmanifold_vertex",
                faces_around.iter().map(|&f| f as u64).collect(),
                vec![v as u64],
            );
        }
    }
    drop(seen);
    drop(incident);
    drop(offsets);
    profile_stage(profiling.as_ref(), "manifold_checked", object);
    let reused = SELF_INTERSECTION_CLEAR
        .lock()
        .map(|cache| {
            cache
                .as_ref()
                .is_some_and(|set| set.contains(&self_intersection_key))
        })
        .unwrap_or(false);
    if reused {
        profile_stage(profiling.as_ref(), "intersections_reused", object);
    } else {
        let index = IntersectionIndex::new(
            faces.len(),
            |i| FaceBounds::triangle(faces[i].map(|v| vertices[v])),
            budget,
        )?;
        profile_stage(profiling.as_ref(), "intersection_index_built", object);
        if let Some((i, j)) = index.first_conflict(faces, vertices, budget)? {
            return Err(located(
                "self_intersection",
                "Source triangles overlap/intersect beyond their shared topological edge/vertex.",
                object,
                &[i, j],
            ));
        }
        if let Ok(mut cache) = SELF_INTERSECTION_CLEAR.lock() {
            cache.get_or_insert_with(HashSet::new).insert(self_intersection_key);
        }
        profile_stage(profiling.as_ref(), "intersections_checked", object);
    }
    Ok(Topology {
        components: component,
        edges,
        face_edges,
        edge_faces,
        face_neighbours,
        admission,
    })
}

/// Exact pair test with two topology fast paths that only remove work, never
/// change a verdict: a pair sharing an edge can meet beyond it only when the
/// fourth vertex is coplanar, and a pair sharing one vertex cannot meet beyond
/// it when either triangle's two other vertices lie strictly on one side of
/// the other's plane. Every remaining case runs the full `conflict` test.
fn face_pair_conflict(fa: [usize; 3], fb: [usize; 3], vertices: &[[f64; 3]]) -> bool {
    let a = fa.map(|v| vertices[v]);
    let b = fb.map(|v| vertices[v]);
    let shared = fa.iter().filter(|v| fb.contains(v)).count();
    if shared == 2 {
        let (Some(ja), Some(jb)) = (
            (0..3).find(|&k| !fb.contains(&fa[k])),
            (0..3).find(|&k| !fa.contains(&fb[k])),
        ) else {
            return conflict(a, b);
        };
        let d = b[jb];
        if plane(a, d) != 0. {
            return false;
        }
        // Coplanar across the shared edge (flat tessellations): the two
        // triangles meet only along it when their third vertices lie strictly
        // on opposite sides of the edge line in a non-degenerate projection.
        let (u, v) = (a[(ja + 1) % 3], a[(ja + 2) % 3]);
        if let Some(drop) = projection(a) {
            let (sa, sb) = (o2(u, v, a[ja], drop), o2(u, v, d, drop));
            if (sa > 0. && sb < 0.) || (sa < 0. && sb > 0.) {
                return false;
            }
        }
    } else if shared == 1 {
        let strictly_one_side = |t: [[f64; 3]; 3], f: [usize; 3], g: [usize; 3]| {
            let mut signs = [0f64; 2];
            let mut n = 0;
            for &v in &g {
                if !f.contains(&v) && n < 2 {
                    signs[n] = plane(t, vertices[v]);
                    n += 1;
                }
            }
            n == 2 && ((signs[0] > 0. && signs[1] > 0.) || (signs[0] < 0. && signs[1] < 0.))
        };
        if strictly_one_side(a, fa, fb) || strictly_one_side(b, fb, fa) {
            return false;
        }
        if coplanar_wedges_separated(fa, fb, &a, &b) {
            return false;
        }
    } else if shared == 0 && b.iter().all(|&p| plane(a, p) == 0.) && coplanar_separated(&a, &b) {
        return false;
    }
    conflict(a, b)
}

/// Two coplanar triangles with no shared vertex are disjoint when a line
/// along one of their six edges has that triangle's third vertex strictly on
/// one side and all three vertices of the other strictly on the other
/// (separating-axis test for convex polygons, exact orientation predicates
/// in a non-degenerate projection). A sufficient condition only: anything
/// else runs the full test. Flat tessellated faces (the grille's plate
/// top/bottom) produce most overlapping boxes, all of this kind.
fn coplanar_separated(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> bool {
    let Some(drop) = projection(*a) else {
        return false;
    };
    let separates = |t: &[[f64; 3]; 3], u: &[[f64; 3]; 3]| {
        (0..3).any(|k| {
            let (p, q, w) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
            let s = o2(p, q, w, drop);
            (s > 0. && u.iter().all(|&x| o2(p, q, x, drop) < 0.))
                || (s < 0. && u.iter().all(|&x| o2(p, q, x, drop) > 0.))
        })
    };
    separates(a, b) || separates(b, a)
}

/// Two coplanar triangles sharing exactly one vertex `c` meet only at `c`
/// when a line through `c` along one of the four edges leaving `c` has the
/// owning triangle's third vertex strictly on one side and both non-shared
/// vertices of the other triangle strictly on the other (each wedge at `c` is
/// convex). A sufficient condition only: anything else runs the full test.
fn coplanar_wedges_separated(
    fa: [usize; 3],
    fb: [usize; 3],
    a: &[[f64; 3]; 3],
    b: &[[f64; 3]; 3],
) -> bool {
    let (Some(ia), Some(ib)) = (
        (0..3).find(|&k| fb.contains(&fa[k])),
        (0..3).find(|&k| fa.contains(&fb[k])),
    ) else {
        return false;
    };
    if b.iter().any(|&p| plane(*a, p) != 0.) {
        return false;
    }
    let Some(drop) = projection(*a) else {
        return false;
    };
    let c = a[ia];
    let a_rest = [a[(ia + 1) % 3], a[(ia + 2) % 3]];
    let b_rest = [b[(ib + 1) % 3], b[(ib + 2) % 3]];
    let separates = |ray: [f64; 3], own: [f64; 3], other: [[f64; 3]; 2]| {
        let s = o2(c, ray, own, drop);
        let (t, u) = (o2(c, ray, other[0], drop), o2(c, ray, other[1], drop));
        (s > 0. && t < 0. && u < 0.) || (s < 0. && t > 0. && u > 0.)
    };
    separates(a_rest[0], a_rest[1], b_rest)
        || separates(a_rest[1], a_rest[0], b_rest)
        || separates(b_rest[0], b_rest[1], a_rest)
        || separates(b_rest[1], b_rest[0], a_rest)
}

#[cfg(test)]
mod broadphase_tests {
    use super::*;
    use crate::manufacturing::ResourceBudget;

    fn resources() -> ResourceBudget {
        ResourceBudget {
            memory_bytes: 16 * 1024 * 1024,
            max_input_bytes: 1024 * 1024,
            max_candidates: 1,
            wall_time_seconds: 10,
        }
    }
    fn budget() -> WorkBudget {
        WorkBudget::new(&resources()).unwrap()
    }

    #[test]
    fn hierarchy_candidates_equal_exhaustive_closed_box_pairs() {
        let mut input = Vec::new();
        for x in -2..=2 {
            for y in -2..=2 {
                input.push(FaceBounds {
                    min: [x as f64, y as f64, 0.],
                    max: [x as f64 + 1., y as f64 + 1., 0.],
                });
            }
        }
        input.extend([
            FaceBounds {
                min: [-20., -20., -20.],
                max: [20., 20., 20.],
            }, // spans every partition
            FaceBounds {
                min: [0., 0., 0.],
                max: [0., 0., 0.],
            }, // point contact
            FaceBounds {
                min: [0., -10., 0.],
                max: [0., 10., 0.],
            }, // edge contact
            FaceBounds {
                min: [-1., -1., -1.],
                max: [1., 1., 1.],
            },
            FaceBounds {
                min: [-1., -1., -1.],
                max: [1., 1., 1.],
            }, // coincident centers/boxes
            FaceBounds {
                min: [1., 0., 0.],
                max: [2., 1., 1.],
            },
            FaceBounds {
                min: [f64::from_bits(1_f64.to_bits() + 1), 0., 0.],
                max: [2., 1., 1.],
            },
            FaceBounds {
                min: [-0., -0., -0.],
                max: [0., 0., 0.],
            },
        ]);
        for axis in 0..3 {
            for reverse in [false, true] {
                let mut boxes = input
                    .iter()
                    .map(|b| FaceBounds {
                        min: std::array::from_fn(|k| b.min[(k + axis) % 3]),
                        max: std::array::from_fn(|k| b.max[(k + axis) % 3]),
                    })
                    .collect::<Vec<_>>();
                if reverse {
                    boxes.reverse();
                }
                let mut expected = BTreeSet::new();
                for i in 0..boxes.len() {
                    for j in i + 1..boxes.len() {
                        // Independent exhaustive oracle: strict separation in any axis
                        // is the only permitted reason to discard a closed-box pair.
                        let separated = (0..3).any(|k| {
                            boxes[i].max[k] < boxes[j].min[k] || boxes[j].max[k] < boxes[i].min[k]
                        });
                        if !separated {
                            expected.insert((i, j));
                        }
                    }
                }
                let mut work = budget();
                let index = IntersectionIndex::new(boxes.len(), |i| boxes[i], &mut work).unwrap();
                let mut actual = BTreeSet::new();
                index
                    .candidates(&mut work, |i, j| {
                        assert!(
                            actual.insert((i.min(j), i.max(j))),
                            "face pair visited twice"
                        );
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(actual, expected, "axis {axis}, reversed {reverse}");
            }
        }
    }

    #[test]
    fn hierarchy_allocation_work_and_cancellation_remain_bounded() {
        let bounds = |_| FaceBounds {
            min: [0.; 3],
            max: [1.; 3],
        };
        let index = IntersectionIndex::new(16, bounds, &mut budget()).unwrap();
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            index
                .candidates(&mut cancelled, |_, _| panic!(
                    "cancelled traversal must not visit a face"
                ))
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
}

#[cfg(test)]
mod pair_fast_path_tests {
    use super::*;

    /// Deterministic xorshift stream for reproducible random configurations.
    struct Stream(u64);
    impl Stream {
        fn next(&mut self, n: i64) -> i64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as i64
        }
    }

    /// The coplanar shared-edge, shared-vertex and disjoint-vertex fast paths
    /// only return "no conflict" early; on every generated configuration (flat
    /// and tilted planes, both edge directions, folded and overlapping pairs)
    /// the verdict equals the full exact `conflict` test.
    #[test]
    fn coplanar_fast_paths_never_change_the_exact_verdict() {
        let mut s = Stream(0x9e37_79b9_7f4a_7c15);
        let mut checked = [0usize; 3];
        let mut conflicts = [0usize; 3];
        for plane_kind in 0..3 {
            let lift = |x: i64, y: i64| -> [f64; 3] {
                let (x, y) = (x as f64, y as f64);
                match plane_kind {
                    0 => [x, y, 0.],
                    1 => [x, y, x + 2. * y],
                    _ => [x, 0.5 * y, y - 0.25 * x],
                }
            };
            for _ in 0..20_000 {
                let p: Vec<[f64; 3]> = (0..5).map(|_| lift(s.next(9) - 4, s.next(9) - 4)).collect();
                let degenerate = |t: [usize; 3]| projection(t.map(|i| p[i])).is_none();
                // Shared edge (0,1): consistent (reversed) and inconsistent order.
                for (fa, fb) in [([0, 1, 2], [1, 0, 3]), ([0, 1, 2], [0, 1, 3])] {
                    if degenerate(fa) || degenerate(fb) || p[2] == p[3] {
                        continue;
                    }
                    let fast = face_pair_conflict(fa, fb, &p);
                    let full = conflict(fa.map(|i| p[i]), fb.map(|i| p[i]));
                    assert_eq!(fast, full, "edge pair {:?} {:?} on {p:?}", fa, fb);
                    checked[0] += 1;
                    conflicts[0] += usize::from(full);
                }
                // No shared vertex (coplanar separating-axis fast path).
                let p6: Vec<[f64; 3]> = p
                    .iter()
                    .copied()
                    .chain(std::iter::once(lift(s.next(9) - 4, s.next(9) - 4)))
                    .collect();
                let (fa, fb) = ([0, 1, 2], [3, 4, 5]);
                if !(degenerate(fa)
                    || projection(fb.map(|i| p6[i])).is_none()
                    || fa.iter().any(|&i| fb.iter().any(|&j| p6[i] == p6[j])))
                {
                    let fast = face_pair_conflict(fa, fb, &p6);
                    let full = conflict(fa.map(|i| p6[i]), fb.map(|i| p6[i]));
                    assert_eq!(fast, full, "disjoint-vertex pair on {p6:?}");
                    checked[2] += 1;
                    conflicts[2] += usize::from(full);
                }
                // Shared vertex 0.
                let (fa, fb) = ([0, 1, 2], [0, 3, 4]);
                if degenerate(fa)
                    || degenerate(fb)
                    || [p[1], p[2]].iter().any(|q| *q == p[3] || *q == p[4])
                {
                    continue;
                }
                let fast = face_pair_conflict(fa, fb, &p);
                let full = conflict(fa.map(|i| p[i]), fb.map(|i| p[i]));
                assert_eq!(fast, full, "vertex pair on {p:?}");
                checked[1] += 1;
                conflicts[1] += usize::from(full);
            }
        }
        // Both verdicts occur in every family, so no branch is vacuous.
        for family in 0..3 {
            assert!(checked[family] > 10_000, "{checked:?}");
            assert!(
                conflicts[family] > 100 && conflicts[family] < checked[family] - 100,
                "{conflicts:?} of {checked:?}"
            );
        }
    }

    /// The parallel hierarchy build reproduces the sequential one exactly
    /// (same median splits, parent-first node order, child indices, face
    /// order and work units) on a random face set above the parallel cutoff.
    #[test]
    fn parallel_hierarchy_build_equals_the_sequential_build() {
        let mut s = Stream(0x2545_f491_4f6c_dd1d);
        let count = PARALLEL_BUILD_FACES + 7_777;
        let boxes: Vec<FaceBounds> = (0..count)
            .map(|_| {
                let p = |s: &mut Stream| {
                    [s.next(1000) as f64, s.next(1000) as f64, s.next(50) as f64]
                };
                FaceBounds::triangle([p(&mut s), p(&mut s), p(&mut s)])
            })
            .collect();
        let resources = crate::manufacturing::ResourceBudget {
            memory_bytes: 1 << 34,
            max_input_bytes: 1,
            max_candidates: 1,
            wall_time_seconds: 60,
        };
        let mut budget = WorkBudget::new(&resources).unwrap();
        let mut sequential = IntersectionIndex {
            boxes: boxes.clone(),
            order: (0..count).collect(),
            nodes: Vec::with_capacity(2 * count),
        };
        sequential.build(0, count, &mut budget).unwrap();
        // The sequential build charges one unit per face per node and four
        // more per face at every split.
        let sequential_work: u64 = sequential
            .nodes
            .iter()
            .map(|n| (n.end - n.first) as u64 * if n.is_leaf() { 1 } else { 5 })
            .sum();
        let mut order: Vec<usize> = (0..count).collect();
        let mut work = 0;
        let nodes = build_subtree(&boxes, &mut order, 0, &mut work, true);
        assert_eq!(order, sequential.order);
        assert_eq!(work, sequential_work);
        assert_eq!(nodes.len(), sequential.nodes.len());
        for (a, b) in nodes.iter().zip(&sequential.nodes) {
            assert_eq!((a.first, a.end, a.left, a.right), (b.first, b.end, b.left, b.right));
            assert_eq!((a.bounds.min, a.bounds.max), (b.bounds.min, b.bounds.max));
        }
    }
}
