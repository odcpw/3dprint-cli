//! FM06 compact lineage persistence: Sol3's `CsrLineage` as small metadata plus eight
//! content-addressed, typed little-endian blobs. No face arrays in JSON and no Rust layout
//! serialization; enums use the fixed codes below. Every source mesh is bound to the exact,
//! caller-verified parent revision. Reading hashes and length-checks the actual bytes in
//! bounded chunks and refuses unknown codes, non-finite values, overflow and shape errors.
//! This is shape validation, not geometry qualification (`lineage::validate_lineage`).
use super::document::{
    BufferKind, BufferRef, ComponentType, RevisionRecord, valid_digest, valid_revision,
};
use super::lineage::{
    Ancestor, CornerTrace, CsrLineage, FaceClass, GeneratedKind, LineageMethod, ProjectionEvidence,
    SourceMesh,
};
use super::mesh::{ModelError, ModelResult};
use super::observation::ModelBinding;
use super::store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const LINEAGE_SCHEMA: &str = "3dp/model-lineage/1";
const CHUNK: usize = 64 * 1024;
const TICK: usize = 4096;
/// Estimated decoded bytes of one cloned `SourceMesh` (binding and six digest strings).
const SOURCE_MESH_BYTES: u64 = 1024;

// Fixed class codes (u32 pair: class, generated kind).
const UNCHANGED: u32 = 0;
const SPLIT: u32 = 1;
const MERGED: u32 = 2;
const PROJECTED: u32 = 3;
const GENERATED: u32 = 4;
const UNRESOLVED: u32 = 5;
const NOT_GENERATED: u32 = 0;
const CAP: u32 = 1;
const PLINTH_TOP: u32 = 2;
const PLINTH_SIDE: u32 = 3;
const OTHER: u32 = 4;
/// The cut kernel's plinth bottom (GeneratedRole::Bottom); never stored as top or other.
const PLINTH_BOTTOM: u32 = 5;
/// Changed or new faces from the declared Blender adapter (non-native backend).
const ADAPTER: u32 = 6;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineageRecord {
    pub schema: String,
    /// The exact parent revision every source mesh belongs to.
    pub parent: ModelBinding,
    pub child_objects: u64,
    pub child_faces: u64,
    pub source_table: Vec<SourceMesh>,
    pub methods: Vec<LineageMethod>,
    pub object_offsets: BufferRef,
    pub offsets: BufferRef,
    pub entries: BufferRef,
    pub classes: BufferRef,
    pub trace_faces: BufferRef,
    pub trace_weights: BufferRef,
    pub projection_entries: BufferRef,
    pub projection_values: BufferRef,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LineageStoreLimits {
    pub max_faces: u64,
    pub max_entries: u64,
    pub max_traces: u64,
    pub max_projection: u64,
    pub max_sources: usize,
    /// Decoded read admission: arrays, source-table clone and chunk scratch.
    pub max_bytes: u64,
    pub max_elapsed_ms: u64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}

impl Default for LineageStoreLimits {
    fn default() -> Self {
        Self {
            max_faces: 20_000_000,
            max_entries: 60_000_000,
            max_traces: 20_000_000,
            max_projection: 20_000_000,
            max_sources: 4096,
            max_bytes: 2 * 1024 * 1024 * 1024,
            max_elapsed_ms: 120_000,
            cancellation: None,
        }
    }
}

fn error(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    error("lineage_invalid", field, message, 2)
}
fn changed(field: &str, message: impl Into<String>) -> ModelError {
    error("model_artifact_changed", field, message, 5)
}
fn budget(field: &str) -> ModelError {
    error(
        "lineage_budget_exceeded",
        field,
        format!("Lineage exceeds {field}"),
        2,
    )
}

struct Guard<'a> {
    limits: &'a LineageStoreLimits,
    start: Instant,
}
impl Guard<'_> {
    fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(error(
                "lineage_cancelled",
                "cancellation",
                "Lineage storage was cancelled",
                130,
            ));
        }
        if self.start.elapsed() > Duration::from_millis(self.limits.max_elapsed_ms) {
            return Err(budget("max_elapsed_ms"));
        }
        Ok(())
    }
    fn tick(&self, i: usize) -> ModelResult<()> {
        if i % TICK == 0 { self.check() } else { Ok(()) }
    }
}

// ------------------------------------------------------------------ fixed codes

fn class_code(class: FaceClass) -> [u32; 2] {
    match class {
        FaceClass::Unchanged => [UNCHANGED, NOT_GENERATED],
        FaceClass::Split => [SPLIT, NOT_GENERATED],
        FaceClass::Merged => [MERGED, NOT_GENERATED],
        FaceClass::Projected => [PROJECTED, NOT_GENERATED],
        FaceClass::Unresolved => [UNRESOLVED, NOT_GENERATED],
        FaceClass::Generated(kind) => [
            GENERATED,
            match kind {
                GeneratedKind::Cap => CAP,
                GeneratedKind::PlinthTop => PLINTH_TOP,
                GeneratedKind::PlinthSide => PLINTH_SIDE,
                GeneratedKind::Other => OTHER,
                GeneratedKind::PlinthBottom => PLINTH_BOTTOM,
                GeneratedKind::Adapter => ADAPTER,
            },
        ],
    }
}
fn class_from(code: [u32; 2]) -> ModelResult<FaceClass> {
    let plain = |class| {
        if code[1] == NOT_GENERATED {
            Ok(class)
        } else {
            Err(invalid(
                "classes",
                "A non-generated class carries a generated code",
            ))
        }
    };
    match code[0] {
        UNCHANGED => plain(FaceClass::Unchanged),
        SPLIT => plain(FaceClass::Split),
        MERGED => plain(FaceClass::Merged),
        PROJECTED => plain(FaceClass::Projected),
        UNRESOLVED => plain(FaceClass::Unresolved),
        GENERATED => Ok(FaceClass::Generated(match code[1] {
            CAP => GeneratedKind::Cap,
            PLINTH_TOP => GeneratedKind::PlinthTop,
            PLINTH_SIDE => GeneratedKind::PlinthSide,
            OTHER => GeneratedKind::Other,
            PLINTH_BOTTOM => GeneratedKind::PlinthBottom,
            ADAPTER => GeneratedKind::Adapter,
            other => {
                return Err(invalid(
                    "classes",
                    format!("Unknown generated code {other}"),
                ));
            }
        })),
        other => Err(invalid("classes", format!("Unknown class code {other}"))),
    }
}

// ------------------------------------------------------------------ binding and shape

/// Every source mesh names exactly `parent`; its object places exactly its mesh in the
/// verified `record`, and every mesh buffer digest equals that record's.
fn bind_sources(
    sources: &[SourceMesh],
    parent: &ModelBinding,
    record: &RevisionRecord,
) -> ModelResult<()> {
    if record.document_id != parent.document_id
        || record.revision != parent.revision
        || !valid_revision(&parent.revision)
        || !valid_digest(&parent.revision_sha256)
    {
        return Err(changed(
            "parent",
            "Parent record does not match its binding",
        ));
    }
    for (i, source) in sources.iter().enumerate() {
        let object = record
            .objects
            .get(source.object as usize)
            .ok_or_else(|| changed("source_table", format!("source {i} names a missing object")))?;
        let mesh = record
            .meshes
            .get(source.mesh as usize)
            .filter(|_| object.mesh == source.mesh as usize)
            .ok_or_else(|| {
                changed(
                    "source_table",
                    format!("source {i} object does not place its mesh"),
                )
            })?;
        let hash = |b: &Option<BufferRef>| b.as_ref().map(|b| b.sha256.clone());
        if source.revision != *parent
            || source.positions_sha256 != mesh.positions.sha256
            || source.triangles_sha256 != mesh.triangles.sha256
            || source.face_materials_sha256 != mesh.face_materials.sha256
            || source.corner_normals_sha256 != hash(&mesh.corner_normals)
            || source.corner_uv0_sha256 != hash(&mesh.corner_uv0)
            || source.corner_colours_sha256 != hash(&mesh.corner_colours)
        {
            return Err(changed(
                "source_table",
                format!("source {i} is not the parent revision's exact mesh"),
            ));
        }
        if sources[..i]
            .iter()
            .any(|s| s.object == source.object && s.mesh == source.mesh)
        {
            return Err(invalid("source_table", "Duplicate source mesh"));
        }
    }
    Ok(())
}

fn nondecreasing(values: &[u64], first: u64, last: u64, field: &str, g: &Guard) -> ModelResult<()> {
    if values.first() != Some(&first) || values.last() != Some(&last) {
        return Err(invalid(
            field,
            "Offsets must start at 0 and end at the total",
        ));
    }
    for (i, w) in values.windows(2).enumerate() {
        g.tick(i)?;
        if w[0] > w[1] {
            return Err(invalid(field, "Offsets decrease"));
        }
    }
    Ok(())
}

fn unit_interval(x: f64) -> bool {
    x.is_finite() && (0.0..=1.0).contains(&x)
}

/// CSR shape against the bound parent record. Returns (child objects, child faces).
fn validate_csr(
    csr: &CsrLineage,
    record: &RevisionRecord,
    limits: &LineageStoreLimits,
    g: &Guard,
) -> ModelResult<(u64, u64)> {
    let faces = csr.classes.len() as u64;
    let entries = csr.entries.len() as u64;
    if faces > limits.max_faces
        || entries > limits.max_entries
        || csr.corner_traces.len() as u64 > limits.max_traces
        || csr.projection.len() as u64 > limits.max_projection
        || csr.source_table.len() > limits.max_sources
    {
        return Err(budget("limits"));
    }
    if csr.offsets.len() as u64 != faces + 1 {
        return Err(invalid("offsets", "One CSR offset per child face plus one"));
    }
    nondecreasing(&csr.offsets, 0, entries, "offsets", g)?;
    if csr.child_object_offsets.is_empty() {
        return Err(invalid("object_offsets", "Object offsets are empty"));
    }
    nondecreasing(&csr.child_object_offsets, 0, faces, "object_offsets", g)?;
    for (i, m) in csr.methods.iter().enumerate() {
        if csr.methods[..i].contains(m) {
            return Err(invalid("methods", "Duplicate lineage method"));
        }
    }
    for (i, a) in csr.entries.iter().enumerate() {
        g.tick(i)?;
        let source = csr
            .source_table
            .get(a.source_mesh as usize)
            .ok_or_else(|| invalid("entries", format!("entry {i} names a missing source")))?;
        let triangles = record.meshes[source.mesh as usize].triangles.count;
        if a.method as usize >= csr.methods.len() || u64::from(a.face) >= triangles {
            return Err(invalid(
                "entries",
                format!("entry {i} names a missing method or a face outside its source mesh"),
            ));
        }
    }
    for (i, class) in csr.classes.iter().enumerate() {
        g.tick(i)?;
        let ancestors = csr.offsets[i + 1] - csr.offsets[i];
        let ok = match class {
            FaceClass::Generated(_) => ancestors == 0,
            FaceClass::Unresolved => true,
            _ => ancestors >= 1,
        };
        if !ok {
            return Err(invalid(
                "classes",
                format!("child face {i}: {class:?} with {ancestors} ancestors"),
            ));
        }
    }
    let mut previous: Option<u64> = None;
    for (i, trace) in csr.corner_traces.iter().enumerate() {
        g.tick(i)?;
        let ordered = previous.is_none_or(|p| trace.child_face > p);
        let split = usize::try_from(trace.child_face)
            .ok()
            .and_then(|f| csr.classes.get(f))
            == Some(&FaceClass::Split);
        let weights_ok = trace.weights.iter().all(|row| {
            row.iter().all(|&w| unit_interval(w)) && (row.iter().sum::<f64>() - 1.0).abs() <= 1e-12
        });
        if !(ordered && split && weights_ok) {
            return Err(invalid(
                "corner_traces",
                format!("trace {i} is unordered, not on a split face, or has invalid weights"),
            ));
        }
        previous = Some(trace.child_face);
    }
    let mut previous: Option<u64> = None;
    for (i, p) in csr.projection.iter().enumerate() {
        g.tick(i)?;
        let ordered = previous.is_none_or(|q| p.entry > q);
        let projected = usize::try_from(p.entry)
            .ok()
            .and_then(|e| csr.entries.get(e))
            .and_then(|a| csr.methods.get(a.method as usize))
            == Some(&LineageMethod::Projection);
        if !(ordered
            && projected
            && p.distance_mm.is_finite()
            && p.distance_mm >= 0.0
            && p.normal_dot.is_finite()
            && (-1.0..=1.0).contains(&p.normal_dot)
            && unit_interval(p.local_coverage))
        {
            return Err(invalid(
                "projection",
                format!("projection {i} is unordered, not a projection entry, or out of range"),
            ));
        }
        previous = Some(p.entry);
    }
    Ok((csr.child_object_offsets.len() as u64 - 1, faces))
}

/// Metadata-only shape of a stored record (no blob reads).
pub fn validate_shape(record: &LineageRecord, limits: &LineageStoreLimits) -> ModelResult<()> {
    if record.schema != LINEAGE_SCHEMA
        || !valid_revision(&record.parent.revision)
        || !valid_digest(&record.parent.revision_sha256)
        || record.parent.document_id.is_empty()
    {
        return Err(invalid(
            "lineage",
            "Invalid lineage schema or parent binding",
        ));
    }
    let typed = [
        (
            &record.object_offsets,
            BufferKind::LineageObjectOffsets,
            ComponentType::U64,
            1,
        ),
        (
            &record.offsets,
            BufferKind::LineageOffsets,
            ComponentType::U64,
            1,
        ),
        (
            &record.entries,
            BufferKind::LineageEntries,
            ComponentType::U32,
            3,
        ),
        (
            &record.classes,
            BufferKind::LineageClasses,
            ComponentType::U32,
            2,
        ),
        (
            &record.trace_faces,
            BufferKind::LineageTraceFaces,
            ComponentType::U64,
            1,
        ),
        (
            &record.trace_weights,
            BufferKind::LineageTraceWeights,
            ComponentType::F64,
            9,
        ),
        (
            &record.projection_entries,
            BufferKind::LineageProjectionEntries,
            ComponentType::U64,
            1,
        ),
        (
            &record.projection_values,
            BufferKind::LineageProjectionValues,
            ComponentType::F64,
            3,
        ),
    ];
    for (buffer, kind, ty, arity) in typed {
        buffer.validate(kind, ty, arity)?;
    }
    let plus_one = |n: u64| {
        n.checked_add(1)
            .ok_or_else(|| invalid("lineage", "Count overflow"))
    };
    if record.object_offsets.count != plus_one(record.child_objects)?
        || record.offsets.count != plus_one(record.child_faces)?
        || record.classes.count != record.child_faces
        || record.trace_faces.count != record.trace_weights.count
        || record.projection_entries.count != record.projection_values.count
    {
        return Err(invalid("lineage", "Lineage buffer counts disagree"));
    }
    if record.child_faces > limits.max_faces
        || record.entries.count > limits.max_entries
        || record.trace_faces.count > limits.max_traces
        || record.projection_entries.count > limits.max_projection
        || record.source_table.len() > limits.max_sources
    {
        return Err(budget("limits"));
    }
    if record
        .source_table
        .iter()
        .any(|s| s.revision != record.parent)
    {
        return Err(invalid(
            "source_table",
            "A source mesh names another revision",
        ));
    }
    Ok(())
}

/// Every stored blob, for retention and verification through revision/undo/export.
pub fn buffer_refs(record: &LineageRecord) -> [&BufferRef; 8] {
    [
        &record.object_offsets,
        &record.offsets,
        &record.entries,
        &record.classes,
        &record.trace_faces,
        &record.trace_weights,
        &record.projection_entries,
        &record.projection_values,
    ]
}

// ------------------------------------------------------------------ write

/// Stream `items` into one content-addressed blob, checking deadline/cancel every TICK.
fn put<T>(
    document: &Path,
    kind: BufferKind,
    ty: ComponentType,
    arity: u32,
    items: &[T],
    g: &Guard,
    encode: impl Fn(&T, &mut dyn Write) -> io::Result<()>,
) -> ModelResult<BufferRef> {
    let mut stopped: Option<ModelError> = None;
    let written = store::put_blob(document, kind, ty, arity, items.len() as u64, |w| {
        for (i, item) in items.iter().enumerate() {
            if let Err(e) = g.tick(i) {
                stopped = Some(e);
                return Err(io::Error::other("lineage write stopped"));
            }
            encode(item, w)?;
        }
        Ok(())
    });
    if let Some(e) = stopped {
        return Err(e);
    }
    written
}

fn write_all(w: &mut dyn Write, values: impl IntoIterator<Item = [u8; 8]>) -> io::Result<()> {
    for v in values {
        w.write_all(&v)?;
    }
    Ok(())
}

/// Validate and persist `lineage` for a child whose sources are in the verified parent.
pub fn write_lineage(
    document: &Path,
    parent: &ModelBinding,
    parent_record: &RevisionRecord,
    lineage: &CsrLineage,
    limits: &LineageStoreLimits,
) -> ModelResult<LineageRecord> {
    let g = Guard {
        limits,
        start: Instant::now(),
    };
    g.check()?;
    bind_sources(&lineage.source_table, parent, parent_record)?;
    let (child_objects, child_faces) = validate_csr(lineage, parent_record, limits, &g)?;
    let u64s = |v: &u64, w: &mut dyn Write| w.write_all(&v.to_le_bytes());
    let object_offsets = put(
        document,
        BufferKind::LineageObjectOffsets,
        ComponentType::U64,
        1,
        &lineage.child_object_offsets,
        &g,
        u64s,
    )?;
    let offsets = put(
        document,
        BufferKind::LineageOffsets,
        ComponentType::U64,
        1,
        &lineage.offsets,
        &g,
        u64s,
    )?;
    let entries = put(
        document,
        BufferKind::LineageEntries,
        ComponentType::U32,
        3,
        &lineage.entries,
        &g,
        |a: &Ancestor, w| {
            for v in [a.source_mesh, a.face, a.method] {
                w.write_all(&v.to_le_bytes())?;
            }
            Ok(())
        },
    )?;
    let classes = put(
        document,
        BufferKind::LineageClasses,
        ComponentType::U32,
        2,
        &lineage.classes,
        &g,
        |c: &FaceClass, w| {
            for v in class_code(*c) {
                w.write_all(&v.to_le_bytes())?;
            }
            Ok(())
        },
    )?;
    let trace_faces = put(
        document,
        BufferKind::LineageTraceFaces,
        ComponentType::U64,
        1,
        &lineage.corner_traces,
        &g,
        |t: &CornerTrace, w| w.write_all(&t.child_face.to_le_bytes()),
    )?;
    let trace_weights = put(
        document,
        BufferKind::LineageTraceWeights,
        ComponentType::F64,
        9,
        &lineage.corner_traces,
        &g,
        |t: &CornerTrace, w| write_all(w, t.weights.iter().flatten().map(|x| x.to_le_bytes())),
    )?;
    let projection_entries = put(
        document,
        BufferKind::LineageProjectionEntries,
        ComponentType::U64,
        1,
        &lineage.projection,
        &g,
        |p: &ProjectionEvidence, w| w.write_all(&p.entry.to_le_bytes()),
    )?;
    let projection_values = put(
        document,
        BufferKind::LineageProjectionValues,
        ComponentType::F64,
        3,
        &lineage.projection,
        &g,
        |p: &ProjectionEvidence, w| {
            write_all(
                w,
                [p.distance_mm, p.normal_dot, p.local_coverage].map(f64::to_le_bytes),
            )
        },
    )?;
    let record = LineageRecord {
        schema: LINEAGE_SCHEMA.into(),
        parent: parent.clone(),
        child_objects,
        child_faces,
        source_table: lineage.source_table.clone(),
        methods: lineage.methods.clone(),
        object_offsets,
        offsets,
        entries,
        classes,
        trace_faces,
        trace_weights,
        projection_entries,
        projection_values,
    };
    validate_shape(&record, limits)?;
    g.check()?;
    Ok(record)
}

// ------------------------------------------------------------------ read

/// Read one blob in tuple-aligned chunks, hashing every byte and probing EOF. A decode
/// error is held until the hash is known, so changed bytes are reported as changed.
fn read_blob(
    document: &Path,
    reference: &BufferRef,
    stride: usize,
    g: &Guard,
    mut visit: impl FnMut(&[u8]) -> ModelResult<()>,
) -> ModelResult<()> {
    g.check()?;
    let mut file = store::open_document_file(document, &reference.path)?;
    let io_error =
        |e: io::Error| error("lineage_io", "blob", format!("{}: {e}", reference.path), 4);
    if file.metadata().map_err(io_error)?.len() != reference.byte_length {
        return Err(changed(
            "blob",
            format!("{} length changed", reference.path),
        ));
    }
    let mut buffer = vec![0u8; (CHUNK / stride).max(1) * stride];
    let mut remaining = reference.byte_length;
    let mut hash = Sha256::new();
    let mut held: Option<ModelError> = None;
    while remaining != 0 {
        g.check()?;
        let size = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..size]).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                changed("blob", format!("{} shrank during read", reference.path))
            } else {
                io_error(e)
            }
        })?;
        hash.update(&buffer[..size]);
        if held.is_none() {
            if let Err(e) = visit(&buffer[..size]) {
                held = Some(e);
            }
        }
        remaining -= size as u64;
    }
    let mut extra = [0u8];
    if file.read(&mut extra).map_err(io_error)? != 0 {
        return Err(changed(
            "blob",
            format!("{} grew during read", reference.path),
        ));
    }
    if crate::evidence::hex_lower(&hash.finalize()) != reference.sha256 {
        return Err(changed("blob", format!("{} bytes changed", reference.path)));
    }
    held.map_or(Ok(()), Err)
}

fn reserve<T>(count: u64) -> ModelResult<Vec<T>> {
    let n = usize::try_from(count).map_err(|_| budget("max_bytes"))?;
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| budget("max_bytes"))?;
    Ok(v)
}

fn le_u64(b: &[u8]) -> u64 {
    u64::from_le_bytes(b.try_into().expect("eight bytes"))
}
fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes(b.try_into().expect("four bytes"))
}
fn le_f64(b: &[u8]) -> f64 {
    f64::from_le_bytes(b.try_into().expect("eight bytes"))
}

pub(crate) fn decoded_bytes(record: &LineageRecord) -> ModelResult<u64> {
    let terms = [
        (record.object_offsets.count, size_of::<u64>()),
        (record.offsets.count, size_of::<u64>()),
        (record.entries.count, size_of::<Ancestor>()),
        (record.classes.count, size_of::<FaceClass>()),
        // Index arrays remain resident while typed corner/projection records decode.
        (record.trace_faces.count, size_of::<u64>()),
        (record.projection_entries.count, size_of::<u64>()),
        (record.trace_faces.count, size_of::<CornerTrace>()),
        (
            record.projection_entries.count,
            size_of::<ProjectionEvidence>(),
        ),
        (record.source_table.len() as u64, SOURCE_MESH_BYTES as usize),
        (record.methods.len() as u64, size_of::<LineageMethod>()),
    ];
    terms
        .iter()
        .try_fold(CHUNK as u64, |sum, &(count, width)| {
            count
                .checked_mul(width as u64)
                .and_then(|b| sum.checked_add(b))
        })
        .ok_or_else(|| budget("max_bytes"))
}

/// Read and shape-validate a stored lineage against the caller-verified parent.
pub fn read_lineage(
    document: &Path,
    record: &LineageRecord,
    parent: &ModelBinding,
    parent_record: &RevisionRecord,
    limits: &LineageStoreLimits,
) -> ModelResult<CsrLineage> {
    let g = Guard {
        limits,
        start: Instant::now(),
    };
    g.check()?;
    validate_shape(record, limits)?;
    if record.parent != *parent {
        return Err(changed(
            "parent",
            "Lineage belongs to another parent revision",
        ));
    }
    bind_sources(&record.source_table, parent, parent_record)?;
    if decoded_bytes(record)? > limits.max_bytes {
        return Err(budget("max_bytes"));
    }
    let read_u64s = |reference: &BufferRef| -> ModelResult<Vec<u64>> {
        let mut out = reserve(reference.count)?;
        read_blob(document, reference, 8, &g, |chunk| {
            out.extend(chunk.chunks_exact(8).map(le_u64));
            Ok(())
        })?;
        Ok(out)
    };
    let child_object_offsets = read_u64s(&record.object_offsets)?;
    let offsets = read_u64s(&record.offsets)?;
    let trace_faces = read_u64s(&record.trace_faces)?;
    let projection_entries = read_u64s(&record.projection_entries)?;
    let mut entries = reserve::<Ancestor>(record.entries.count)?;
    read_blob(document, &record.entries, 12, &g, |chunk| {
        entries.extend(chunk.chunks_exact(12).map(|t| Ancestor {
            source_mesh: le_u32(&t[0..4]),
            face: le_u32(&t[4..8]),
            method: le_u32(&t[8..12]),
        }));
        Ok(())
    })?;
    let mut classes = reserve::<FaceClass>(record.classes.count)?;
    read_blob(document, &record.classes, 8, &g, |chunk| {
        for pair in chunk.chunks_exact(8) {
            classes.push(class_from([le_u32(&pair[0..4]), le_u32(&pair[4..8])])?);
        }
        Ok(())
    })?;
    let mut corner_traces = reserve::<CornerTrace>(record.trace_faces.count)?;
    let mut faces = trace_faces.iter();
    read_blob(document, &record.trace_weights, 72, &g, |chunk| {
        for tuple in chunk.chunks_exact(72) {
            let w: [f64; 9] = std::array::from_fn(|k| le_f64(&tuple[k * 8..k * 8 + 8]));
            if w.iter().any(|x| !x.is_finite()) {
                return Err(invalid("trace_weights", "Non-finite trace weight"));
            }
            corner_traces.push(CornerTrace {
                child_face: *faces.next().expect("equal counts checked"),
                weights: [[w[0], w[1], w[2]], [w[3], w[4], w[5]], [w[6], w[7], w[8]]],
            });
        }
        Ok(())
    })?;
    drop(trace_faces);
    let mut projection = reserve::<ProjectionEvidence>(record.projection_entries.count)?;
    let mut ids = projection_entries.iter();
    read_blob(document, &record.projection_values, 24, &g, |chunk| {
        for tuple in chunk.chunks_exact(24) {
            let v: [f64; 3] = std::array::from_fn(|k| le_f64(&tuple[k * 8..k * 8 + 8]));
            if v.iter().any(|x| !x.is_finite()) {
                return Err(invalid("projection_values", "Non-finite projection value"));
            }
            projection.push(ProjectionEvidence {
                entry: *ids.next().expect("equal counts checked"),
                distance_mm: v[0],
                normal_dot: v[1],
                local_coverage: v[2],
            });
        }
        Ok(())
    })?;
    drop(projection_entries);
    let lineage = CsrLineage {
        source_table: record.source_table.clone(),
        methods: record.methods.clone(),
        child_object_offsets,
        offsets,
        entries,
        classes,
        corner_traces,
        projection,
    };
    let (objects, faces) = validate_csr(&lineage, parent_record, limits, &g)?;
    if objects != record.child_objects || faces != record.child_faces {
        return Err(invalid(
            "lineage",
            "Decoded lineage disagrees with its record counts",
        ));
    }
    g.check()?;
    Ok(lineage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::PathBuf;

    struct Doc(PathBuf);
    impl Doc {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-lineage-store-tests"));
            let root = base.join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(root.join("blobs")).unwrap();
            Self(root)
        }
    }
    impl Drop for Doc {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn buffer(kind: &str, ty: &str, arity: u64, width: u64, count: u64, c: char) -> Value {
        let sha = c.to_string().repeat(64);
        json!({"path": format!("blobs/{sha}"), "sha256": sha, "byte_length": count * arity * width,
            "count": count, "component_type": ty, "arity": arity, "kind": kind})
    }
    const IDENTITY: [[f64; 4]; 4] = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    /// A verified parent revision: one 12-face mesh placed by one object. Built from JSON so
    /// defaulted fields root adds later need no change here.
    fn parent_record() -> RevisionRecord {
        serde_json::from_value(json!({
            "schema": "3dp/model-revision/1", "document_id": "doc", "revision": "r0001",
            "source": {"original_path": "x.glb", "format": "glb",
                "blob": buffer("source", "u8", 1, 1, 1, 'a')},
            "counts": {"meshes": 1, "vertices": 8, "triangles": 12, "objects": 1,
                "materials": 0, "textures": 0, "texture_bytes": 0},
            "meshes": [{"id": "cube",
                "positions": buffer("positions", "f64", 3, 8, 8, 'b'),
                "triangles": buffer("triangles", "u32", 3, 4, 12, 'c'),
                "corner_normals": null, "corner_uv0": null, "corner_colours": null,
                "face_materials": buffer("face_materials", "u32", 1, 4, 12, 'd')}],
            "objects": [{"id": "o", "name": "o", "mesh": 0, "transform": IDENTITY}],
            "materials": [], "textures": [], "source_to_mm_z_up": IDENTITY,
            "normalization": IDENTITY, "diagnostics": []
        }))
        .unwrap()
    }
    fn parent() -> ModelBinding {
        ModelBinding {
            document_id: "doc".into(),
            revision: "r0001".into(),
            revision_sha256: "e".repeat(64),
        }
    }
    fn source() -> SourceMesh {
        SourceMesh {
            object: 0,
            mesh: 0,
            revision: parent(),
            positions_sha256: "b".repeat(64),
            triangles_sha256: "c".repeat(64),
            corner_normals_sha256: None,
            corner_uv0_sha256: None,
            corner_colours_sha256: None,
            face_materials_sha256: "d".repeat(64),
        }
    }
    /// Six child faces covering every class, many-to-many ancestry and sparse evidence.
    fn csr() -> CsrLineage {
        let a = |face, method| Ancestor {
            source_mesh: 0,
            face,
            method,
        };
        CsrLineage {
            source_table: vec![source()],
            methods: vec![LineageMethod::ExactCut, LineageMethod::Projection],
            child_object_offsets: vec![0, 6],
            // unchanged 1, split 1, merged 2, projected 1, generated 0, unresolved 0
            offsets: vec![0, 1, 2, 4, 5, 5, 5],
            entries: vec![a(0, 0), a(4, 0), a(5, 0), a(6, 0), a(7, 1)],
            classes: vec![
                FaceClass::Unchanged,
                FaceClass::Split,
                FaceClass::Merged,
                FaceClass::Projected,
                FaceClass::Generated(GeneratedKind::Cap),
                FaceClass::Unresolved,
            ],
            corner_traces: vec![CornerTrace {
                child_face: 1,
                weights: [[1.0, 0.0, 0.0], [0.5, 0.5, 0.0], [0.0, 0.25, 0.75]],
            }],
            projection: vec![ProjectionEvidence {
                entry: 4,
                distance_mm: 0.01,
                normal_dot: 0.99,
                local_coverage: 0.8,
            }],
        }
    }
    fn limits() -> LineageStoreLimits {
        LineageStoreLimits::default()
    }
    fn write(doc: &Doc, l: &CsrLineage) -> ModelResult<LineageRecord> {
        write_lineage(&doc.0, &parent(), &parent_record(), l, &limits())
    }
    fn read(doc: &Doc, r: &LineageRecord) -> ModelResult<CsrLineage> {
        read_lineage(&doc.0, r, &parent(), &parent_record(), &limits())
    }
    /// Publish raw bytes as a correctly hashed blob of the given type (crafted content).
    fn raw(
        doc: &Doc,
        kind: BufferKind,
        ty: ComponentType,
        arity: u32,
        count: u64,
        bytes: &[u8],
    ) -> BufferRef {
        store::put_blob(&doc.0, kind, ty, arity, count, |w| w.write_all(bytes)).unwrap()
    }
    fn u32s(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// Every generated kind keeps its own fixed code; the plinth bottom is never stored as
    /// top (2) or other (4).
    #[test]
    fn every_generated_kind_roundtrips_with_its_fixed_code() {
        let doc = Doc::new();
        let kinds = [
            (GeneratedKind::Cap, 1),
            (GeneratedKind::PlinthTop, 2),
            (GeneratedKind::PlinthSide, 3),
            (GeneratedKind::Other, 4),
            (GeneratedKind::PlinthBottom, 5),
            (GeneratedKind::Adapter, 6),
        ];
        let lineage = CsrLineage {
            source_table: vec![source()],
            methods: vec![LineageMethod::ExactCut],
            child_object_offsets: vec![0, kinds.len() as u64],
            offsets: vec![0; kinds.len() + 1],
            entries: vec![],
            classes: kinds
                .iter()
                .map(|&(k, _)| FaceClass::Generated(k))
                .collect(),
            corner_traces: vec![],
            projection: vec![],
        };
        let record = write(&doc, &lineage).unwrap();
        let expected: Vec<u32> = kinds.iter().flat_map(|&(_, code)| [4, code]).collect();
        assert_eq!(
            fs::read(doc.0.join(&record.classes.path)).unwrap(),
            u32s(&expected)
        );
        assert_eq!(read(&doc, &record).unwrap(), lineage);
        // One past the last fixed generated code (ADAPTER = 6) is unknown.
        let mut r = record.clone();
        let mut crafted = expected.clone();
        crafted[9] = 7;
        r.classes = raw(
            &doc,
            BufferKind::LineageClasses,
            ComponentType::U32,
            2,
            kinds.len() as u64,
            &u32s(&crafted),
        );
        assert_eq!(read(&doc, &r).unwrap_err().code, "lineage_invalid");
    }

    #[test]
    fn roundtrip_is_exact_and_bytes_follow_the_documented_encoding() {
        let doc = Doc::new();
        let original = csr();
        let record = write(&doc, &original).unwrap();
        validate_shape(&record, &limits()).unwrap();
        assert_eq!((record.child_objects, record.child_faces), (1, 6));
        for reference in buffer_refs(&record) {
            assert!(doc.0.join(&reference.path).is_file());
        }
        assert_eq!(read(&doc, &record).unwrap(), original);
        // The metadata itself round-trips strictly.
        let json = serde_json::to_vec(&record).unwrap();
        assert_eq!(
            serde_json::from_slice::<LineageRecord>(&json).unwrap(),
            record
        );
        // Documented little-endian encodings, independent of Rust layout.
        let bytes = |r: &BufferRef| fs::read(doc.0.join(&r.path)).unwrap();
        assert_eq!(
            bytes(&record.classes),
            u32s(&[0, 0, 1, 0, 2, 0, 3, 0, 4, 1, 5, 0])
        );
        assert_eq!(
            bytes(&record.entries),
            u32s(&[0, 0, 0, 0, 4, 0, 0, 5, 0, 0, 6, 0, 0, 7, 1])
        );
        let offsets: Vec<u8> = [0u64, 1, 2, 4, 5, 5, 5]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(bytes(&record.offsets), offsets);
        let weights = bytes(&record.trace_weights);
        assert_eq!(weights.len(), 72);
        assert_eq!(
            f64::from_le_bytes(weights[64..72].try_into().unwrap()),
            0.75
        );
        assert_eq!(
            bytes(&record.projection_values),
            [0.01f64, 0.99, 0.8]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>()
        );
    }

    #[test]
    fn rewriting_the_same_lineage_is_content_addressed_not_overwritten() {
        let doc = Doc::new();
        let first = write(&doc, &csr()).unwrap();
        let before = fs::read(doc.0.join(&first.classes.path)).unwrap();
        let second = write(&doc, &csr()).unwrap();
        assert_eq!(first, second);
        assert_eq!(fs::read(doc.0.join(&second.classes.path)).unwrap(), before);
    }

    #[test]
    fn corrupted_or_truncated_blobs_are_changed_artifacts() {
        let doc = Doc::new();
        let record = write(&doc, &csr()).unwrap();
        let path = doc.0.join(&record.classes.path);
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 1;
        fs::write(&path, &bytes).unwrap();
        let e = read(&doc, &record).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("model_artifact_changed", 5)
        );
        bytes.truncate(bytes.len() - 4);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(read(&doc, &record).unwrap_err().exit_code, 5);
    }

    #[test]
    fn correctly_hashed_but_invalid_content_is_refused() {
        let doc = Doc::new();
        let record = write(&doc, &csr()).unwrap();
        let mut cases: Vec<(&str, LineageRecord)> = Vec::new();
        let mut r = record.clone();
        r.classes = raw(
            &doc,
            BufferKind::LineageClasses,
            ComponentType::U32,
            2,
            6,
            &u32s(&[0, 0, 1, 0, 2, 0, 3, 0, 9, 0, 5, 0]),
        );
        cases.push(("unknown class code", r));
        let mut r = record.clone();
        r.classes = raw(
            &doc,
            BufferKind::LineageClasses,
            ComponentType::U32,
            2,
            6,
            &u32s(&[0, 3, 1, 0, 2, 0, 3, 0, 4, 1, 5, 0]),
        );
        cases.push(("generated code on unchanged", r));
        let mut r = record.clone();
        r.classes = raw(
            &doc,
            BufferKind::LineageClasses,
            ComponentType::U32,
            2,
            6,
            &u32s(&[0, 0, 1, 0, 2, 0, 3, 0, 4, 7, 5, 0]),
        );
        cases.push(("unknown generated code", r));
        let mut r = record.clone();
        let mut w: Vec<u8> = [1.0f64, 0.0, 0.0, 0.5, 0.5, 0.0, 0.0, 0.25, 0.75]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        w[0..8].copy_from_slice(&f64::NAN.to_le_bytes());
        r.trace_weights = raw(
            &doc,
            BufferKind::LineageTraceWeights,
            ComponentType::F64,
            9,
            1,
            &w,
        );
        cases.push(("non-finite weight", r));
        let mut r = record.clone();
        let decreasing: Vec<u8> = [0u64, 2, 1, 4, 5, 5, 5]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        r.offsets = raw(
            &doc,
            BufferKind::LineageOffsets,
            ComponentType::U64,
            1,
            7,
            &decreasing,
        );
        cases.push(("decreasing offsets", r));
        let mut r = record.clone();
        r.entries = raw(
            &doc,
            BufferKind::LineageEntries,
            ComponentType::U32,
            3,
            5,
            &u32s(&[0, 0, 0, 0, 4, 0, 0, 5, 0, 0, 6, 0, 0, 12, 1]),
        );
        cases.push(("face outside the source mesh", r));
        for (why, r) in cases {
            let e = read(&doc, &r).unwrap_err();
            assert_eq!(
                (e.code.as_str(), e.exit_code),
                ("lineage_invalid", 2),
                "{why}: {}",
                e.message
            );
        }
    }

    #[test]
    fn write_refuses_unbound_sources_and_shape_errors() {
        let doc = Doc::new();
        let mut other = csr();
        other.source_table[0].triangles_sha256 = "f".repeat(64);
        assert_eq!(
            write(&doc, &other).unwrap_err().code,
            "model_artifact_changed"
        );
        let mut other = csr();
        other.source_table[0].revision.revision = "r0002".into();
        assert_eq!(
            write(&doc, &other).unwrap_err().code,
            "model_artifact_changed"
        );
        let invalid_cases: Vec<(&str, Box<dyn Fn(&mut CsrLineage)>)> = vec![
            (
                "generated with an ancestor",
                Box::new(|l| {
                    l.offsets = vec![0, 1, 2, 4, 5, 6, 6];
                    l.entries.push(Ancestor {
                        source_mesh: 0,
                        face: 8,
                        method: 0,
                    });
                }),
            ),
            (
                "split without an ancestor",
                Box::new(|l| {
                    l.offsets = vec![0, 1, 1, 3, 4, 4, 4];
                    l.entries.remove(1);
                }),
            ),
            (
                "trace on a merged face",
                Box::new(|l| l.corner_traces[0].child_face = 2),
            ),
            (
                "trace weights not summing to 1",
                Box::new(|l| l.corner_traces[0].weights[1] = [0.5, 0.4, 0.0]),
            ),
            (
                "projection on an exact entry",
                Box::new(|l| l.projection[0].entry = 0),
            ),
            (
                "coverage above 1",
                Box::new(|l| l.projection[0].local_coverage = 1.5),
            ),
            ("missing method", Box::new(|l| l.entries[0].method = 2)),
            (
                "duplicate method",
                Box::new(|l| l.methods.push(LineageMethod::ExactCut)),
            ),
            (
                "object offsets not ending at the faces",
                Box::new(|l| l.child_object_offsets = vec![0, 5]),
            ),
        ];
        for (why, edit) in invalid_cases {
            let mut l = csr();
            edit(&mut l);
            let e = write(&doc, &l).unwrap_err();
            assert_eq!(e.code, "lineage_invalid", "{why}: {}", e.message);
        }
    }

    #[test]
    fn read_binds_the_exact_parent_and_record_counts() {
        let doc = Doc::new();
        let record = write(&doc, &csr()).unwrap();
        let other = ModelBinding {
            revision_sha256: "9".repeat(64),
            ..parent()
        };
        let e = read_lineage(&doc.0, &record, &other, &parent_record(), &limits()).unwrap_err();
        assert_eq!(e.code, "model_artifact_changed");
        let mut r = record.clone();
        r.child_faces = 7;
        assert_eq!(
            validate_shape(&r, &limits()).unwrap_err().code,
            "lineage_invalid"
        );
        let mut r = record.clone();
        r.schema = "3dp/model-lineage/2".into();
        assert!(read(&doc, &r).is_err());
    }

    #[test]
    fn reads_are_admitted_and_cancellation_stops_writes() {
        let doc = Doc::new();
        let record = write(&doc, &csr()).unwrap();
        let admitted = decoded_bytes(&record).unwrap();
        let temporary_indices = (record.trace_faces.count + record.projection_entries.count) * 8;
        assert!(temporary_indices > 0);
        let exact = LineageStoreLimits {
            max_bytes: admitted,
            ..limits()
        };
        assert_eq!(
            read_lineage(&doc.0, &record, &parent(), &parent_record(), &exact).unwrap(),
            csr()
        );
        let omitted_indices = LineageStoreLimits {
            max_bytes: admitted - temporary_indices,
            ..limits()
        };
        assert_eq!(
            read_lineage(
                &doc.0,
                &record,
                &parent(),
                &parent_record(),
                &omitted_indices
            )
            .unwrap_err()
            .code,
            "lineage_budget_exceeded"
        );
        let small = LineageStoreLimits {
            max_bytes: 1024,
            ..limits()
        };
        let e = read_lineage(&doc.0, &record, &parent(), &parent_record(), &small).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.field.as_deref()),
            ("lineage_budget_exceeded", Some("max_bytes"))
        );
        let few = LineageStoreLimits {
            max_faces: 5,
            ..limits()
        };
        assert_eq!(
            write_lineage(&doc.0, &parent(), &parent_record(), &csr(), &few)
                .unwrap_err()
                .code,
            "lineage_budget_exceeded"
        );
        let cancelled = LineageStoreLimits {
            cancellation: Some(Arc::new(AtomicBool::new(true))),
            ..limits()
        };
        let e = write_lineage(&doc.0, &parent(), &parent_record(), &csr(), &cancelled).unwrap_err();
        assert_eq!(e.exit_code, 130);
    }
}
