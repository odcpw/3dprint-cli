//! Bounded, immutable source-face correspondence for topology-changing edits.
//! This is a pure candidate kernel: publication binds the source table to
//! exact revision/buffer hashes and persists the CSR only after validation.
use super::feature::{Resolution, ResolvedFeature};
use super::mesh::{ModelAsset, ModelError, ModelResult};
use super::observation::ModelBinding;
use super::select::FaceSet;
use super::spatial::FaceRef;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::mem::size_of;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMesh {
    pub object: u32,
    pub mesh: u32,
    pub revision: ModelBinding,
    /// Hashes of the exact FM00 mesh BufferRefs, supplied from the verified
    /// parent record. Publication compares them to that record byte-for-byte.
    pub positions_sha256: String,
    pub triangles_sha256: String,
    pub corner_normals_sha256: Option<String>,
    pub corner_uv0_sha256: Option<String>,
    pub corner_colours_sha256: Option<String>,
    pub face_materials_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageMethod {
    ExactCut,
    ExactRepair,
    ExactBoolean,
    Projection,
    /// Faces installed from the declared headless-Blender adapter: unchanged faces verified
    /// bit-exact natively; changed/new faces are generated with kind `adapter`.
    BlenderAdapter,
}

/// Compact architecture-specified triple. `source_mesh` indexes the source
/// table, not the child's mesh; the table is bound to the parent revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ancestor {
    pub source_mesh: u32,
    pub face: u32,
    pub method: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneratedKind {
    Cap,
    PlinthTop,
    PlinthSide,
    PlinthBottom,
    Other,
    /// Changed or new geometry returned by the Blender adapter (backend not native).
    Adapter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "generated", rename_all = "snake_case")]
pub enum FaceClass {
    Unchanged,
    Split,
    Merged,
    Projected,
    Generated(GeneratedKind),
    Unresolved,
}

/// Sparse: only split faces need an authored interpolation trace. Unchanged
/// faces prove their three corner rows directly; generated faces inherit none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CornerTrace {
    pub child_face: u64,
    /// Each child corner's barycentric weights over the source face's three
    /// corners. Opus2's split interpolation is linear for position/UV/colour
    /// and normalized after interpolation for normals.
    pub weights: [[f64; 3]; 3],
}

/// Sparse evidence for one CSR entry. Distance and normal are independently
/// rechecked against the actual triangles; coverage remains a declared local
/// sample estimate and is never called exact geometric coverage.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ProjectionEvidence {
    pub entry: u64,
    pub distance_mm: f64,
    pub normal_dot: f64,
    pub local_coverage: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CsrLineage {
    pub source_table: Vec<SourceMesh>,
    pub methods: Vec<LineageMethod>,
    /// Object-major child face starts, length child.objects.len()+1.
    pub child_object_offsets: Vec<u64>,
    /// Child-face CSR offsets, length total child faces+1.
    pub offsets: Vec<u64>,
    pub entries: Vec<Ancestor>,
    pub classes: Vec<FaceClass>,
    pub corner_traces: Vec<CornerTrace>,
    pub projection: Vec<ProjectionEvidence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaceDomain {
    pub component: u32,
    pub role: u32,
    pub region: u32,
}

/// Revision-bound policy labels, in object-major face order. Component labels
/// are checked against actual indexed-edge connectivity before projection;
/// role and region are explicit policy, never inferred from proximity.
pub struct DomainMaps<'a> {
    pub parent: &'a [FaceDomain],
    pub child: &'a [FaceDomain],
}

#[derive(Debug, Clone)]
pub struct LineageLimits {
    pub max_faces: usize,
    pub max_entries: usize,
    pub max_bytes: u64,
    pub max_steps: u64,
    pub max_elapsed_ms: u64,
    pub max_distance_mm: f64,
    pub min_normal_dot: f64,
    pub min_local_coverage: f64,
    pub min_source_face_coverage: f64,
    pub max_exact_error_mm: f64,
    pub max_attribute_error: f64,
    pub cancellation: Option<Arc<AtomicBool>>,
}
impl Default for LineageLimits {
    fn default() -> Self {
        Self {
            max_faces: 5_000_000,
            max_entries: 15_000_000,
            max_bytes: 1024 * 1024 * 1024,
            max_steps: 100_000_000,
            max_elapsed_ms: 30_000,
            max_distance_mm: 0.25,
            min_normal_dot: 0.95,
            min_local_coverage: 0.95,
            min_source_face_coverage: 0.95,
            max_exact_error_mm: 1e-8,
            max_attribute_error: 1e-8,
            cancellation: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LineageReport {
    pub unchanged: u64,
    pub split: u64,
    pub merged: u64,
    pub projected: u64,
    pub generated: u64,
    pub removed: u64,
    pub unresolved: u64,
    pub ambiguous: u64,
    pub exact_complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectionKind {
    Surface,
    Boundary,
    Opening,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeRef {
    pub face: FaceRef,
    pub edge: u8,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundaryEdgeMap {
    pub source: EdgeRef,
    pub child: EdgeRef,
}
pub struct BoundaryWitness<'a> {
    pub edges: &'a [BoundaryEdgeMap],
}

#[derive(Debug, Clone)]
pub enum FeatureTransfer {
    Carried {
        set: FaceSet,
        /// Minimum per-source-face represented area; projection additionally
        /// requires independently checked local overlap coverage.
        minimum_source_face_coverage: f64,
        projected_faces: u64,
    },
    Unresolved {
        reason: String,
        minimum_source_face_coverage: f64,
    },
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new("lineage_invalid", message, 2);
    error.field = Some(field.into());
    error
}
fn budget(field: &str) -> ModelError {
    let mut error = ModelError::new(
        "lineage_budget_exceeded",
        format!("Lineage exceeds {field}"),
        2,
    );
    error.field = Some(field.into());
    error
}
fn checked_bytes<T>(count: usize) -> ModelResult<u64> {
    u64::try_from(count)
        .ok()
        .and_then(|n| n.checked_mul(size_of::<T>() as u64))
        .ok_or_else(|| budget("max_bytes"))
}
fn add(a: u64, b: u64) -> ModelResult<u64> {
    a.checked_add(b).ok_or_else(|| budget("max_bytes"))
}

fn find_root(parents: &mut [usize], mut face: usize, work: &mut Work<'_>) -> ModelResult<usize> {
    while parents[face] != face {
        work.step(1)?;
        parents[face] = parents[parents[face]];
        face = parents[face];
    }
    Ok(face)
}

/// Require a bijection between a declared component ID and an actual
/// edge-connected island within each object. A duplicated ID on a separate
/// nearby support cannot make it eligible for projection. Vertex-only contact
/// does not join islands. The caller binds these policy labels to the exact
/// parent revision and child candidate when publishing the relation.
fn check_components(
    asset: &ModelAsset,
    labels: &[FaceDomain],
    limits: &LineageLimits,
    work: &mut Work<'_>,
) -> ModelResult<Vec<Option<u32>>> {
    let mut start = 0usize;
    let mut single_components = Vec::new();
    single_components
        .try_reserve_exact(asset.objects.len())
        .map_err(|_| budget("max_bytes"))?;
    for object in &asset.objects {
        work.step(1)?;
        let mesh = asset
            .meshes
            .get(object.mesh)
            .ok_or_else(|| invalid("domains", "Object mesh absent"))?;
        let n = mesh.triangles.len();
        let end = start.checked_add(n).ok_or_else(|| budget("max_faces"))?;
        let object_labels = labels
            .get(start..end)
            .ok_or_else(|| invalid("domains", "Component labels absent"))?;
        let estimate = u64::try_from(n)
            .ok()
            .and_then(|v| v.checked_mul(344))
            .ok_or_else(|| budget("max_bytes"))?;
        if estimate > limits.max_bytes {
            return Err(budget("max_bytes"));
        }
        let mut parents: Vec<usize> = Vec::new();
        let mut sizes: Vec<usize> = Vec::new();
        parents
            .try_reserve_exact(n)
            .map_err(|_| budget("max_bytes"))?;
        sizes
            .try_reserve_exact(n)
            .map_err(|_| budget("max_bytes"))?;
        parents.extend(0..n);
        sizes.resize(n, 1);
        let mut edges: BTreeMap<(u32, u32), usize> = BTreeMap::new();
        for (face, row) in mesh.triangles.iter().enumerate() {
            work.step(3)?;
            if row
                .iter()
                .any(|&vertex| vertex as usize >= mesh.positions.len())
            {
                return Err(invalid("triangles", "Component scan found absent vertex"));
            }
            for corner in 0..3 {
                let (a, b) = (row[corner], row[(corner + 1) % 3]);
                if a == b {
                    return Err(invalid("triangles", "Degenerate indexed edge"));
                }
                let key = (a.min(b), a.max(b));
                if let Some(&other) = edges.get(&key) {
                    let mut left = find_root(&mut parents, face, work)?;
                    let mut right = find_root(&mut parents, other, work)?;
                    if left != right {
                        if sizes[left] < sizes[right] {
                            std::mem::swap(&mut left, &mut right);
                        }
                        parents[right] = left;
                        sizes[left] = sizes[left]
                            .checked_add(sizes[right])
                            .ok_or_else(|| budget("max_faces"))?;
                    }
                } else {
                    edges.insert(key, face);
                }
            }
        }
        drop(edges);
        let mut root_to_label = BTreeMap::new();
        let mut label_to_root = BTreeMap::new();
        for (face, label) in object_labels.iter().enumerate() {
            work.step(1)?;
            let root = find_root(&mut parents, face, work)?;
            if root_to_label
                .insert(root, label.component)
                .is_some_and(|prior| prior != label.component)
                || label_to_root
                    .insert(label.component, root)
                    .is_some_and(|prior| prior != root)
            {
                return Err(invalid(
                    "domains.component",
                    "Component label disagrees with indexed-edge connectivity",
                ));
            }
        }
        single_components.push(if root_to_label.len() == 1 {
            root_to_label.values().next().copied()
        } else {
            None
        });
        start = end;
    }
    Ok(single_components)
}

struct Work<'a> {
    limits: &'a LineageLimits,
    started: Instant,
    steps: u64,
}
impl Work<'_> {
    fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|x| x.load(Ordering::Relaxed))
        {
            return Err(ModelError::new(
                "lineage_cancelled",
                "Lineage cancelled",
                130,
            ));
        }
        if self.started.elapsed() >= Duration::from_millis(self.limits.max_elapsed_ms) {
            return Err(budget("max_elapsed_ms"));
        }
        Ok(())
    }
    fn step(&mut self, count: u64) -> ModelResult<()> {
        self.steps = self
            .steps
            .checked_add(count)
            .ok_or_else(|| budget("max_steps"))?;
        if self.steps > self.limits.max_steps {
            return Err(budget("max_steps"));
        }
        if self.steps & 1023 == 0 || count == 0 {
            self.check()?;
        }
        Ok(())
    }
}
fn work(limits: &LineageLimits) -> ModelResult<Work<'_>> {
    if limits.max_faces == 0
        || limits.max_entries == 0
        || limits.max_bytes == 0
        || limits.max_steps == 0
        || limits.max_elapsed_ms == 0
        || !limits.max_distance_mm.is_finite()
        || limits.max_distance_mm < 0.0
        || !limits.min_normal_dot.is_finite()
        || !(0.0..=1.0).contains(&limits.min_normal_dot)
        || !limits.min_local_coverage.is_finite()
        || !(0.0..=1.0).contains(&limits.min_local_coverage)
        || !limits.min_source_face_coverage.is_finite()
        || !(0.0..=1.0).contains(&limits.min_source_face_coverage)
        || !limits.max_exact_error_mm.is_finite()
        || limits.max_exact_error_mm < 0.0
        || !limits.max_attribute_error.is_finite()
        || limits.max_attribute_error < 0.0
    {
        return Err(invalid(
            "limits",
            "Lineage limits must be finite and positive where required",
        ));
    }
    let work = Work {
        limits,
        started: Instant::now(),
        steps: 0,
    };
    work.check()?;
    Ok(work)
}

fn face_count(asset: &ModelAsset) -> ModelResult<usize> {
    asset.objects.iter().try_fold(0usize, |n, object| {
        let mesh = asset
            .meshes
            .get(object.mesh)
            .ok_or_else(|| invalid("objects.mesh", "Object mesh absent"))?;
        n.checked_add(mesh.triangles.len())
            .ok_or_else(|| budget("max_faces"))
    })
}
fn object_offsets(asset: &ModelAsset) -> ModelResult<Vec<u64>> {
    let mut out = Vec::new();
    out.try_reserve_exact(asset.objects.len() + 1)
        .map_err(|_| budget("max_bytes"))?;
    out.push(0_u64);
    for object in &asset.objects {
        let faces = asset
            .meshes
            .get(object.mesh)
            .ok_or_else(|| invalid("objects.mesh", "Object mesh absent"))?
            .triangles
            .len() as u64;
        out.push(
            out.last()
                .unwrap()
                .checked_add(faces)
                .ok_or_else(|| budget("max_faces"))?,
        );
    }
    Ok(out)
}
fn face_at(asset: &ModelAsset, offsets: &[u64], index: usize) -> ModelResult<FaceRef> {
    let object = offsets
        .partition_point(|&start| start <= index as u64)
        .saturating_sub(1);
    let instance = asset
        .objects
        .get(object)
        .ok_or_else(|| invalid("face", "Face index outside objects"))?;
    let face = index
        .checked_sub(offsets[object] as usize)
        .ok_or_else(|| invalid("face", "Face index underflow"))?;
    if face >= asset.meshes[instance.mesh].triangles.len() {
        return Err(invalid("face", "Face index outside mesh"));
    }
    Ok(FaceRef {
        object,
        mesh: instance.mesh,
        face,
    })
}
fn source_face(parent: &ModelAsset, csr: &CsrLineage, entry: Ancestor) -> ModelResult<FaceRef> {
    let source = csr
        .source_table
        .get(entry.source_mesh as usize)
        .ok_or_else(|| invalid("entries.source_mesh", "Source table index absent"))?;
    let object = source.object as usize;
    let mesh = source.mesh as usize;
    let instance = parent
        .objects
        .get(object)
        .ok_or_else(|| invalid("source_table.object", "Source object absent"))?;
    if instance.mesh != mesh
        || parent
            .meshes
            .get(mesh)
            .is_none_or(|m| entry.face as usize >= m.triangles.len())
    {
        return Err(invalid(
            "entries.face",
            "Source face/mesh disagrees with parent",
        ));
    }
    Ok(FaceRef {
        object,
        mesh,
        face: entry.face as usize,
    })
}
fn position(asset: &ModelAsset, face: FaceRef, corner: usize) -> ModelResult<[f64; 3]> {
    let mesh = &asset.meshes[face.mesh];
    let index = *mesh
        .triangles
        .get(face.face)
        .ok_or_else(|| invalid("face", "Face absent"))?
        .get(corner)
        .ok_or_else(|| invalid("corner", "Corner absent"))? as usize;
    mesh.positions
        .get(index)
        .copied()
        .ok_or_else(|| invalid("triangles", "Vertex index absent"))
}
fn world(asset: &ModelAsset, face: FaceRef, corner: usize) -> ModelResult<[f64; 3]> {
    let p = position(asset, face, corner)?;
    let m = &asset.objects[face.object].transform;
    let q = [
        m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2] + m[0][3],
        m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2] + m[1][3],
        m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2] + m[2][3],
    ];
    if q.iter().any(|x| !x.is_finite()) {
        return Err(invalid("positions", "Nonfinite world position"));
    }
    Ok(q)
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
fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}
fn triangle(asset: &ModelAsset, face: FaceRef) -> ModelResult<[[f64; 3]; 3]> {
    Ok([
        world(asset, face, 0)?,
        world(asset, face, 1)?,
        world(asset, face, 2)?,
    ])
}
fn area(t: [[f64; 3]; 3]) -> f64 {
    norm(cross(sub(t[1], t[0]), sub(t[2], t[0]))) * 0.5
}
fn near(a: [f64; 3], b: [f64; 3], tolerance: f64) -> bool {
    norm(sub(a, b)) <= tolerance
}
fn same_object(parent: &ModelAsset, source: FaceRef, child: &ModelAsset, target: FaceRef) -> bool {
    parent.objects[source.object].id == child.objects[target.object].id
        && parent.objects[source.object].transform == child.objects[target.object].transform
}
fn attr_at<const N: usize>(
    rows: &Option<Vec<[f64; N]>>,
    face: usize,
    corner: usize,
) -> Option<[f64; N]> {
    rows.as_ref()
        .and_then(|r| r.get(face.checked_mul(3)?.checked_add(corner)?))
        .copied()
}
fn attributes_match<const N: usize>(
    parent: &Option<Vec<[f64; N]>>,
    source: FaceRef,
    child: &Option<Vec<[f64; N]>>,
    target: FaceRef,
    target_corner: usize,
    weights: [f64; 3],
    tolerance: f64,
    normalize: bool,
) -> bool {
    match (parent, child) {
        (None, None) => true,
        (Some(_), Some(_)) => {
            let Some(actual) = attr_at(child, target.face, target_corner) else {
                return false;
            };
            let (Some(a), Some(b), Some(c)) = (
                attr_at(parent, source.face, 0),
                attr_at(parent, source.face, 1),
                attr_at(parent, source.face, 2),
            ) else {
                return false;
            };
            let mut expected: [f64; N] =
                std::array::from_fn(|i| a[i] * weights[0] + b[i] * weights[1] + c[i] * weights[2]);
            if normalize {
                // STL facet normals are advisory and may be exactly zero. The cut
                // kernel retains that absence of direction, including cancellation
                // of opposing authored normals; it must not invent a normal here.
                if expected.iter().all(|x| *x == 0.0) {
                    return actual.iter().all(|x| *x == 0.0);
                }
                // Scale before squaring, matching the kernel's finite-vector rule.
                // Tiny or very large finite authored normals remain checkable.
                let scale = expected.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
                if !scale.is_finite() || !expected.iter().all(|x| x.is_finite()) {
                    return false;
                }
                for x in &mut expected {
                    *x /= scale;
                }
                let length = expected.iter().map(|x| x * x).sum::<f64>().sqrt();
                for x in &mut expected {
                    *x /= length;
                }
            }
            actual
                .iter()
                .zip(expected)
                .all(|(x, y)| x.is_finite() && y.is_finite() && (*x - y).abs() <= tolerance)
        }
        _ => false,
    }
}
fn validate_corner(
    parent: &ModelAsset,
    source: FaceRef,
    child: &ModelAsset,
    target: FaceRef,
    target_corner: usize,
    weights: [f64; 3],
    limits: &LineageLimits,
) -> ModelResult<()> {
    if weights
        .iter()
        .any(|w| !w.is_finite() || *w < 0.0 || *w > 1.0)
        || (weights.iter().sum::<f64>() - 1.0).abs() > 1e-10
    {
        return Err(invalid(
            "corner_traces",
            "Split corner barycentric weights invalid",
        ));
    }
    let a = position(parent, source, 0)?;
    let b = position(parent, source, 1)?;
    let c = position(parent, source, 2)?;
    let expected =
        std::array::from_fn(|i| a[i] * weights[0] + b[i] * weights[1] + c[i] * weights[2]);
    if !near(
        position(child, target, target_corner)?,
        expected,
        limits.max_exact_error_mm,
    ) {
        return Err(invalid(
            "corner_traces",
            "Split corner position differs from source interpolation",
        ));
    }
    let p = &parent.meshes[source.mesh];
    let c = &child.meshes[target.mesh];
    let interpolated = !weights.iter().any(|&w| w == 1.0);
    if !attributes_match(
        &p.corner_normals,
        source,
        &c.corner_normals,
        target,
        target_corner,
        weights,
        limits.max_attribute_error,
        interpolated,
    ) || !attributes_match(
        &p.corner_uv0,
        source,
        &c.corner_uv0,
        target,
        target_corner,
        weights,
        limits.max_attribute_error,
        false,
    ) || !attributes_match(
        &p.corner_colours,
        source,
        &c.corner_colours,
        target,
        target_corner,
        weights,
        limits.max_attribute_error,
        false,
    ) {
        return Err(invalid(
            "corner_traces",
            "Split corner attributes differ from explicit source interpolation",
        ));
    }
    Ok(())
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn source_index(offsets: &[u64], face: FaceRef) -> ModelResult<usize> {
    usize::try_from(
        *offsets
            .get(face.object)
            .ok_or_else(|| invalid("source", "Object offset absent"))?,
    )
    .ok()
    .and_then(|n| n.checked_add(face.face))
    .ok_or_else(|| budget("max_faces"))
}
fn same_attrs(parent: &ModelAsset, source: FaceRef, child: &ModelAsset, target: FaceRef) -> bool {
    let p = &parent.meshes[source.mesh];
    let c = &child.meshes[target.mesh];
    if p.face_materials.get(source.face).is_none()
        || p.face_materials.get(source.face) != c.face_materials.get(target.face)
    {
        return false;
    }
    if p.corner_normals
        .as_ref()
        .is_some_and(|rows| rows.len() < (source.face + 1) * 3)
        || c.corner_normals
            .as_ref()
            .is_some_and(|rows| rows.len() < (target.face + 1) * 3)
        || p.corner_uv0
            .as_ref()
            .is_some_and(|rows| rows.len() < (source.face + 1) * 3)
        || c.corner_uv0
            .as_ref()
            .is_some_and(|rows| rows.len() < (target.face + 1) * 3)
        || p.corner_colours
            .as_ref()
            .is_some_and(|rows| rows.len() < (source.face + 1) * 3)
        || c.corner_colours
            .as_ref()
            .is_some_and(|rows| rows.len() < (target.face + 1) * 3)
    {
        return false;
    }
    (0..3).all(|corner| {
        attr_at(&p.corner_normals, source.face, corner)
            == attr_at(&c.corner_normals, target.face, corner)
            && p.corner_normals.is_some() == c.corner_normals.is_some()
            && attr_at(&p.corner_uv0, source.face, corner)
                == attr_at(&c.corner_uv0, target.face, corner)
            && p.corner_uv0.is_some() == c.corner_uv0.is_some()
            && attr_at(&p.corner_colours, source.face, corner)
                == attr_at(&c.corner_colours, target.face, corner)
            && p.corner_colours.is_some() == c.corner_colours.is_some()
    })
}
fn centroid(t: [[f64; 3]; 3]) -> [f64; 3] {
    std::array::from_fn(|i| (t[0][i] + t[1][i] + t[2][i]) / 3.0)
}
fn projected_overlap(source: [[f64; 3]; 3], child: [[f64; 3]; 3]) -> f64 {
    let normal = cross(sub(source[1], source[0]), sub(source[2], source[0]));
    let drop_axis = (0..3)
        .max_by(|&a, &b| normal[a].abs().total_cmp(&normal[b].abs()))
        .unwrap();
    let coordinates = |p: [f64; 3]| -> [f64; 2] {
        match drop_axis {
            0 => [p[1], p[2]],
            1 => [p[0], p[2]],
            _ => [p[0], p[1]],
        }
    };
    let source = source.map(coordinates);
    let child = child.map(coordinates);
    let cross2 = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    let signed_source = cross2(source[0], source[1], source[2]);
    if !signed_source.is_finite() || signed_source == 0.0 {
        return 0.0;
    }
    let orientation = signed_source.signum();
    let mut polygon = [[0.0; 2]; 8];
    polygon[..3].copy_from_slice(&child);
    let mut count = 3usize;
    for edge in 0..3 {
        let a = source[edge];
        let b = source[(edge + 1) % 3];
        let mut next = [[0.0; 2]; 8];
        let mut next_count = 0usize;
        for current in 0..count {
            let previous = polygon[(current + count - 1) % count];
            let point = polygon[current];
            let dp = orientation * cross2(a, b, previous);
            let dq = orientation * cross2(a, b, point);
            if (dp >= 0.0) != (dq >= 0.0) {
                let fraction = dp / (dp - dq);
                if next_count >= next.len() {
                    return 0.0;
                }
                next[next_count] = [
                    previous[0] + fraction * (point[0] - previous[0]),
                    previous[1] + fraction * (point[1] - previous[1]),
                ];
                next_count += 1;
            }
            if dq >= 0.0 {
                if next_count >= next.len() {
                    return 0.0;
                }
                next[next_count] = point;
                next_count += 1;
            }
        }
        polygon = next;
        count = next_count;
        if count == 0 {
            return 0.0;
        }
    }
    let mut twice_area = 0.0;
    for i in 0..count {
        let a = polygon[i];
        let b = polygon[(i + 1) % count];
        twice_area += a[0] * b[1] - a[1] * b[0];
    }
    (twice_area.abs() / signed_source.abs()).clamp(0.0, 1.0)
}

fn checked_projection(
    parent: &ModelAsset,
    source: FaceRef,
    child: &ModelAsset,
    target: FaceRef,
    evidence: ProjectionEvidence,
    limits: &LineageLimits,
) -> ModelResult<f64> {
    if !evidence.distance_mm.is_finite()
        || evidence.distance_mm < 0.0
        || !evidence.normal_dot.is_finite()
        || !(-1.0..=1.0).contains(&evidence.normal_dot)
        || !evidence.local_coverage.is_finite()
        || !(0.0..=1.0).contains(&evidence.local_coverage)
        || evidence.local_coverage < limits.min_local_coverage
    {
        return Err(invalid(
            "projection",
            "Projection metric or local coverage invalid",
        ));
    }
    let p = triangle(parent, source)?;
    let c = triangle(child, target)?;
    let pn = cross(sub(p[1], p[0]), sub(p[2], p[0]));
    let cn = cross(sub(c[1], c[0]), sub(c[2], c[0]));
    let (pl, cl) = (norm(pn), norm(cn));
    if pl == 0.0 || cl == 0.0 || !pl.is_finite() || !cl.is_finite() {
        return Err(invalid("projection", "Degenerate projected triangle"));
    }
    let actual_dot = dot(pn, cn) / (pl * cl);
    // Centroid distance is deliberately conservative; no nearest-face claim.
    let distance = norm(sub(centroid(p), centroid(c)));
    let overlap = projected_overlap(p, c);
    let child_overlap = projected_overlap(c, p);
    if !distance.is_finite()
        || distance > limits.max_distance_mm
        || distance > evidence.distance_mm + limits.max_exact_error_mm
        || actual_dot < limits.min_normal_dot
        || (actual_dot - evidence.normal_dot).abs() > 1e-6
        || !overlap.is_finite()
        || overlap < limits.min_local_coverage
        || !child_overlap.is_finite()
        || child_overlap < limits.min_local_coverage
        || evidence.local_coverage > overlap.min(child_overlap) + 1e-6
        || c.iter()
            .any(|point| dot(sub(*point, p[0]), pn).abs() / pl > limits.max_distance_mm)
    {
        return Err(invalid(
            "projection",
            "Projected geometry exceeds distance, normal or measured overlap bounds",
        ));
    }
    Ok(overlap)
}

fn lineage_resident_bytes(
    parent: &ModelAsset,
    child: &ModelAsset,
    csr: &CsrLineage,
    parent_faces: usize,
    child_faces: usize,
) -> ModelResult<u64> {
    let objects = parent
        .objects
        .len()
        .checked_add(child.objects.len())
        .and_then(|n| n.checked_add(2))
        .ok_or_else(|| budget("max_bytes"))?;
    let mut bytes = 0_u64;
    for part in [
        checked_bytes::<u64>(csr.offsets.len())?,
        checked_bytes::<Ancestor>(csr.entries.len())?,
        checked_bytes::<FaceClass>(csr.classes.len())?,
        checked_bytes::<CornerTrace>(csr.corner_traces.len())?,
        checked_bytes::<ProjectionEvidence>(csr.projection.len())?,
        checked_bytes::<SourceMesh>(csr.source_table.len())?,
        checked_bytes::<LineageMethod>(csr.methods.len())?,
        checked_bytes::<FaceDomain>(parent_faces)?,
        checked_bytes::<FaceDomain>(child_faces)?,
        checked_bytes::<u8>(parent_faces)?,
        checked_bytes::<u64>(objects)?,
        checked_bytes::<Option<u32>>(objects)?,
    ] {
        bytes = add(bytes, part)?;
    }
    for source in &csr.source_table {
        for length in [
            source.revision.document_id.len(),
            source.revision.revision.len(),
            source.revision.revision_sha256.len(),
            source.positions_sha256.len(),
            source.triangles_sha256.len(),
            source.face_materials_sha256.len(),
            source.corner_normals_sha256.as_ref().map_or(0, String::len),
            source.corner_uv0_sha256.as_ref().map_or(0, String::len),
            source.corner_colours_sha256.as_ref().map_or(0, String::len),
        ] {
            bytes = add(
                bytes,
                u64::try_from(length).map_err(|_| budget("max_bytes"))?,
            )?;
        }
    }
    Ok(bytes)
}

/// Validate actual faces and bounded CSR before any caller stores lineage.
/// `exact_complete` is false for projected or merged relations: qualified
/// projection may carry a feature, but cannot become exact lineage.
pub fn validate_lineage(
    parent: &ModelAsset,
    child: &ModelAsset,
    csr: &CsrLineage,
    domains: &DomainMaps<'_>,
    limits: &LineageLimits,
) -> ModelResult<LineageReport> {
    let mut work = work(limits)?;
    validate_lineage_impl(parent, child, csr, domains, limits, &mut work)
}

fn validate_lineage_impl(
    parent: &ModelAsset,
    child: &ModelAsset,
    csr: &CsrLineage,
    domains: &DomainMaps<'_>,
    limits: &LineageLimits,
    work: &mut Work<'_>,
) -> ModelResult<LineageReport> {
    let parent_faces = face_count(parent)?;
    let child_faces = face_count(child)?;
    if parent_faces > limits.max_faces
        || child_faces > limits.max_faces
        || csr.entries.len() > limits.max_entries
        || csr.source_table.len() > limits.max_faces
        || csr.corner_traces.len() > child_faces
        || csr.projection.len() > csr.entries.len()
    {
        return Err(budget("max_faces/max_entries"));
    }
    if parent_faces != 0 && csr.source_table.is_empty() {
        return Err(invalid(
            "source_table",
            "Nonempty parent needs an exact source table",
        ));
    }
    if domains.parent.len() != parent_faces
        || domains.child.len() != child_faces
        || csr.classes.len() != child_faces
        || csr.offsets.len()
            != child_faces
                .checked_add(1)
                .ok_or_else(|| budget("max_faces"))?
        || csr.child_object_offsets.len()
            != child
                .objects
                .len()
                .checked_add(1)
                .ok_or_else(|| budget("max_faces"))?
    {
        return Err(invalid("csr", "Object/face/domain array lengths disagree"));
    }
    let bytes = lineage_resident_bytes(parent, child, csr, parent_faces, child_faces)?;
    if bytes > limits.max_bytes {
        return Err(budget("max_bytes"));
    }
    let projected_components = if csr
        .classes
        .iter()
        .any(|class| matches!(class, FaceClass::Projected))
    {
        // At most one asset's edge map is resident at once. Include both
        // conservative estimates in admission to cover relation + maps.
        let topology_bytes = u64::try_from(parent_faces.max(child_faces))
            .ok()
            .and_then(|n| n.checked_mul(344))
            .ok_or_else(|| budget("max_bytes"))?;
        if add(bytes, topology_bytes)? > limits.max_bytes {
            return Err(budget("max_bytes"));
        }
        Some((
            check_components(parent, domains.parent, limits, work)?,
            check_components(child, domains.child, limits, work)?,
        ))
    } else {
        None
    };
    let parent_offsets = object_offsets(parent)?;
    let child_offsets = object_offsets(child)?;
    if csr.child_object_offsets != child_offsets {
        return Err(invalid(
            "child_object_offsets",
            "Child object face order differs",
        ));
    }
    if csr.offsets.first() != Some(&0)
        || csr.offsets.last() != Some(&(csr.entries.len() as u64))
        || csr.offsets.windows(2).any(|pair| pair[0] > pair[1])
    {
        return Err(invalid(
            "offsets",
            "CSR offsets must be monotone and end at entries length",
        ));
    }
    let mut seen = Vec::new();
    seen.try_reserve_exact(parent_faces)
        .map_err(|_| budget("max_bytes"))?;
    seen.resize(parent_faces, 0_u8);
    for source in &csr.source_table {
        work.step(1)?;
        let object = parent
            .objects
            .get(source.object as usize)
            .ok_or_else(|| invalid("source_table", "Source object absent"))?;
        if object.mesh != source.mesh as usize
            || source.corner_normals_sha256.is_some()
                != parent.meshes[object.mesh].corner_normals.is_some()
            || source.corner_uv0_sha256.is_some() != parent.meshes[object.mesh].corner_uv0.is_some()
            || source.corner_colours_sha256.is_some()
                != parent.meshes[object.mesh].corner_colours.is_some()
            || source.revision.document_id.len() > 64
            || source.revision.revision.is_empty()
            || source.revision.revision.len() > 32
            || !valid_hash(&source.revision.revision_sha256)
            || !valid_hash(&source.positions_sha256)
            || !valid_hash(&source.triangles_sha256)
            || !valid_hash(&source.face_materials_sha256)
            || [
                source.corner_normals_sha256.as_deref(),
                source.corner_uv0_sha256.as_deref(),
                source.corner_colours_sha256.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|hash| !valid_hash(hash))
        {
            return Err(invalid(
                "source_table",
                "Source object or immutable buffer hashes invalid",
            ));
        }
        if source.revision != csr.source_table[0].revision {
            return Err(invalid(
                "source_table",
                "Mixed parent revisions require an explicit merge map",
            ));
        }
    }
    if csr.methods.is_empty() || csr.methods.len() > limits.max_entries {
        return Err(invalid(
            "methods",
            "Lineage method table empty or oversized",
        ));
    }
    let mut report = LineageReport::default();
    let mut corner_cursor = 0_usize;
    let mut projection_cursor = 0_usize;
    for child_index in 0..child_faces {
        work.step(1)?;
        let target = face_at(child, &child_offsets, child_index)?;
        let start = csr.offsets[child_index] as usize;
        let end = csr.offsets[child_index + 1] as usize;
        let ancestors = &csr.entries[start..end];
        let corner = csr
            .corner_traces
            .get(corner_cursor)
            .filter(|item| item.child_face == child_index as u64);
        if csr
            .corner_traces
            .get(corner_cursor)
            .is_some_and(|item| item.child_face < child_index as u64)
        {
            return Err(invalid(
                "corner_traces",
                "Corner traces not strictly ordered",
            ));
        }
        if corner.is_some() && !matches!(csr.classes[child_index], FaceClass::Split) {
            return Err(invalid(
                "corner_traces",
                "Only split faces may have source corner traces",
            ));
        }
        match csr.classes[child_index] {
            FaceClass::Generated(_) | FaceClass::Unresolved => {
                if !ancestors.is_empty() || corner.is_some() {
                    return Err(invalid(
                        "classes",
                        "Generated/unresolved face cannot inherit a source",
                    ));
                }
                if matches!(csr.classes[child_index], FaceClass::Generated(_)) {
                    let material = child.meshes[target.mesh]
                        .face_materials
                        .get(target.face)
                        .ok_or_else(|| {
                            invalid("generated", "Generated face has no deliberate material row")
                        })?;
                    if material.is_some_and(|index| index as usize >= child.materials.len()) {
                        return Err(invalid("generated", "Generated face material index absent"));
                    }
                    report.generated += 1;
                } else {
                    report.unresolved += 1;
                }
            }
            class => {
                if ancestors.is_empty() {
                    return Err(invalid("entries", "Mapped face has no source"));
                }
                if matches!(
                    class,
                    FaceClass::Unchanged | FaceClass::Split | FaceClass::Projected
                ) && ancestors.len() != 1
                    || matches!(class, FaceClass::Merged) && ancestors.len() < 2
                {
                    return Err(invalid("classes", "Face class and source count disagree"));
                }
                for (relative, &entry) in ancestors.iter().enumerate() {
                    work.step(1)?;
                    let source = source_face(parent, csr, entry)?;
                    let method = csr
                        .methods
                        .get(entry.method as usize)
                        .ok_or_else(|| invalid("entries.method", "Method table index absent"))?;
                    if (*method == LineageMethod::Projection)
                        != matches!(class, FaceClass::Projected)
                    {
                        return Err(invalid(
                            "entries.method",
                            "Method disagrees with face class",
                        ));
                    }
                    let parent_index = source_index(&parent_offsets, source)?;
                    seen[parent_index] = 1;
                    if !same_object(parent, source, child, target) {
                        return Err(invalid(
                            "entries",
                            "Lineage crosses object identity or transform",
                        ));
                    }
                    if domains.parent[parent_index] != domains.child[child_index] {
                        return Err(invalid(
                            "domains",
                            "Lineage crosses component, role or region labels",
                        ));
                    }
                    if matches!(class, FaceClass::Projected) {
                        let (parent_components, child_components) =
                            projected_components.as_ref().unwrap();
                        let label = domains.parent[parent_index].component;
                        if parent_components[source.object] != Some(label)
                            || child_components[target.object] != Some(label)
                        {
                            return Err(invalid(
                                "domains.component",
                                "Projection requires one verified edge-connected component per object",
                            ));
                        }
                        if parent.meshes[source.mesh].face_materials.get(source.face)
                            != child.meshes[target.mesh].face_materials.get(target.face)
                        {
                            return Err(invalid(
                                "projection.material",
                                "Projected face crosses material identity",
                            ));
                        }
                    }
                    let entry_index = start + relative;
                    if *method == LineageMethod::Projection {
                        let evidence = csr
                            .projection
                            .get(projection_cursor)
                            .filter(|item| item.entry == entry_index as u64)
                            .ok_or_else(|| {
                                invalid("projection", "Projected entry lacks metrics")
                            })?;
                        checked_projection(parent, source, child, target, *evidence, limits)?;
                        projection_cursor += 1;
                    } else if csr
                        .projection
                        .get(projection_cursor)
                        .is_some_and(|item| item.entry <= entry_index as u64)
                    {
                        return Err(invalid(
                            "projection",
                            "Evidence references an exact or repeated entry",
                        ));
                    }
                    match class {
                        FaceClass::Unchanged => {
                            let mut positions_equal = true;
                            for i in 0..3 {
                                work.step(1)?;
                                positions_equal &=
                                    position(parent, source, i)? == position(child, target, i)?;
                            }
                            if !positions_equal || !same_attrs(parent, source, child, target) {
                                return Err(invalid(
                                    "unchanged",
                                    "Unchanged face geometry, material or corners differ",
                                ));
                            }
                        }
                        FaceClass::Split => {
                            let trace = corner.ok_or_else(|| {
                                invalid(
                                    "corner_traces",
                                    "Split face needs barycentric corner evidence",
                                )
                            })?;
                            if parent.meshes[source.mesh].face_materials.get(source.face)
                                != child.meshes[target.mesh].face_materials.get(target.face)
                            {
                                return Err(invalid("split", "Split face material changed"));
                            }
                            for i in 0..3 {
                                work.step(1)?;
                                validate_corner(
                                    parent,
                                    source,
                                    child,
                                    target,
                                    i,
                                    trace.weights[i],
                                    limits,
                                )?;
                            }
                            if area(triangle(child, target)?)
                                > area(triangle(parent, source)?) + limits.max_exact_error_mm
                            {
                                return Err(invalid("split", "Split face exceeds source area"));
                            }
                        }
                        FaceClass::Projected => {}
                        FaceClass::Merged => {}
                        _ => unreachable!(),
                    }
                }
                if corner.is_some() {
                    corner_cursor += 1;
                }
                match class {
                    FaceClass::Unchanged => report.unchanged += 1,
                    FaceClass::Split => report.split += 1,
                    FaceClass::Merged => {
                        report.merged += 1;
                        report.ambiguous += 1;
                    }
                    FaceClass::Projected => report.projected += 1,
                    _ => unreachable!(),
                }
            }
        }
    }
    if corner_cursor != csr.corner_traces.len() || projection_cursor != csr.projection.len() {
        return Err(invalid(
            "csr",
            "Unused or out-of-order corner/projection evidence",
        ));
    }
    for used in seen {
        work.step(1)?;
        if used == 0 {
            report.removed += 1;
        }
    }
    report.exact_complete =
        report.unresolved == 0 && report.ambiguous == 0 && report.projected == 0;
    work.check()?;
    Ok(report)
}

fn edge(asset: &ModelAsset, reference: EdgeRef) -> ModelResult<(usize, u32, u32, [[f64; 3]; 2])> {
    if reference.edge >= 3 {
        return Err(invalid("boundary", "Edge corner must be 0..2"));
    }
    let face = reference.face;
    let object = asset
        .objects
        .get(face.object)
        .ok_or_else(|| invalid("boundary", "Object absent"))?;
    if object.mesh != face.mesh {
        return Err(invalid("boundary", "Face mesh differs from object"));
    }
    let mesh = asset
        .meshes
        .get(face.mesh)
        .ok_or_else(|| invalid("boundary", "Mesh absent"))?;
    let row = mesh
        .triangles
        .get(face.face)
        .ok_or_else(|| invalid("boundary", "Face absent"))?;
    let a = row[reference.edge as usize];
    let b = row[(reference.edge as usize + 1) % 3];
    let positions = [
        world(asset, face, reference.edge as usize)?,
        world(asset, face, (reference.edge as usize + 1) % 3)?,
    ];
    Ok((face.object, a.min(b), a.max(b), positions))
}
fn selected_boundary_edges(
    asset: &ModelAsset,
    set: &FaceSet,
    work: &mut Work<'_>,
) -> ModelResult<BTreeMap<(usize, u32, u32), u32>> {
    let mut counts = BTreeMap::new();
    for &face in set.faces() {
        let object = asset
            .objects
            .get(face.object)
            .ok_or_else(|| invalid("boundary", "Object absent"))?;
        if object.mesh != face.mesh {
            return Err(invalid("boundary", "Mesh differs from object"));
        }
        let mesh = asset
            .meshes
            .get(face.mesh)
            .ok_or_else(|| invalid("boundary", "Mesh absent"))?;
        let row = mesh
            .triangles
            .get(face.face)
            .ok_or_else(|| invalid("boundary", "Face absent"))?;
        work.step(3)?;
        for corner in 0..3 {
            let (a, b) = (row[corner], row[(corner + 1) % 3]);
            let count = counts
                .entry((face.object, a.min(b), a.max(b)))
                .or_insert(0_u32);
            *count = count.saturating_add(1);
        }
    }
    counts.retain(|_, count| *count == 1);
    Ok(counts)
}
fn boundary_survives(
    parent: &ModelAsset,
    child: &ModelAsset,
    source_set: &FaceSet,
    child_set: &FaceSet,
    witness: &BoundaryWitness<'_>,
    limits: &LineageLimits,
    work: &mut Work<'_>,
) -> ModelResult<bool> {
    if witness.edges.is_empty() || witness.edges.len() > limits.max_entries {
        return Ok(false);
    }
    let selected = source_set
        .len()
        .checked_add(child_set.len())
        .ok_or_else(|| budget("max_bytes"))?;
    let estimated = add(
        checked_bytes::<BoundaryEdgeMap>(witness.edges.len())?,
        u64::try_from(selected)
            .ok()
            .and_then(|n| n.checked_mul(3 * 96))
            .ok_or_else(|| budget("max_bytes"))?,
    )?;
    let estimated = add(
        estimated,
        u64::try_from(witness.edges.len())
            .ok()
            .and_then(|n| n.checked_mul(2 * 96))
            .ok_or_else(|| budget("max_bytes"))?,
    )?;
    if estimated > limits.max_bytes {
        return Err(budget("max_bytes"));
    }
    let source_edges = selected_boundary_edges(parent, source_set, work)?;
    let child_edges = selected_boundary_edges(child, child_set, work)?;
    if witness.edges.len() != source_edges.len() || witness.edges.len() != child_edges.len() {
        return Ok(false);
    }
    let mut source_seen = BTreeMap::new();
    let mut child_seen = BTreeMap::new();
    for pair in witness.edges {
        work.step(1)?;
        if source_set.faces().binary_search(&pair.source.face).is_err()
            || child_set.faces().binary_search(&pair.child.face).is_err()
        {
            return Ok(false);
        }
        let (so, sa, sb, sp) = edge(parent, pair.source)?;
        let (co, ca, cb, cp) = edge(child, pair.child)?;
        if parent.objects[so].id != child.objects[co].id
            || !(near(sp[0], cp[0], limits.max_exact_error_mm)
                && near(sp[1], cp[1], limits.max_exact_error_mm)
                || near(sp[0], cp[1], limits.max_exact_error_mm)
                    && near(sp[1], cp[0], limits.max_exact_error_mm))
        {
            return Ok(false);
        }
        if !source_edges.contains_key(&(so, sa, sb))
            || !child_edges.contains_key(&(co, ca, cb))
            || source_seen.insert((so, sa, sb), ()).is_some()
            || child_seen.insert((co, ca, cb), ()).is_some()
        {
            return Ok(false);
        }
    }
    Ok(source_seen.len() == source_edges.len() && child_seen.len() == child_edges.len())
}

/// Transfer checked exact descendants and a restricted, measured projection.
/// Projected coverage remains approximate and never makes `exact_complete` true.
/// The caller must bind policy labels to the immutable parent/candidate record.
pub fn transfer_feature(
    feature: &ResolvedFeature,
    parent: &ModelAsset,
    child: &ModelAsset,
    csr: &CsrLineage,
    domains: &DomainMaps<'_>,
    protection: ProtectionKind,
    boundary: Option<&BoundaryWitness<'_>>,
    limits: &LineageLimits,
) -> ModelResult<FeatureTransfer> {
    let mut work = work(limits)?;
    let report = validate_lineage_impl(parent, child, csr, domains, limits, &mut work)?;
    let Resolution::Resolved { set, .. } = &feature.status else {
        return Ok(FeatureTransfer::Unresolved {
            reason: "Parent feature was already unresolved".into(),
            minimum_source_face_coverage: 0.0,
        });
    };
    if set.is_empty() {
        return Ok(FeatureTransfer::Unresolved {
            reason: "Parent feature has no face membership".into(),
            minimum_source_face_coverage: 0.0,
        });
    }
    let child_count = face_count(child)?;
    let scratch = add(
        checked_bytes::<f64>(set.len())?
            .checked_mul(2)
            .ok_or_else(|| budget("max_bytes"))?,
        checked_bytes::<FaceRef>(child_count)?,
    )?;
    let scratch = add(scratch, checked_bytes::<Option<FaceRef>>(set.len())?)?;
    let scratch = add(scratch, checked_bytes::<u8>(set.len())?)?;
    let scratch = add(scratch, checked_bytes::<u64>(child.objects.len() + 1)?)?;
    let mut peak = add(
        lineage_resident_bytes(parent, child, csr, face_count(parent)?, child_count)?,
        scratch,
    )?;
    peak = add(peak, checked_bytes::<FaceRef>(set.len())?)?;
    if report.projected != 0 {
        let topology = u64::try_from(face_count(parent)?.max(child_count))
            .ok()
            .and_then(|n| n.checked_mul(344))
            .ok_or_else(|| budget("max_bytes"))?;
        peak = add(peak, topology)?;
    }
    if matches!(protection, ProtectionKind::Boundary) {
        let selected = set
            .len()
            .checked_add(child_count)
            .ok_or_else(|| budget("max_bytes"))?;
        let edge_maps = u64::try_from(selected)
            .ok()
            .and_then(|n| n.checked_mul(3 * 96))
            .ok_or_else(|| budget("max_bytes"))?;
        peak = add(peak, edge_maps)?;
        if let Some(witness) = boundary {
            peak = add(peak, checked_bytes::<BoundaryEdgeMap>(witness.edges.len())?)?;
            peak = add(
                peak,
                u64::try_from(witness.edges.len())
                    .ok()
                    .and_then(|n| n.checked_mul(2 * 96))
                    .ok_or_else(|| budget("max_bytes"))?,
            )?;
        }
    }
    if peak > limits.max_bytes {
        return Err(budget("max_bytes"));
    }
    let child_offsets = object_offsets(child)?;
    let mut represented = Vec::new();
    represented
        .try_reserve_exact(set.len())
        .map_err(|_| budget("max_bytes"))?;
    represented.resize(set.len(), 0.0_f64);
    let mut source_area = Vec::new();
    source_area
        .try_reserve_exact(set.len())
        .map_err(|_| budget("max_bytes"))?;
    for &source in set.faces() {
        work.step(1)?;
        let instance = parent
            .objects
            .get(source.object)
            .ok_or_else(|| invalid("feature", "Selected source object absent"))?;
        if instance.mesh != source.mesh {
            return Err(invalid("feature", "Selected source mesh differs"));
        }
        let area = area(triangle(parent, source)?);
        if area <= 0.0 || !area.is_finite() {
            return Err(invalid("feature", "Selected source face degenerate"));
        }
        source_area.push(area);
    }
    let mut first_child = Vec::new();
    first_child
        .try_reserve_exact(set.len())
        .map_err(|_| budget("max_bytes"))?;
    first_child.resize(set.len(), None);
    let mut descendant_kind = Vec::new();
    descendant_kind
        .try_reserve_exact(set.len())
        .map_err(|_| budget("max_bytes"))?;
    descendant_kind.resize(set.len(), 0_u8);
    let mut out = Vec::new();
    out.try_reserve_exact(child_count)
        .map_err(|_| budget("max_bytes"))?;
    let mut unsafe_relation = report.unresolved != 0;
    let mut projected_faces = 0_u64;
    for child_index in 0..child_count {
        work.step(1)?;
        let start = csr.offsets[child_index] as usize;
        let end = csr.offsets[child_index + 1] as usize;
        let ancestors = &csr.entries[start..end];
        let mut selected_index = None;
        for &entry in ancestors {
            work.step(1)?;
            let source = source_face(parent, csr, entry)?;
            if let Ok(index) = set.faces().binary_search(&source) {
                selected_index = Some(index);
            }
        }
        let Some(selected_index) = selected_index else {
            continue;
        };
        if !matches!(
            csr.classes[child_index],
            FaceClass::Unchanged | FaceClass::Split | FaceClass::Projected
        ) || ancestors.len() != 1
        {
            unsafe_relation = true;
            continue;
        }
        if feature.protect
            && matches!(protection, ProtectionKind::Surface)
            && !matches!(csr.classes[child_index], FaceClass::Unchanged)
        {
            unsafe_relation = true;
            continue;
        }
        let target = face_at(child, &child_offsets, child_index)?;
        let class = csr.classes[child_index];
        if let Some(previous) = first_child[selected_index] {
            // A cut can yield at most two non-overlapping split pieces from
            // one triangle. No duplicate unchanged/projected descendants.
            if !matches!(class, FaceClass::Split)
                || descendant_kind[selected_index] != 2
                || projected_overlap(triangle(child, previous)?, triangle(child, target)?) > 1e-10
            {
                unsafe_relation = true;
                continue;
            }
        } else {
            first_child[selected_index] = Some(target);
            descendant_kind[selected_index] = match class {
                FaceClass::Unchanged => 1,
                FaceClass::Split => 2,
                FaceClass::Projected => 3,
                _ => unreachable!(),
            };
        }
        out.push(target);
        let contribution = if matches!(class, FaceClass::Projected) {
            projected_faces += 1;
            projected_overlap(
                triangle(parent, source_face(parent, csr, ancestors[0])?)?,
                triangle(child, target)?,
            ) * source_area[selected_index]
        } else {
            area(triangle(child, target)?)
        };
        represented[selected_index] += contribution;
    }
    let mut minimum = 1.0_f64;
    for (covered, source) in represented.iter().zip(&source_area) {
        work.step(1)?;
        if *covered > *source + limits.max_exact_error_mm {
            unsafe_relation = true;
        }
        minimum = minimum.min((covered / source).min(1.0));
    }
    if unsafe_relation || minimum < limits.min_source_face_coverage {
        return Ok(FeatureTransfer::Unresolved {
            reason: if unsafe_relation {
                "Feature touches ambiguous, overlapping or unresolved lineage"
            } else {
                "At least one source face lacks required surviving area"
            }
            .into(),
            minimum_source_face_coverage: minimum,
        });
    }
    let child_set = FaceSet::from_sorted_unique(child, out)?;
    if matches!(protection, ProtectionKind::Opening) {
        return Ok(FeatureTransfer::Unresolved {
            reason: "Opening needs independent through-region and clearance survival proof".into(),
            minimum_source_face_coverage: minimum,
        });
    }
    if matches!(protection, ProtectionKind::Boundary) {
        let survived = match boundary {
            Some(witness) => {
                boundary_survives(parent, child, set, &child_set, witness, limits, &mut work)?
            }
            None => false,
        };
        if !survived {
            return Ok(FeatureTransfer::Unresolved {
                reason: "Protected boundary lacks complete surviving edge correspondence".into(),
                minimum_source_face_coverage: minimum,
            });
        }
    }
    work.check()?;
    Ok(FeatureTransfer::Carried {
        set: child_set,
        minimum_source_face_coverage: minimum,
        projected_faces,
    })
}

#[cfg(test)]
mod tests {
    use super::super::feature::CarrySource;
    use super::super::mesh::{IDENTITY, Mesh, ModelObject};
    use super::*;

    #[test]
    fn generated_plinth_bottom_has_distinct_persisted_identity() {
        let names: Vec<_> = [
            GeneratedKind::Cap,
            GeneratedKind::PlinthTop,
            GeneratedKind::PlinthSide,
            GeneratedKind::PlinthBottom,
            GeneratedKind::Other,
        ]
        .into_iter()
        .map(|kind| serde_json::to_value(kind).unwrap())
        .collect();
        assert_eq!(
            names,
            vec![
                serde_json::json!("cap"),
                serde_json::json!("plinth_top"),
                serde_json::json!("plinth_side"),
                serde_json::json!("plinth_bottom"),
                serde_json::json!("other")
            ]
        );
        let bottom = FaceClass::Generated(GeneratedKind::PlinthBottom);
        let encoded = serde_json::to_value(bottom).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({"kind":"generated","generated":"plinth_bottom"})
        );
        assert_eq!(
            serde_json::from_value::<FaceClass>(encoded).unwrap(),
            bottom
        );
        assert_ne!(bottom, FaceClass::Generated(GeneratedKind::Other));
    }

    fn mesh(points: Vec<[f64; 3]>, faces: Vec<[u32; 3]>) -> Mesh {
        let materials = vec![None; faces.len()];
        Mesh {
            id: "mesh".into(),
            positions: points,
            triangles: faces,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: materials,
        }
    }
    fn asset(mesh: Mesh) -> ModelAsset {
        ModelAsset {
            meshes: vec![mesh],
            objects: vec![ModelObject {
                id: "body".into(),
                name: "body".into(),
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
    fn parent() -> ModelAsset {
        asset(mesh(
            vec![
                [0., 0., 0.],
                [1., 0., 0.],
                [0., 1., 0.],
                [10., 0., 0.],
                [11., 0., 0.],
                [10., 1., 0.],
            ],
            vec![[0, 1, 2], [3, 4, 5]],
        ))
    }
    fn source() -> SourceMesh {
        SourceMesh {
            object: 0,
            mesh: 0,
            revision: ModelBinding {
                document_id: "document".into(),
                revision: "r0001".into(),
                revision_sha256: "a".repeat(64),
            },
            positions_sha256: "b".repeat(64),
            triangles_sha256: "c".repeat(64),
            corner_normals_sha256: None,
            corner_uv0_sha256: None,
            corner_colours_sha256: None,
            face_materials_sha256: "d".repeat(64),
        }
    }
    fn csr(classes: Vec<FaceClass>, offsets: Vec<u64>, entries: Vec<Ancestor>) -> CsrLineage {
        CsrLineage {
            source_table: vec![source()],
            methods: vec![LineageMethod::ExactCut],
            child_object_offsets: vec![0, classes.len() as u64],
            offsets,
            entries,
            classes,
            corner_traces: vec![],
            projection: vec![],
        }
    }
    fn selected(parent: &ModelAsset, protect: bool) -> ResolvedFeature {
        ResolvedFeature {
            feature_id: "f0001".into(),
            name: "ear".into(),
            protect,
            status: Resolution::Resolved {
                set: FaceSet::from_faces(
                    parent,
                    [FaceRef {
                        object: 0,
                        mesh: 0,
                        face: 0,
                    }],
                )
                .unwrap(),
                source: CarrySource::DeclaredSelections { selections: vec![] },
            },
        }
    }
    fn domain(count: usize) -> Vec<FaceDomain> {
        vec![
            FaceDomain {
                component: 0,
                role: 7,
                region: 3
            };
            count
        ]
    }
    fn first() -> Ancestor {
        Ancestor {
            source_mesh: 0,
            face: 0,
            method: 0,
        }
    }

    #[test]
    fn exact_cut_keeps_feature_and_does_not_inherit_generated_cap() {
        let parent = parent();
        let child = asset(mesh(
            vec![
                [0., 0., 0.],
                [1., 0., 0.],
                [0., 1., 0.],
                [0., 0., 1.],
                [1., 0., 1.],
                [0., 1., 1.],
            ],
            vec![[0, 1, 2], [3, 4, 5]],
        ));
        let csr = csr(
            vec![
                FaceClass::Unchanged,
                FaceClass::Generated(GeneratedKind::Cap),
            ],
            vec![0, 1, 1],
            vec![first()],
        );
        let p = domain(2);
        let c = domain(2);
        let domains = DomainMaps {
            parent: &p,
            child: &c,
        };
        let report =
            validate_lineage(&parent, &child, &csr, &domains, &LineageLimits::default()).unwrap();
        assert_eq!(
            (report.unchanged, report.generated, report.removed),
            (1, 1, 1)
        );
        assert!(report.exact_complete);
        let transfer = transfer_feature(
            &selected(&parent, false),
            &parent,
            &child,
            &csr,
            &domains,
            ProtectionKind::Surface,
            None,
            &LineageLimits::default(),
        )
        .unwrap();
        let FeatureTransfer::Carried {
            set,
            projected_faces,
            ..
        } = transfer
        else {
            panic!("exact member should carry")
        };
        assert_eq!(projected_faces, 0);
        assert_eq!(
            set.faces(),
            &[FaceRef {
                object: 0,
                mesh: 0,
                face: 0
            }]
        );
    }

    #[test]
    fn split_advisory_normals_preserve_zero_and_normalize_finite_extremes() {
        let source = FaceRef {
            object: 0,
            mesh: 0,
            face: 0,
        };
        let weights = [0.5, 0.5, 0.0];
        let zero = Some(vec![[0.0; 3]; 3]);
        assert!(attributes_match(
            &zero, source, &zero, source, 0, weights, 1e-6, true
        ));
        let invented = Some(vec![[1e-12, 0.0, 0.0]; 3]);
        assert!(!attributes_match(
            &zero, source, &invented, source, 0, weights, 1e-6, true
        ));
        let opposed = Some(vec![[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0; 3]]);
        assert!(attributes_match(
            &opposed, source, &zero, source, 0, weights, 1e-6, true
        ));
        let unit = Some(vec![[1.0, 0.0, 0.0]; 3]);
        for magnitude in [1e-300, 1e300] {
            let parent = Some(vec![[magnitude, 0.0, 0.0]; 3]);
            assert!(attributes_match(
                &parent, source, &unit, source, 0, weights, 1e-6, true
            ));
            assert!(!attributes_match(
                &parent, source, &zero, source, 0, weights, 1e-6, true
            ));
        }
    }

    #[test]
    fn split_barycentric_corners_verify_uv_colour_normal_and_material() {
        let mut parent = asset(mesh(
            vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            vec![[0, 1, 2]],
        ));
        parent.meshes[0].corner_uv0 = Some(vec![[0., 0.], [1., 0.], [0., 1.]]);
        parent.meshes[0].corner_colours =
            Some(vec![[1., 0., 0., 1.], [0., 1., 0., 1.], [0., 0., 1., 1.]]);
        parent.meshes[0].corner_normals = Some(vec![[0., 0., 1.]; 3]);
        let mut child = asset(mesh(
            vec![[0., 0., 0.], [0.5, 0., 0.], [0., 0.5, 0.]],
            vec![[0, 1, 2]],
        ));
        child.meshes[0].corner_uv0 = Some(vec![[0., 0.], [0.5, 0.], [0., 0.5]]);
        child.meshes[0].corner_colours = Some(vec![
            [1., 0., 0., 1.],
            [0.5, 0.5, 0., 1.],
            [0.5, 0., 0.5, 1.],
        ]);
        child.meshes[0].corner_normals = Some(vec![[0., 0., 1.]; 3]);
        let mut csr = csr(vec![FaceClass::Split], vec![0, 1], vec![first()]);
        csr.source_table[0].corner_normals_sha256 = Some("e".repeat(64));
        csr.source_table[0].corner_uv0_sha256 = Some("f".repeat(64));
        csr.source_table[0].corner_colours_sha256 = Some("0".repeat(64));
        csr.corner_traces.push(CornerTrace {
            child_face: 0,
            weights: [[1., 0., 0.], [0.5, 0.5, 0.], [0.5, 0., 0.5]],
        });
        let p = domain(1);
        let c = domain(1);
        let domains = DomainMaps {
            parent: &p,
            child: &c,
        };
        assert_eq!(
            validate_lineage(&parent, &child, &csr, &domains, &LineageLimits::default())
                .unwrap()
                .split,
            1
        );
        child.meshes[0].corner_uv0.as_mut().unwrap()[1] = [0.6, 0.];
        assert_eq!(
            validate_lineage(&parent, &child, &csr, &domains, &LineageLimits::default())
                .unwrap_err()
                .field
                .as_deref(),
            Some("corner_traces")
        );
    }

    #[test]
    fn qualified_projection_carries_only_with_measured_overlap_and_real_component() {
        let parent = asset(mesh(
            vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            vec![[0, 1, 2]],
        ));
        let child = asset(mesh(
            vec![[0.01, 0., 0.], [1.01, 0., 0.], [0.01, 1., 0.]],
            vec![[0, 1, 2]],
        ));
        let mut csr = csr(vec![FaceClass::Projected], vec![0, 1], vec![first()]);
        csr.methods = vec![LineageMethod::Projection];
        csr.projection.push(ProjectionEvidence {
            entry: 0,
            distance_mm: 0.01,
            normal_dot: 1.,
            local_coverage: 0.97,
        });
        let p = domain(1);
        let c = domain(1);
        let domains = DomainMaps {
            parent: &p,
            child: &c,
        };
        let report =
            validate_lineage(&parent, &child, &csr, &domains, &LineageLimits::default()).unwrap();
        assert_eq!((report.projected, report.ambiguous), (1, 0));
        assert!(!report.exact_complete);
        let transfer = transfer_feature(
            &selected(&parent, false),
            &parent,
            &child,
            &csr,
            &domains,
            ProtectionKind::Surface,
            None,
            &LineageLimits::default(),
        )
        .unwrap();
        let FeatureTransfer::Carried {
            set,
            projected_faces,
            minimum_source_face_coverage,
        } = transfer
        else {
            panic!("bounded projection should carry")
        };
        assert_eq!(projected_faces, 1);
        assert_eq!(set.len(), 1);
        assert!(minimum_source_face_coverage >= 0.95 && minimum_source_face_coverage < 1.0);
        csr.projection[0].local_coverage = 1.0;
        assert_eq!(
            validate_lineage(&parent, &child, &csr, &domains, &LineageLimits::default())
                .unwrap_err()
                .field
                .as_deref(),
            Some("projection")
        );
    }

    #[test]
    fn nearby_disconnected_support_cannot_borrow_component_label() {
        let parent = asset(mesh(
            vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            vec![[0, 1, 2]],
        ));
        let child = asset(mesh(
            vec![
                [0.01, 0., 0.],
                [1.01, 0., 0.],
                [0.01, 1., 0.],
                [0.01, 0., 0.1],
                [1.01, 0., 0.1],
                [0.01, 1., 0.1],
            ],
            vec![[0, 1, 2], [3, 4, 5]],
        ));
        let mut csr = csr(
            vec![
                FaceClass::Projected,
                FaceClass::Generated(GeneratedKind::Other),
            ],
            vec![0, 1, 1],
            vec![first()],
        );
        csr.methods = vec![LineageMethod::Projection];
        csr.projection.push(ProjectionEvidence {
            entry: 0,
            distance_mm: 0.01,
            normal_dot: 1.,
            local_coverage: 0.97,
        });
        let p = domain(1);
        let c = domain(2); // false same-component claim on disconnected support
        let domains = DomainMaps {
            parent: &p,
            child: &c,
        };
        assert_eq!(
            validate_lineage(&parent, &child, &csr, &domains, &LineageLimits::default())
                .unwrap_err()
                .field
                .as_deref(),
            Some("domains.component")
        );
        let c = [
            FaceDomain {
                component: 0,
                role: 7,
                region: 3,
            },
            FaceDomain {
                component: 1,
                role: 7,
                region: 3,
            },
        ];
        let domains = DomainMaps {
            parent: &p,
            child: &c,
        };
        assert_eq!(
            validate_lineage(&parent, &child, &csr, &domains, &LineageLimits::default())
                .unwrap_err()
                .field
                .as_deref(),
            Some("domains.component")
        ); // Valid two-island labels still lack a cross-revision component anchor.
    }

    #[test]
    fn protected_boundary_needs_every_edge_and_opening_needs_clearance_proof() {
        let parent = asset(mesh(
            vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            vec![[0, 1, 2]],
        ));
        let child = parent.clone();
        let csr = csr(vec![FaceClass::Unchanged], vec![0, 1], vec![first()]);
        let p = domain(1);
        let c = domain(1);
        let domains = DomainMaps {
            parent: &p,
            child: &c,
        };
        let face = FaceRef {
            object: 0,
            mesh: 0,
            face: 0,
        };
        let edges: Vec<_> = (0..3)
            .map(|edge| BoundaryEdgeMap {
                source: EdgeRef { face, edge },
                child: EdgeRef { face, edge },
            })
            .collect();
        let limits = LineageLimits::default();
        assert!(matches!(
            transfer_feature(
                &selected(&parent, true),
                &parent,
                &child,
                &csr,
                &domains,
                ProtectionKind::Boundary,
                Some(&BoundaryWitness { edges: &edges }),
                &limits
            )
            .unwrap(),
            FeatureTransfer::Carried { .. }
        ));
        assert!(matches!(
            transfer_feature(
                &selected(&parent, true),
                &parent,
                &child,
                &csr,
                &domains,
                ProtectionKind::Boundary,
                Some(&BoundaryWitness { edges: &edges[..2] }),
                &limits
            )
            .unwrap(),
            FeatureTransfer::Unresolved { .. }
        ));
        assert!(matches!(
            transfer_feature(
                &selected(&parent, true),
                &parent,
                &child,
                &csr,
                &domains,
                ProtectionKind::Opening,
                Some(&BoundaryWitness { edges: &edges }),
                &limits
            )
            .unwrap(),
            FeatureTransfer::Unresolved { .. }
        ));
    }

    #[test]
    fn malformed_csr_cancel_and_tight_budget_refuse_without_partial_report() {
        let parent = parent();
        let child = parent.clone();
        let mut csr = csr(
            vec![FaceClass::Unchanged, FaceClass::Unchanged],
            vec![0, 1, 2],
            vec![
                first(),
                Ancestor {
                    source_mesh: 0,
                    face: 1,
                    method: 0,
                },
            ],
        );
        let p = domain(2);
        let c = domain(2);
        let domains = DomainMaps {
            parent: &p,
            child: &c,
        };
        csr.offsets[2] = 3;
        assert_eq!(
            validate_lineage(&parent, &child, &csr, &domains, &LineageLimits::default())
                .unwrap_err()
                .field
                .as_deref(),
            Some("offsets")
        );
        csr.offsets[2] = 2;
        let token = Arc::new(AtomicBool::new(true));
        let limits = LineageLimits {
            cancellation: Some(token),
            ..LineageLimits::default()
        };
        assert_eq!(
            validate_lineage(&parent, &child, &csr, &domains, &limits)
                .unwrap_err()
                .exit_code,
            130
        );
        let limits = LineageLimits {
            max_bytes: 1,
            ..LineageLimits::default()
        };
        assert_eq!(
            validate_lineage(&parent, &child, &csr, &domains, &limits)
                .unwrap_err()
                .code,
            "lineage_budget_exceeded"
        );
    }
}
