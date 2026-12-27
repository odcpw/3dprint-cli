//! FM03 native edit kernels over one immutable parent and one budget-admitted candidate.
//!
//! The parent `ModelAsset` is borrowed and never mutated. The candidate is cloned from it
//! once, after its resident bytes are admitted. Kernels take PARENT-indexed exact face sets
//! and map them onto the candidate through `FaceMapping`; a face removed by an earlier
//! operation is refused, never silently replaced. Positions stay mesh-local f64; every
//! limit is evaluated in world millimetres under the actual object transform. Kernels never
//! write triangle rows, materials or authored corner attributes of kept faces.
mod deform;
mod deform_gap;
pub use deform::{MovingSide, OffsetParams, OffsetResult, local_offset};
pub use deform_gap::{
    GAP_SCHEMA, GapExample, GapOptions, GapReport, PairStatus, check_protected_gap,
    require_separation,
};
mod cut;
mod inflate;
pub use inflate::{
    INFLATE_REPORT_SCHEMA, InflateParams, InflateReport, InflateResult, LocatedSample, Permit,
    GateStats, PermitProtected, PermitReport, ThicknessStats, WallSource, inflate, inflate_gate,
    verify_wall_source,
};
pub mod construct_primitive;
pub mod construct_holes;
pub mod construct_kernel;
pub use construct_kernel::{ConstructOp, ConstructOutput, ConstructReport, GeneratedFaceSource, KernelLimits, construct_mesh};
pub use construct_primitive::{PrimitiveParams, PrimitiveShape, ProfileRing, construct_primitive};
mod remove;
mod repair;
mod repair_apply;
pub(crate) mod repair_flap;
pub(crate) mod repair_stitch;
mod smooth;
mod transform;

pub use cut::{
    Closure, CutParams, CutPlane, CutReport, CutResult, FaceOrigin, GeneratedRole, GeneratedStyle,
    KeepSide, LoopReport, SplitCornerTrace, cut_mesh,
};
pub use remove::remove_components;
pub use repair::RepairParams;
pub use repair_apply::repair;
pub use repair_stitch::{ProtectedEdge, StitchRequest};
pub use smooth::{TAUBIN_LAMBDA, TAUBIN_MU, TaubinParams, smooth};
pub use transform::{
    PlaceParams, SimilarityParams, SimilarityStore, TransformParams, place, similarity, transform,
};

use super::mesh::{
    Mesh, ModelAsset, ModelError, ModelObject, ModelResult, Texture,
};
use super::select::FaceSet;
use super::spatial::FaceRef;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub const EDIT_EFFECT_SCHEMA: &str = "3dp/model-edit-effect/1";
const FACE_BYTES: u64 = size_of::<FaceRef>() as u64;
/// Conservative per-entry overhead of a JSON object map beyond its key `String` and value
/// slot: hash index/bucket and ordering bookkeeping.
const JSON_MAP_ENTRY_OVERHEAD: u64 = 32;
/// JSON object maps expose no capacity; charge this many slots per entry for growth slack.
const JSON_MAP_SLACK: u64 = 2;
/// Nesting beyond serde_json's default parse limit (128) is refused rather than recursed.
const MAX_JSON_DEPTH: usize = 256;
/// Estimated bytes per entry of a transient hash map/set (key, value and table overhead).
const HASH_ENTRY_BYTES: u64 = 64;

// ------------------------------------------------------------------ errors

fn edit_error(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "The candidate was not published. Correct the located input or supply an explicit sufficient budget, then repeat against the same parent.".into();
    e
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    edit_error("edit_invalid", field, message, 2)
}
fn budget(field: &str) -> ModelError {
    edit_error(
        "edit_budget_exceeded",
        field,
        format!("Edit work exceeds {field}"),
        2,
    )
}
fn mapping_invalid(face: FaceRef, why: &str) -> ModelError {
    edit_error(
        "edit_mapping_invalid",
        "faces",
        format!(
            "object {} mesh {} face {} is not a face of the parent: {why}",
            face.object, face.mesh, face.face
        ),
        2,
    )
}
fn violated(object: usize, face: usize, what: &str) -> ModelError {
    edit_error(
        "edit_preservation_violated",
        "candidate",
        format!("object {object} parent face {face}: {what}"),
        1,
    )
}

// ------------------------------------------------------------------ limits and work

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EditLimits {
    /// Resident parent + candidate + mapping + loaded sets + kernel scratch (estimated).
    pub max_bytes: u64,
    pub max_work_steps: u64,
    pub max_elapsed_ms: u64,
    pub max_realized_meshes: usize,
    pub max_examples: usize,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}

impl Default for EditLimits {
    fn default() -> Self {
        Self {
            max_bytes: 1024 * 1024 * 1024,
            max_work_steps: 200_000_000,
            max_elapsed_ms: 30_000,
            max_realized_meshes: 64,
            max_examples: 16,
            cancellation: None,
        }
    }
}

/// Bounded work: cumulative resident-byte admission before allocation, work steps, deadline
/// and cancellation. A refused admission does not change the resident count.
pub struct Work {
    start: Instant,
    limits: EditLimits,
    steps: u64,
    resident: u64,
    peak: u64,
}

impl Work {
    pub fn new(limits: &EditLimits) -> ModelResult<Self> {
        if limits.max_bytes == 0 || limits.max_work_steps == 0 || limits.max_elapsed_ms == 0 {
            return Err(invalid(
                "limits",
                "max_bytes, max_work_steps and max_elapsed_ms must be positive",
            ));
        }
        if limits.max_examples > 256 {
            return Err(invalid("limits.max_examples", "at most 256 examples"));
        }
        let work = Self {
            start: Instant::now(),
            limits: limits.clone(),
            steps: 0,
            resident: 0,
            peak: 0,
        };
        work.check()?;
        Ok(work)
    }

    pub fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(edit_error(
                "edit_cancelled",
                "cancellation",
                "Edit was cancelled",
                130,
            ));
        }
        if self.remaining_ms() == 0 {
            return Err(budget("max_elapsed_ms"));
        }
        Ok(())
    }

    pub fn step(&mut self, n: u64) -> ModelResult<()> {
        let before = self.steps;
        let after = before.saturating_add(n);
        if after > self.limits.max_work_steps {
            return Err(budget("max_work_steps"));
        }
        self.steps = after;
        if before >> 12 != after >> 12 {
            self.check()?;
        }
        Ok(())
    }

    pub fn admit(&mut self, bytes: u64) -> ModelResult<()> {
        let total = self
            .resident
            .checked_add(bytes)
            .filter(|&t| t <= self.limits.max_bytes)
            .ok_or_else(|| budget("max_bytes"))?;
        self.resident = total;
        self.peak = self.peak.max(total);
        Ok(())
    }

    pub fn release(&mut self, bytes: u64) {
        self.resident = self.resident.saturating_sub(bytes);
    }

    /// An empty vector with exactly `capacity` reserved, admitted before it is allocated.
    pub fn vec<T>(&mut self, capacity: usize) -> ModelResult<Vec<T>> {
        self.admit((capacity as u64).saturating_mul(size_of::<T>() as u64))?;
        let mut v = Vec::new();
        v.try_reserve_exact(capacity)
            .map_err(|_| budget("allocation"))?;
        Ok(v)
    }

    pub fn limits(&self) -> &EditLimits {
        &self.limits
    }
    pub fn steps(&self) -> u64 {
        self.steps
    }
    pub fn resident_bytes(&self) -> u64 {
        self.resident
    }
    pub fn peak_bytes(&self) -> u64 {
        self.peak
    }
    pub fn remaining_bytes(&self) -> u64 {
        self.limits.max_bytes.saturating_sub(self.resident)
    }
    pub fn remaining_ms(&self) -> u64 {
        let used = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.limits.max_elapsed_ms.saturating_sub(used)
    }
}

// ------------------------------------------------------------------ resident estimates

fn mul(n: usize, width: usize) -> ModelResult<u64> {
    (n as u64)
        .checked_mul(width as u64)
        .ok_or_else(|| budget("max_bytes"))
}
fn sum(parts: &[u64]) -> ModelResult<u64> {
    parts
        .iter()
        .try_fold(0_u64, |a, &b| a.checked_add(b))
        .ok_or_else(|| budget("max_bytes"))
}

/// Heap bytes owned by a JSON value, excluding its own inline `Value` slot, which the
/// container (a parent array's capacity, a map entry, or the enclosing struct) pays for.
fn json_owned_bytes(value: &serde_json::Value, depth: usize) -> ModelResult<u64> {
    use serde_json::Value;
    if depth > MAX_JSON_DEPTH {
        return Err(invalid(
            "materials",
            format!("JSON nesting deeper than {MAX_JSON_DEPTH} is not admitted"),
        ));
    }
    let value_slot = size_of::<Value>();
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(0),
        Value::String(s) => Ok(s.capacity() as u64),
        Value::Array(items) => items
            .iter()
            .try_fold(mul(items.capacity(), value_slot)?, |total, item| {
                sum(&[total, json_owned_bytes(item, depth + 1)?])
            }),
        Value::Object(map) => {
            let entry = (size_of::<String>() + value_slot) as u64 + JSON_MAP_ENTRY_OVERHEAD;
            let slots = (map.len() as u64)
                .checked_mul(JSON_MAP_SLACK)
                .and_then(|n| n.checked_mul(entry))
                .ok_or_else(|| budget("max_bytes"))?;
            map.iter().try_fold(slots, |total, (key, item)| {
                sum(&[
                    total,
                    key.capacity() as u64,
                    json_owned_bytes(item, depth + 1)?,
                ])
            })
        }
    }
}

/// Conservative resident bytes of a standalone `serde_json::Value` (its slot plus everything
/// it owns): array/string capacity, map entries with slack and index overhead, recursively,
/// with checked arithmetic and no allocation. Refuses nesting deeper than 256.
pub fn json_resident_bytes(value: &serde_json::Value) -> ModelResult<u64> {
    sum(&[
        size_of::<serde_json::Value>() as u64,
        json_owned_bytes(value, 0)?,
    ])
}

/// Header slots of a vector at its capacity.
fn slots<T>(v: &[T], capacity: usize) -> ModelResult<u64> {
    debug_assert!(capacity >= v.len());
    mul(capacity, size_of::<T>())
}

fn mesh_resident_bytes(m: &Mesh) -> ModelResult<u64> {
    sum(&[
        m.id.capacity() as u64,
        slots(&m.positions, m.positions.capacity())?,
        slots(&m.triangles, m.triangles.capacity())?,
        m.corner_normals
            .as_ref()
            .map_or(Ok(0), |v| slots(v, v.capacity()))?,
        m.corner_uv0
            .as_ref()
            .map_or(Ok(0), |v| slots(v, v.capacity()))?,
        m.corner_colours
            .as_ref()
            .map_or(Ok(0), |v| slots(v, v.capacity()))?,
        slots(&m.face_materials, m.face_materials.capacity())?,
    ])
}

/// Allowance for the realized copy's new id suffix ("~object<n>" plus disambiguation).
const REALIZED_ID_BYTES: u64 = 64;

/// What `realize_object` adds: the copied buffers, one more `Mesh` slot in `meshes`, one
/// `RealizedMesh` record and the new id suffix.
fn realized_mesh_bytes(m: &Mesh) -> ModelResult<u64> {
    sum(&[
        mesh_resident_bytes(m)?,
        size_of::<Mesh>() as u64,
        size_of::<RealizedMesh>() as u64,
        REALIZED_ID_BYTES,
    ])
}

/// Conservative resident estimate of an owned `ModelAsset`: every vector and string at its
/// CAPACITY (a bounded clone reserves exactly the length, so admitting the parent's capacity
/// for the clone is also conservative), struct slots at the capacity of their containing
/// vectors, texture bytes, and material JSON by `json_resident_bytes` structure. Allocator
/// bookkeeping is not measured. Used for the parent, the candidate clone and realized meshes.
pub fn asset_resident_bytes(asset: &ModelAsset) -> ModelResult<u64> {
    let mut total = sum(&[
        size_of::<ModelAsset>() as u64,
        slots(&asset.meshes, asset.meshes.capacity())?,
        slots(&asset.objects, asset.objects.capacity())?,
        slots(&asset.materials, asset.materials.capacity())?,
        slots(&asset.textures, asset.textures.capacity())?,
        slots(&asset.diagnostics, asset.diagnostics.capacity())?,
    ])?;
    let mut add = |n: u64| -> ModelResult<()> {
        total = total.checked_add(n).ok_or_else(|| budget("max_bytes"))?;
        Ok(())
    };
    for mesh in &asset.meshes {
        add(mesh_resident_bytes(mesh)?)?;
    }
    for object in &asset.objects {
        add(sum(&[
            object.id.capacity() as u64,
            object.name.capacity() as u64,
        ])?)?;
    }
    for material in &asset.materials {
        // The definition's own Value slot is inside the Material slot counted above.
        add(sum(&[
            material.name.capacity() as u64,
            json_owned_bytes(&material.definition, 0)?,
        ])?)?;
    }
    for texture in &asset.textures {
        add(sum(&[
            texture.name.capacity() as u64,
            texture.mime_type.capacity() as u64,
            texture.bytes.capacity() as u64,
        ])?)?;
    }
    for d in &asset.diagnostics {
        add(sum(&[
            d.code.capacity() as u64,
            d.message.capacity() as u64,
        ])?)?;
    }
    Ok(total)
}

// ------------------------------------------------------------------ bounded clone

fn clone_slice<T: Clone>(src: &[T]) -> ModelResult<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(src.len())
        .map_err(|_| budget("allocation"))?;
    v.extend_from_slice(src);
    Ok(v)
}
fn clone_optional<T: Clone>(src: &Option<Vec<T>>) -> ModelResult<Option<Vec<T>>> {
    src.as_deref().map(clone_slice).transpose()
}
/// Caller admits `mesh_resident_bytes` first.
fn clone_mesh(m: &Mesh, work: &mut Work) -> ModelResult<Mesh> {
    work.step(m.positions.len() as u64 + m.triangles.len() as u64)?;
    Ok(Mesh {
        id: m.id.clone(),
        positions: clone_slice(&m.positions)?,
        triangles: clone_slice(&m.triangles)?,
        corner_normals: clone_optional(&m.corner_normals)?,
        corner_uv0: clone_optional(&m.corner_uv0)?,
        corner_colours: clone_optional(&m.corner_colours)?,
        face_materials: clone_slice(&m.face_materials)?,
    })
}
/// Caller admits `asset_resident_bytes` first.
fn clone_asset(parent: &ModelAsset, work: &mut Work) -> ModelResult<ModelAsset> {
    let mut meshes = Vec::new();
    meshes
        .try_reserve_exact(parent.meshes.len())
        .map_err(|_| budget("allocation"))?;
    for m in &parent.meshes {
        work.check()?;
        meshes.push(clone_mesh(m, work)?);
    }
    let mut textures = Vec::new();
    textures
        .try_reserve_exact(parent.textures.len())
        .map_err(|_| budget("allocation"))?;
    for t in &parent.textures {
        work.step(1 + t.bytes.len() as u64 / 4096)?;
        textures.push(Texture {
            name: t.name.clone(),
            mime_type: t.mime_type.clone(),
            bytes: clone_slice(&t.bytes)?,
        });
    }
    work.step((parent.objects.len() + parent.materials.len() + parent.diagnostics.len()) as u64)?;
    Ok(ModelAsset {
        meshes,
        objects: clone_slice(&parent.objects)?,
        materials: clone_slice(&parent.materials)?,
        textures,
        source_to_mm_z_up: parent.source_to_mm_z_up,
        normalization: parent.normalization,
        diagnostics: clone_slice(&parent.diagnostics)?,
    })
}

// ------------------------------------------------------------------ face mapping

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectMapping {
    pub parent_mesh: usize,
    pub current_mesh: usize,
    /// Face count of `parent_mesh` in the parent.
    pub parent_faces: usize,
    /// Sorted unique PARENT face indices removed so far. Vertices are never compacted.
    pub removed: Vec<usize>,
}

/// Parent face references to current candidate references, one entry per parent object
/// (object indices are stable). Composes across kernels; unchanged faces map by identity.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FaceMapping {
    objects: Vec<ObjectMapping>,
}

fn object_mapping(parent: &ModelAsset, object: &ModelObject) -> ObjectMapping {
    ObjectMapping {
        parent_mesh: object.mesh,
        current_mesh: object.mesh,
        parent_faces: parent
            .meshes
            .get(object.mesh)
            .map_or(0, |m| m.triangles.len()),
        removed: Vec::new(),
    }
}

impl FaceMapping {
    pub fn identity(parent: &ModelAsset) -> Self {
        Self {
            objects: parent
                .objects
                .iter()
                .map(|o| object_mapping(parent, o))
                .collect(),
        }
    }

    fn bounded_identity(parent: &ModelAsset, work: &mut Work) -> ModelResult<Self> {
        let mut objects = work.vec::<ObjectMapping>(parent.objects.len())?;
        work.step(parent.objects.len() as u64)?;
        objects.extend(parent.objects.iter().map(|o| object_mapping(parent, o)));
        Ok(Self { objects })
    }

    pub fn objects(&self) -> &[ObjectMapping] {
        &self.objects
    }
    pub fn is_identity(&self) -> bool {
        self.objects
            .iter()
            .all(|m| m.current_mesh == m.parent_mesh && m.removed.is_empty())
    }
    pub fn removed_faces(&self) -> u64 {
        self.objects.iter().map(|m| m.removed.len() as u64).sum()
    }

    pub fn map(&self, parent_face: FaceRef) -> Option<FaceRef> {
        self.try_map(parent_face).ok().flatten()
    }

    pub fn try_map(&self, parent_face: FaceRef) -> ModelResult<Option<FaceRef>> {
        let m = self
            .objects
            .get(parent_face.object)
            .ok_or_else(|| mapping_invalid(parent_face, "no such object"))?;
        if parent_face.mesh != m.parent_mesh {
            return Err(mapping_invalid(
                parent_face,
                "object places a different mesh",
            ));
        }
        if parent_face.face >= m.parent_faces {
            return Err(mapping_invalid(parent_face, "face index out of range"));
        }
        Ok(match m.removed.binary_search(&parent_face.face) {
            Ok(_) => None,
            Err(rank) => Some(FaceRef {
                object: parent_face.object,
                mesh: m.current_mesh,
                face: parent_face.face - rank,
            }),
        })
    }

    pub fn record_removed(&mut self, object: usize, parent_faces: &[usize]) -> ModelResult<()> {
        let m = self
            .objects
            .get_mut(object)
            .ok_or_else(|| invalid("object", format!("object {object} does not exist")))?;
        for (i, &f) in parent_faces.iter().enumerate() {
            if f >= m.parent_faces || (i > 0 && parent_faces[i - 1] >= f) {
                return Err(invalid(
                    "faces",
                    "removed parent faces must be in range, sorted and unique",
                ));
            }
            if m.removed.binary_search(&f).is_ok() {
                return Err(edit_error(
                    "edit_selection_removed",
                    "faces",
                    format!("object {object} parent face {f} was already removed"),
                    2,
                ));
            }
        }
        let mut merged = Vec::new();
        merged
            .try_reserve_exact(m.removed.len() + parent_faces.len())
            .map_err(|_| budget("allocation"))?;
        let (mut i, mut j) = (0, 0);
        while i < m.removed.len() || j < parent_faces.len() {
            if j == parent_faces.len() || (i < m.removed.len() && m.removed[i] < parent_faces[j]) {
                merged.push(m.removed[i]);
                i += 1;
            } else {
                merged.push(parent_faces[j]);
                j += 1;
            }
        }
        m.removed = merged;
        Ok(())
    }
}

// ------------------------------------------------------------------ effects

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealizedMesh {
    pub object: usize,
    pub from_mesh: usize,
    pub to_mesh: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditExample {
    pub kind: String,
    pub parent_face: Option<FaceRef>,
    pub face: Option<FaceRef>,
    pub detail: String,
}

/// How a declared whole-object similarity is stored on the candidate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MappingStore {
    /// Only the object (instance) transform changes; mesh-local positions stay byte-identical.
    #[default]
    Instance,
    /// The total transform is baked into mesh-local positions with the exact arithmetic of
    /// `world`; the object transform becomes the identity.
    Bake,
}

/// One whole-object similarity (rigid motion and/or uniform scale) declared by an edit. It is
/// the ONLY way a protected face may change world position: protected faces stay unchanged up
/// to this recorded, independently re-verified mapping (FM14 ordering fix).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredMapping {
    pub object: usize,
    pub store: MappingStore,
    /// The declared world-space similarity W (applied after the parent's object transform).
    pub world_mm: super::mesh::Matrix4,
    pub uniform_scale: f64,
    pub parent_transform: super::mesh::Matrix4,
    /// The candidate's object transform: `W * parent_transform` (instance) or identity (bake).
    pub child_transform: super::mesh::Matrix4,
    /// Bake only: the exact total transform applied to every parent mesh-local position.
    pub baked_matrix: Option<super::mesh::Matrix4>,
}

/// The positive uniform scale of a similarity (s * rotation, det > 0), else None. Tolerance is
/// relative and only screens rounding of an honestly composed rotation.
pub fn similarity_scale(m: &super::mesh::Matrix4) -> Option<f64> {
    if !m.iter().flatten().all(|v| v.is_finite()) || m[3] != [0.0, 0.0, 0.0, 1.0] {
        return None;
    }
    let col = |j: usize| [m[0][j], m[1][j], m[2][j]];
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let (c0, c1, c2) = (col(0), col(1), col(2));
    let s2 = dot(c0, c0);
    if !(s2.is_finite() && s2 > 0.0) {
        return None;
    }
    let tol = 1e-9 * s2;
    if (dot(c1, c1) - s2).abs() > tol
        || (dot(c2, c2) - s2).abs() > tol
        || dot(c0, c1).abs() > tol
        || dot(c0, c2).abs() > tol
        || dot(c1, c2).abs() > tol
    {
        return None;
    }
    let det = c0[0] * (c1[1] * c2[2] - c1[2] * c2[1]) - c1[0] * (c0[1] * c2[2] - c0[2] * c2[1])
        + c2[0] * (c0[1] * c1[2] - c0[2] * c1[1]);
    (det > 0.0).then(|| s2.sqrt())
}

/// Compact actual outcome of one operation; never contains face arrays.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub schema: String,
    pub operation: String,
    pub objects: Vec<usize>,
    pub objects_total: u64,
    pub selected_faces: u64,
    pub moved_groups: u64,
    pub moved_vertices: u64,
    pub removed_faces: u64,
    pub max_world_displacement_mm: f64,
    pub realized_meshes: Vec<RealizedMesh>,
    pub pins: BTreeMap<String, u64>,
    pub stale_authored_normals: u64,
    pub iterations: u32,
    pub work_steps: u64,
    pub peak_bytes: u64,
    pub intersections: String,
    pub examples: Vec<EditExample>,
    pub examples_truncated: bool,
    /// Whole-object similarity mappings this operation declared (protected faces move only
    /// through these).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mappings: Vec<DeclaredMapping>,
}

const MAX_EFFECT_OBJECTS: usize = 64;

impl Effect {
    pub fn new(operation: &str) -> Self {
        Self {
            schema: EDIT_EFFECT_SCHEMA.into(),
            operation: operation.into(),
            intersections: "unchecked".into(),
            ..Self::default()
        }
    }
    /// Record an operated object once (listed up to 64, always counted).
    pub fn add_object(&mut self, object: usize) {
        if self.objects.contains(&object) {
            return;
        }
        self.objects_total += 1;
        if self.objects.len() < MAX_EFFECT_OBJECTS {
            self.objects.push(object);
        }
    }
    pub fn note(&mut self, max_examples: usize, example: EditExample) {
        if self.examples.len() < max_examples {
            self.examples.push(example);
        } else {
            self.examples_truncated = true;
        }
    }
    pub fn pin(&mut self, reason: &str, n: u64) {
        if n > 0 {
            *self.pins.entry(reason.to_string()).or_insert(0) += n;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreservationReport {
    pub objects: u64,
    pub kept_faces_compared: u64,
    pub corners_compared: u64,
    pub removed_faces: u64,
    pub changed_corners: u64,
    pub transforms_changed: u64,
}

// ------------------------------------------------------------------ candidate

pub struct Candidate<'a> {
    parent: &'a ModelAsset,
    asset: ModelAsset,
    mapping: FaceMapping,
    /// Parent-indexed protected faces.
    protected: FaceSet,
    /// Parent-indexed union of every selection mapped by a kernel.
    allowed: FaceSet,
    work: Work,
    realized: Vec<RealizedMesh>,
    /// Declared whole-object similarity mappings, at most one per object.
    declared: Vec<DeclaredMapping>,
    failed: bool,
}

pub struct CandidateParts {
    pub asset: ModelAsset,
    pub mapping: FaceMapping,
    pub allowed: FaceSet,
    pub realized: Vec<RealizedMesh>,
    pub work_steps: u64,
    pub peak_bytes: u64,
}

impl<'a> Candidate<'a> {
    pub fn new(
        parent: &'a ModelAsset,
        protected: FaceSet,
        limits: &EditLimits,
    ) -> ModelResult<Self> {
        let mut work = Work::new(limits)?;
        let resident = asset_resident_bytes(parent)?;
        work.admit(resident)?; // the loaded parent
        work.admit(protected.allocated_bytes())?;
        let mapping = FaceMapping::bounded_identity(parent, &mut work)?;
        for (i, &f) in protected.faces().iter().enumerate() {
            if i % 4096 == 0 {
                work.step(4096)?;
            }
            mapping.try_map(f)?;
        }
        work.admit(resident)?; // the candidate clone
        let asset = clone_asset(parent, &mut work)?;
        Ok(Self {
            parent,
            asset,
            mapping,
            protected,
            allowed: FaceSet::default(),
            work,
            realized: Vec::new(),
            declared: Vec::new(),
            failed: false,
        })
    }

    /// Declared whole-object similarity mappings of this candidate (protected faces may move
    /// only through these).
    pub fn declared_mappings(&self) -> &[DeclaredMapping] {
        &self.declared
    }
    pub(crate) fn declared_for(&self, object: usize) -> Option<&DeclaredMapping> {
        self.declared.iter().find(|d| d.object == object)
    }
    pub(crate) fn declare(&mut self, mapping: DeclaredMapping) {
        if let Some(existing) = self.declared.iter_mut().find(|d| d.object == mapping.object) {
            *existing = mapping;
        } else {
            self.declared.push(mapping);
        }
    }

    pub fn parent(&self) -> &'a ModelAsset {
        self.parent
    }
    pub fn asset(&self) -> &ModelAsset {
        &self.asset
    }
    pub fn mapping(&self) -> &FaceMapping {
        &self.mapping
    }
    pub fn protected(&self) -> &FaceSet {
        &self.protected
    }
    pub fn allowed(&self) -> &FaceSet {
        &self.allowed
    }
    pub fn realized(&self) -> &[RealizedMesh] {
        &self.realized
    }
    pub fn work(&self) -> &Work {
        &self.work
    }
    pub fn work_mut(&mut self) -> &mut Work {
        &mut self.work
    }
    pub fn is_failed(&self) -> bool {
        self.failed
    }

    fn usable(&self) -> ModelResult<()> {
        if self.failed {
            return Err(edit_error(
                "edit_candidate_failed",
                "candidate",
                "A kernel failed on this candidate; discard it and start again from the parent",
                2,
            ));
        }
        Ok(())
    }

    /// `parent_faces` is borrowed: its allocation is owned and accounted by the caller.
    /// Admits the returned current-indexed set (exactly `allocated_bytes()` of it, which the
    /// calling kernel releases when it succeeds) and the retained growth of `allowed`.
    pub fn map_selection(&mut self, parent_faces: &FaceSet) -> ModelResult<FaceSet> {
        self.usable()?;
        self.work.check()?;
        let mut out = self.work.vec::<FaceRef>(parent_faces.len())?;
        for (i, &f) in parent_faces.faces().iter().enumerate() {
            if i % 4096 == 0 {
                self.work.step(4096)?;
            }
            match self.mapping.try_map(f)? {
                Some(current) => out.push(current),
                None => {
                    return Err(edit_error(
                        "edit_selection_removed",
                        "faces",
                        format!(
                            "object {} parent face {} was removed by an earlier operation",
                            f.object, f.face
                        ),
                        2,
                    ));
                }
            }
        }
        let current = FaceSet::from_sorted_unique(&self.asset, out)?;
        // Admit the union's worst case before it is built; afterwards keep exactly what the
        // union actually retains (it may shrink its buffer, e.g. for repeated selections).
        let grown = (self.allowed.len() as u64)
            .saturating_add(parent_faces.len() as u64)
            .saturating_mul(FACE_BYTES);
        self.work.admit(grown)?;
        let old = self.allowed.allocated_bytes();
        self.allowed = self.allowed.union(parent_faces)?;
        let retained = self.allowed.allocated_bytes();
        if retained > grown {
            self.work.admit(retained - grown)?;
        } else {
            self.work.release(grown - retained);
        }
        self.work.release(old);
        Ok(current)
    }

    pub fn realize_object(&mut self, object: usize) -> ModelResult<Option<usize>> {
        self.usable()?;
        let mesh = self
            .asset
            .objects
            .get(object)
            .ok_or_else(|| invalid("object", format!("object {object} does not exist")))?
            .mesh;
        let shared = self
            .asset
            .objects
            .iter()
            .enumerate()
            .any(|(i, o)| i != object && o.mesh == mesh);
        if !shared {
            return Ok(None);
        }
        if self.realized.len() >= self.work.limits.max_realized_meshes {
            return Err(budget("max_realized_meshes"));
        }
        self.work
            .admit(realized_mesh_bytes(&self.asset.meshes[mesh])?)?;
        let mut copy = clone_mesh(&self.asset.meshes[mesh], &mut self.work)?;
        let mut id = format!("{}~object{object}", copy.id);
        while self.asset.meshes.iter().any(|m| m.id == id) {
            id.push('~');
        }
        copy.id = id;
        self.asset
            .meshes
            .try_reserve_exact(1)
            .map_err(|_| budget("allocation"))?;
        self.realized
            .try_reserve_exact(1)
            .map_err(|_| budget("allocation"))?;
        self.asset.meshes.push(copy);
        let to = self.asset.meshes.len() - 1;
        self.asset.objects[object].mesh = to;
        self.mapping.objects[object].current_mesh = to;
        self.realized.push(RealizedMesh {
            object,
            from_mesh: mesh,
            to_mesh: to,
        });
        Ok(Some(to))
    }

    /// Independent final check of the candidate against the parent through the mapping; it
    /// does not trust any kernel's own accounting. A violation marks the candidate failed.
    pub fn verify_preservation(&mut self) -> ModelResult<PreservationReport> {
        self.usable()?;
        let result = self.verify();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn verify(&mut self) -> ModelResult<PreservationReport> {
        let (parent, asset, mapping, work) =
            (self.parent, &self.asset, &self.mapping, &mut self.work);
        let (protected, allowed) = (&self.protected, &self.allowed);
        let structure = |what: &str| {
            edit_error(
                "edit_preservation_violated",
                "candidate",
                format!("candidate {what} differ from the parent"),
                1,
            )
        };
        if asset.objects.len() != parent.objects.len()
            || mapping.objects.len() != parent.objects.len()
        {
            return Err(structure("objects"));
        }
        if asset.materials != parent.materials {
            return Err(structure("materials"));
        }
        work.step(
            parent
                .textures
                .iter()
                .map(|t| t.bytes.len() as u64 / 4096 + 1)
                .sum(),
        )?;
        if asset.textures != parent.textures {
            return Err(structure("textures"));
        }
        if asset.source_to_mm_z_up != parent.source_to_mm_z_up
            || asset.normalization != parent.normalization
        {
            return Err(structure("frame conversions"));
        }
        let mut report = PreservationReport {
            objects: parent.objects.len() as u64,
            removed_faces: mapping.removed_faces(),
            ..PreservationReport::default()
        };
        // Objects placing one current mesh must agree on its parent and removals.
        let mut owner: BTreeMap<usize, usize> = BTreeMap::new();
        for (o, m) in mapping.objects.iter().enumerate() {
            let object = &asset.objects[o];
            let original = &parent.objects[o];
            if object.mesh != m.current_mesh
                || m.parent_mesh != original.mesh
                || object.id != original.id
                || object.name != original.name
            {
                return Err(violated(o, 0, "object identity or mesh binding changed"));
            }
            let current_faces = asset
                .meshes
                .get(m.current_mesh)
                .map_or(usize::MAX, |x| x.triangles.len());
            if current_faces != m.parent_faces - m.removed.len() {
                return Err(violated(
                    o,
                    0,
                    "current face count disagrees with the mapping",
                ));
            }
            if let Some(&first) = owner.get(&m.current_mesh) {
                let other = &mapping.objects[first];
                if other.parent_mesh != m.parent_mesh || other.removed != m.removed {
                    return Err(violated(
                        o,
                        0,
                        "shared current mesh with a different edit history",
                    ));
                }
            } else {
                owner.insert(m.current_mesh, o);
            }
        }
        for &f in protected.faces() {
            if mapping.try_map(f)?.is_none() {
                return Err(violated(f.object, f.face, "protected face was removed"));
            }
        }
        for (o, m) in mapping.objects.iter().enumerate() {
            work.check()?;
            let pm = &parent.meshes[m.parent_mesh];
            let cm = &asset.meshes[m.current_mesh];
            let (object_allowed, object_protected) = (
                object_span(allowed.faces(), o),
                object_span(protected.faces(), o),
            );
            let fixed = |face: usize| {
                let r = FaceRef {
                    object: o,
                    mesh: m.parent_mesh,
                    face,
                };
                object_protected.binary_search(&r).is_ok()
                    || object_allowed.binary_search(&r).is_err()
            };
            let declared = self.declared.iter().find(|d| d.object == o);
            if let Some(d) = declared {
                // A declared similarity covers the whole object, every face kept, and the
                // candidate transform is exactly the recorded one.
                if object_allowed.len() != m.parent_faces
                    || !m.removed.is_empty()
                    || d.parent_transform != parent.objects[o].transform
                    || asset.objects[o].transform.iter().flatten().map(|v| v.to_bits()).ne(
                        d.child_transform.iter().flatten().map(|v| v.to_bits()),
                    )
                    || similarity_scale(&d.world_mm).is_none()
                    || (d.store == MappingStore::Bake) != d.baked_matrix.is_some()
                {
                    return Err(violated(
                        o,
                        0,
                        "declared whole-object similarity mapping does not match the candidate",
                    ));
                }
            }
            if asset.objects[o].transform != parent.objects[o].transform {
                report.transforms_changed += 1;
                if declared.is_none()
                    && (!object_protected.is_empty() || object_allowed.len() != m.parent_faces)
                {
                    return Err(violated(
                        o,
                        0,
                        "transform changed on an object with protected or unselected faces",
                    ));
                }
            }
            let baked = declared.and_then(|d| d.baked_matrix);
            // Pass 1: rows, materials and authored corner rows of every kept face; positions of
            // fixed faces; the parent identities of changed corners of editable faces.
            let mut changed: HashSet<[u64; 3]> = HashSet::new();
            let mut changed_admitted = 0_u64;
            let mut removed = m.removed.iter().peekable();
            let mut current = 0_usize;
            for f in 0..m.parent_faces {
                if removed.peek() == Some(&&f) {
                    removed.next();
                    continue;
                }
                let c = current;
                current += 1;
                work.step(1)?;
                report.kept_faces_compared += 1;
                if pm.triangles[f] != cm.triangles[c]
                    || pm.face_materials[f] != cm.face_materials[c]
                {
                    return Err(violated(o, f, "triangle row or material changed"));
                }
                if !same_corner_rows(pm, f, cm, c) {
                    return Err(violated(
                        o,
                        f,
                        "authored corner normals, UVs or colours changed",
                    ));
                }
                // Under a declared similarity every corner of the object is fixed up to the
                // mapping: an instance mapping keeps local bytes, a bake equals `world(baked, p)`.
                let is_fixed = fixed(f) || declared.is_some();
                for &v in &pm.triangles[f] {
                    report.corners_compared += 1;
                    let (a, b) = (pm.positions[v as usize], cm.positions[v as usize]);
                    let expected = match &baked {
                        Some(matrix) => world(matrix, a),
                        None => a,
                    };
                    if bits(expected) == bits(b) {
                        continue;
                    }
                    if is_fixed {
                        return Err(violated(
                            o,
                            f,
                            "position of a protected or unselected corner changed",
                        ));
                    }
                    report.changed_corners += 1;
                    if changed.insert(position_identity(a)) {
                        work.admit(HASH_ENTRY_BYTES)?;
                        changed_admitted += HASH_ENTRY_BYTES;
                    }
                }
            }
            // Pass 2: no fixed corner shares a parent position identity with a changed corner
            // (an STL-soup crack at a protected or unselected border).
            if !changed.is_empty() {
                let mut removed = m.removed.iter().peekable();
                for f in 0..m.parent_faces {
                    if removed.peek() == Some(&&f) {
                        removed.next();
                        continue;
                    }
                    work.step(1)?;
                    if fixed(f)
                        && pm.triangles[f].iter().any(|&v| {
                            changed.contains(&position_identity(pm.positions[v as usize]))
                        })
                    {
                        return Err(violated(
                            o,
                            f,
                            "a coincident corner of this fixed face moved (crack)",
                        ));
                    }
                }
            }
            drop(changed);
            work.release(changed_admitted);
        }
        Ok(report)
    }

    pub fn into_parts(self) -> ModelResult<CandidateParts> {
        self.usable()?;
        Ok(CandidateParts {
            work_steps: self.work.steps,
            peak_bytes: self.work.peak,
            asset: self.asset,
            mapping: self.mapping,
            allowed: self.allowed,
            realized: self.realized,
        })
    }
}

/// The faces of one object within a sorted face list.
fn object_span(faces: &[FaceRef], object: usize) -> &[FaceRef] {
    let lo = faces.partition_point(|f| f.object < object);
    let hi = faces.partition_point(|f| f.object <= object);
    &faces[lo..hi]
}
fn bits(p: [f64; 3]) -> [u64; 3] {
    p.map(f64::to_bits)
}
/// Exact-position identity: -0.0 and +0.0 are one position.
fn position_identity(p: [f64; 3]) -> [u64; 3] {
    p.map(|v| (v + 0.0).to_bits())
}
fn same_rows<T: Copy, const N: usize>(
    a: &Option<Vec<[T; N]>>,
    fa: usize,
    b: &Option<Vec<[T; N]>>,
    fb: usize,
    key: fn(T) -> u64,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (0..3).all(|k| {
            let (x, y) = (a[fa * 3 + k], b[fb * 3 + k]);
            x.iter().zip(y.iter()).all(|(&p, &q)| key(p) == key(q))
        }),
        _ => false,
    }
}
fn same_corner_rows(a: &Mesh, fa: usize, b: &Mesh, fb: usize) -> bool {
    same_rows(&a.corner_normals, fa, &b.corner_normals, fb, f64::to_bits)
        && same_rows(&a.corner_uv0, fa, &b.corner_uv0, fb, f64::to_bits)
        && same_rows(&a.corner_colours, fa, &b.corner_colours, fb, f64::to_bits)
}

/// World position of a mesh-local point under a row-major, column-vector transform. Also the
/// exact arithmetic of a baked similarity, so its verification is bit-for-bit.
pub(crate) fn world(m: &super::mesh::Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}
/// Linear part only (for displacements and normals).
fn linear(m: &super::mesh::Matrix4, d: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * d[0] + m[r][1] * d[1] + m[r][2] * d[2])
}

#[cfg(test)]
pub(super) mod fixtures {
    //! Small authored assets shared by the operations tests.
    use super::super::mesh::{IDENTITY, Matrix4, Mesh, ModelAsset, ModelObject};

    pub(in crate::modeller) fn mesh(
        id: &str,
        positions: Vec<[f64; 3]>,
        triangles: Vec<[u32; 3]>,
    ) -> Mesh {
        let n = triangles.len();
        Mesh {
            id: id.into(),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; n],
        }
    }
    pub(in crate::modeller) fn asset(
        meshes: Vec<Mesh>,
        objects: &[(usize, Matrix4)],
    ) -> ModelAsset {
        ModelAsset {
            meshes,
            objects: objects
                .iter()
                .enumerate()
                .map(|(i, &(mesh, transform))| ModelObject {
                    id: format!("o{i}"),
                    name: format!("object {i}"),
                    mesh,
                    transform,
                })
                .collect(),
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    /// Apex C = (0,0,1) over the four ring points (±1,0,0), (0,±1,0); faces wind
    /// counter-clockwise seen from +Z. Indexed: C is vertex 0, ring vertices 1..=4.
    pub(in crate::modeller) fn square_fan() -> Mesh {
        mesh(
            "fan",
            vec![
                [0., 0., 1.],
                [1., 0., 0.],
                [0., 1., 0.],
                [-1., 0., 0.],
                [0., -1., 0.],
            ],
            vec![[0, 1, 2], [0, 2, 3], [0, 3, 4], [0, 4, 1]],
        )
    }
    /// The same four faces as an unwelded STL-style soup: 12 vertices, face f uses 3f..3f+3.
    pub(in crate::modeller) fn square_fan_soup() -> Mesh {
        let fan = square_fan();
        let mut positions = Vec::new();
        let mut triangles = Vec::new();
        for (f, t) in fan.triangles.iter().enumerate() {
            for &v in t {
                positions.push(fan.positions[v as usize]);
            }
            let b = 3 * f as u32;
            triangles.push([b, b + 1, b + 2]);
        }
        mesh("fan-soup", positions, triangles)
    }
    pub(in crate::modeller) fn scale(s: f64) -> Matrix4 {
        [
            [s, 0., 0., 5.],
            [0., s, 0., -3.],
            [0., 0., s, 7.],
            [0., 0., 0., 1.],
        ]
    }
    pub(in crate::modeller) fn f(object: usize, mesh: usize, face: usize) -> super::FaceRef {
        super::FaceRef { object, mesh, face }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Material};

    fn limits(max_bytes: u64) -> EditLimits {
        EditLimits {
            max_bytes,
            ..EditLimits::default()
        }
    }

    #[test]
    fn work_refuses_without_admitting_and_reports_remaining() {
        let mut w = Work::new(&EditLimits {
            max_bytes: 100,
            max_work_steps: 10,
            ..EditLimits::default()
        })
        .unwrap();
        w.admit(60).unwrap();
        let e = w.admit(41).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.field.as_deref(), e.exit_code),
            ("edit_budget_exceeded", Some("max_bytes"), 2)
        );
        assert_eq!((w.resident_bytes(), w.remaining_bytes()), (60, 40));
        w.admit(40).unwrap();
        w.release(30);
        assert_eq!((w.resident_bytes(), w.peak_bytes()), (70, 100));
        // 8 u64 = 64 bytes do not fit in the remaining 30.
        assert_eq!(
            w.vec::<u64>(8).unwrap_err().field.as_deref(),
            Some("max_bytes")
        );
        assert_eq!(w.resident_bytes(), 70);
        w.step(10).unwrap();
        assert_eq!(
            w.step(1).unwrap_err().field.as_deref(),
            Some("max_work_steps")
        );
        assert!(w.remaining_ms() > 0);
        let cancel = Arc::new(AtomicBool::new(false));
        let w = Work::new(&EditLimits {
            cancellation: Some(cancel.clone()),
            ..EditLimits::default()
        })
        .unwrap();
        cancel.store(true, Ordering::Relaxed);
        let e = w.check().unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("edit_cancelled", 130));
        for bad in [
            EditLimits {
                max_bytes: 0,
                ..EditLimits::default()
            },
            EditLimits {
                max_work_steps: 0,
                ..EditLimits::default()
            },
            EditLimits {
                max_elapsed_ms: 0,
                ..EditLimits::default()
            },
            EditLimits {
                max_examples: 257,
                ..EditLimits::default()
            },
        ] {
            assert_eq!(Work::new(&bad).err().unwrap().code, "edit_invalid");
        }
        assert!(serde_json::from_str::<EditLimits>(r#"{"max_bytes":1,"max_byte":2}"#).is_err());
        let d: EditLimits = serde_json::from_str("{}").unwrap();
        assert_eq!(
            (d.max_bytes, d.max_work_steps, d.max_elapsed_ms),
            (1 << 30, 200_000_000, 30_000)
        );
    }

    #[test]
    fn json_estimate_covers_dense_arrays_maps_and_refuses_deep_nesting() {
        use serde_json::{Value, json};
        let slot = size_of::<Value>() as u64;
        // "[0,0,...]" is 2 bytes per element when serialized, but each element occupies a
        // whole Value slot in memory: 4x the text would under-admit it.
        let dense = Value::Array(vec![json!(0); 1000]);
        let text = serde_json::to_vec(&dense).unwrap().len() as u64;
        let estimate = json_resident_bytes(&dense).unwrap();
        assert!(estimate >= slot + 1000 * slot, "{estimate}");
        assert!(estimate > 4 * text, "{estimate} vs 4 x {text}");
        // Spare array capacity is charged too.
        let mut spare = Vec::with_capacity(4000);
        spare.extend(std::iter::repeat_n(json!(0), 1000));
        assert!(json_resident_bytes(&Value::Array(spare)).unwrap() >= slot + 4000 * slot);
        // Strings by capacity; maps by entries with slack plus key capacity.
        let s = String::with_capacity(500);
        assert_eq!(json_resident_bytes(&Value::String(s)).unwrap(), slot + 500);
        let map = json!({"abc": 1, "de": [1, 2]});
        assert!(
            json_resident_bytes(&map).unwrap() >= slot + 2 * (24 + slot + 32) * 2 + 5 + 2 * slot
        );
        // A material carrying the dense definition raises the asset estimate by at least it.
        let mut a = asset(vec![square_fan()], &[(0, IDENTITY)]);
        let plain = asset_resident_bytes(&a).unwrap();
        a.materials.reserve_exact(1);
        a.materials.push(Material {
            name: "m".into(),
            definition: dense,
        });
        assert!(asset_resident_bytes(&a).unwrap() >= plain + 1000 * slot);
        // Nesting past the documented limit is refused, not recursed.
        let mut deep = json!(0);
        for _ in 0..300 {
            deep = Value::Array(vec![deep]);
        }
        assert_eq!(json_resident_bytes(&deep).unwrap_err().code, "edit_invalid");
    }

    #[test]
    fn mapping_removal_composes_in_parent_indices() {
        let a = asset(
            vec![mesh("m", vec![[0.; 3]; 3], vec![[0, 1, 2]; 8])],
            &[(0, IDENTITY)],
        );
        let mut m = FaceMapping::identity(&a);
        assert!(m.is_identity());
        assert_eq!(m.map(f(0, 0, 6)), Some(f(0, 0, 6)));
        m.record_removed(0, &[2, 5]).unwrap();
        assert_eq!(m.map(f(0, 0, 6)), Some(f(0, 0, 4)));
        assert_eq!(m.map(f(0, 0, 1)), Some(f(0, 0, 1)));
        assert_eq!(m.try_map(f(0, 0, 5)).unwrap(), None);
        // A second removal is still stated in PARENT indices and composes.
        m.record_removed(0, &[0]).unwrap();
        assert_eq!(m.map(f(0, 0, 6)), Some(f(0, 0, 3)));
        assert_eq!(m.map(f(0, 0, 7)), Some(f(0, 0, 4)));
        assert_eq!(m.objects()[0].removed, vec![0, 2, 5]);
        assert_eq!(m.removed_faces(), 3);
        assert_eq!(
            m.record_removed(0, &[2]).unwrap_err().code,
            "edit_selection_removed"
        );
        assert_eq!(
            m.record_removed(0, &[4, 3]).unwrap_err().code,
            "edit_invalid"
        );
        assert_eq!(m.record_removed(0, &[8]).unwrap_err().code, "edit_invalid");
        for bad in [f(1, 0, 0), f(0, 1, 0), f(0, 0, 8)] {
            assert_eq!(m.try_map(bad).unwrap_err().code, "edit_mapping_invalid");
            assert_eq!(m.map(bad), None);
        }
    }

    #[test]
    fn candidate_admits_parent_clone_mapping_and_protected_set() {
        let a = asset(vec![square_fan()], &[(0, IDENTITY)]);
        let resident = asset_resident_bytes(&a).unwrap();
        // Five positions, four triangles and four material slots are all counted.
        assert!(resident >= 5 * 24 + 4 * 12 + 4 * 8, "{resident}");
        let protected = FaceSet::from_faces(&a, [f(0, 0, 1)]).unwrap();
        let c = Candidate::new(&a, protected.clone(), &EditLimits::default()).unwrap();
        let mapping_bytes = size_of::<ObjectMapping>() as u64;
        // The set actually passed (a clone, whose capacity may differ from the original's).
        assert_eq!(
            c.work().resident_bytes(),
            2 * resident + c.protected().allocated_bytes() + mapping_bytes
        );
        assert_eq!(c.asset(), &a);
        assert!(c.mapping().is_identity());
        let e = Candidate::new(&a, protected, &limits(2 * resident))
            .err()
            .unwrap();
        assert_eq!(e.field.as_deref(), Some("max_bytes"));
    }

    #[test]
    fn realize_object_copies_only_a_shared_mesh() {
        let a = asset(vec![square_fan()], &[(0, IDENTITY), (0, scale(2.))]);
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let before = c.work().resident_bytes();
        assert_eq!(c.realize_object(0).unwrap(), Some(1));
        assert!(c.work().resident_bytes() > before);
        assert_eq!(
            (c.asset().objects[0].mesh, c.asset().objects[1].mesh),
            (1, 0)
        );
        assert_eq!(c.asset().meshes[1].positions, a.meshes[0].positions);
        assert_ne!(c.asset().meshes[1].id, c.asset().meshes[0].id);
        assert_eq!(c.mapping().map(f(0, 0, 3)), Some(f(0, 1, 3)));
        assert_eq!(c.mapping().map(f(1, 0, 3)), Some(f(1, 0, 3)));
        assert_eq!(
            c.realized(),
            &[RealizedMesh {
                object: 0,
                from_mesh: 0,
                to_mesh: 1
            }]
        );
        // Now each object is the sole user of its mesh.
        assert_eq!(c.realize_object(0).unwrap(), None);
        assert_eq!(c.realize_object(1).unwrap(), None);
        c.verify_preservation().unwrap();
        let mut none = Candidate::new(
            &a,
            FaceSet::default(),
            &EditLimits {
                max_realized_meshes: 0,
                ..EditLimits::default()
            },
        )
        .unwrap();
        assert_eq!(
            none.realize_object(1).unwrap_err().field.as_deref(),
            Some("max_realized_meshes")
        );
    }

    #[test]
    fn map_selection_refuses_removed_faces_and_tracks_allowed() {
        let a = asset(vec![square_fan()], &[(0, IDENTITY)]);
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        c.mapping.record_removed(0, &[1]).unwrap();
        let sel = FaceSet::from_faces(&a, [f(0, 0, 0), f(0, 0, 3)]).unwrap();
        let current = c.map_selection(&sel).unwrap();
        assert_eq!(current.faces(), &[f(0, 0, 0), f(0, 0, 2)]);
        assert_eq!(c.allowed(), &sel);
        let stale = FaceSet::from_faces(&a, [f(0, 0, 1)]).unwrap();
        assert_eq!(
            c.map_selection(&stale).unwrap_err().code,
            "edit_selection_removed"
        );
        assert_eq!(c.allowed(), &sel);
    }

    #[test]
    fn repeated_and_growing_selections_keep_only_the_retained_allowed_union() {
        // Each kernel releases its mapped temporary; what stays admitted is exactly the
        // allowed union's actual allocation, however often a selection repeats.
        let a = asset(vec![square_fan()], &[(0, IDENTITY)]);
        let mut c = Candidate::new(&a, FaceSet::default(), &EditLimits::default()).unwrap();
        let base = c.work().resident_bytes();
        let first = FaceSet::from_faces(&a, [f(0, 0, 0), f(0, 0, 1)]).unwrap();
        let wider = FaceSet::from_faces(&a, [f(0, 0, 1), f(0, 0, 2), f(0, 0, 3)]).unwrap();
        for (round, sel) in [&first, &first, &first, &wider, &wider]
            .into_iter()
            .enumerate()
        {
            let current = c.map_selection(sel).unwrap();
            c.work_mut().release(current.allocated_bytes());
            assert_eq!(
                c.work().resident_bytes(),
                base + c.allowed().allocated_bytes(),
                "round {round}"
            );
        }
        assert_eq!(c.allowed().len(), 4);
        // Refusal still precedes the union: no room for the worst case, nothing changes.
        let tight = EditLimits {
            max_bytes: Candidate::new(&a, FaceSet::default(), &EditLimits::default())
                .unwrap()
                .work()
                .resident_bytes()
                + first.len() as u64 * FACE_BYTES,
            ..EditLimits::default()
        };
        let mut c = Candidate::new(&a, FaceSet::default(), &tight).unwrap();
        let before = c.work().resident_bytes();
        let e = c.map_selection(&first).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("max_bytes"));
        assert_eq!(
            (c.work().resident_bytes(), c.allowed().len()),
            (before + first.len() as u64 * FACE_BYTES, 0)
        );
    }

    #[test]
    fn preservation_detects_changes_the_kernels_must_not_make() {
        let soup = asset(vec![square_fan_soup()], &[(0, IDENTITY)]);
        let first_two = FaceSet::from_faces(&soup, [f(0, 0, 0), f(0, 0, 1)]).unwrap();
        let fresh = |protected: FaceSet| {
            let mut c = Candidate::new(&soup, protected, &EditLimits::default()).unwrap();
            c.map_selection(&first_two).unwrap();
            c
        };
        // Clean: nothing changed.
        let mut c = fresh(FaceSet::default());
        let r = c.verify_preservation().unwrap();
        assert_eq!(
            (r.kept_faces_compared, r.corners_compared, r.changed_corners),
            (4, 12, 0)
        );
        // An unselected face's corner moved.
        let mut c = fresh(FaceSet::default());
        c.asset.meshes[0].positions[9][2] += 0.5;
        assert_eq!(
            c.verify_preservation().unwrap_err().code,
            "edit_preservation_violated"
        );
        assert!(c.is_failed() && c.into_parts().is_err());
        // Soup crack: selected face 0's apex copy moved, but unselected face 2 has a
        // coincident apex copy that stayed.
        let mut c = fresh(FaceSet::default());
        c.asset.meshes[0].positions[0][2] = 0.9;
        let e = c.verify_preservation().unwrap_err();
        assert!(e.message.contains("crack"), "{}", e.message);
        // Protected faces inside the selection may not move either.
        let mut c = fresh(FaceSet::from_faces(&soup, [f(0, 0, 1)]).unwrap());
        c.asset.meshes[0].positions[4][0] = 0.25;
        assert_eq!(
            c.verify_preservation().unwrap_err().code,
            "edit_preservation_violated"
        );
        // Authored rows of an editable face may not change.
        let mut with_normals = soup.clone();
        with_normals.meshes[0].corner_normals = Some(vec![[0., 0., 1.]; 12]);
        let mut c =
            Candidate::new(&with_normals, FaceSet::default(), &EditLimits::default()).unwrap();
        c.map_selection(&first_two).unwrap();
        c.asset.meshes[0].corner_normals.as_mut().unwrap()[0] = [0., 1., 0.];
        assert!(
            c.verify_preservation()
                .unwrap_err()
                .message
                .contains("authored")
        );
        // A transform change on a partly selected object.
        let mut c = fresh(FaceSet::default());
        c.asset.objects[0].transform = scale(2.);
        assert_eq!(
            c.verify_preservation().unwrap_err().code,
            "edit_preservation_violated"
        );
        // A removed protected face.
        let mut c = fresh(FaceSet::from_faces(&soup, [f(0, 0, 3)]).unwrap());
        c.mapping.record_removed(0, &[3]).unwrap();
        c.asset.meshes[0].triangles.pop();
        c.asset.meshes[0].face_materials.pop();
        assert!(
            c.verify_preservation()
                .unwrap_err()
                .message
                .contains("protected face was removed")
        );
    }
}
