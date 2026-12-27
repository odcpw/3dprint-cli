//! Checked, immutable native Model export. Codec output alone is not a qualified
//! export: the exact bytes are reopened and both geometries pass every FM04 gate
//! before this module asks the publisher to make the directory visible.
pub(crate) mod codec;
pub(crate) mod feature_map;
mod publication;
pub(crate) mod read;
pub(crate) mod record;

use super::super::{
    check::{self, CheckName, CheckOptions, CheckReport, CheckStatus, ShellScope, Verdict},
    document::{MAX_MANIFEST_BYTES, RevisionRecord},
    feature::{self, FeatureLimits},
    import::validate_asset,
    intent::{self, FeatureIntent, IntentDocument, IntentLimits},
    intent_store,
    intersection::IntersectionScope,
    mesh::{IDENTITY, ImportLimits, Mesh, ModelAsset, ModelError, ModelObject, ModelResult},
    observation::ModelBinding,
    requests, store, transaction_budget,
};
use crate::{
    evidence::{self, Artifact},
    manufacturing::Requirement,
};
pub use codec::{CodecFormat, CodecLimits};
use codec::{CodecWriteReport, ReopenedExport};
use feature_map::ExportIdentity;
pub use feature_map::FeatureMapLimits;
use publication::ExportStage;
use record::{EXPORT_SCHEMA, ExportRecord};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const REQUEST_SCHEMA: &str = "3dp/model-export-request/1";
const CHECK_NAMES: [CheckName; 8] = [
    CheckName::DegenerateFaces,
    CheckName::DuplicateFaces,
    CheckName::BoundaryEdges,
    CheckName::NonmanifoldEdges,
    CheckName::NonmanifoldVertices,
    CheckName::WindingCoherence,
    CheckName::ShellOrientation,
    CheckName::Intersections,
];

fn fail(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "Keep the original revision and request; correct the located export input or raise an explicit bounded allowance.".into();
    e
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    fail("model_export_invalid", field, message, 2)
}
fn budget(field: &str, message: impl Into<String>) -> ModelError {
    fail("model_export_budget_exceeded", field, message, 2)
}
fn changed(field: &str, message: impl Into<String>) -> ModelError {
    fail("model_artifact_changed", field, message, 5)
}
fn io(path: &Path, cause: std::io::Error) -> ModelError {
    fail(
        "model_export_io",
        "path",
        format!("{}: {cause}", path.display()),
        4,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributeLossPolicy {
    AllowReported,
    RequireNone,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExportLimits {
    pub max_request_bytes: u64,
    pub max_admitted_bytes: u64,
    pub max_output_bytes: u64,
    /// Observed native work of the two geometry checks only (source, then reopened),
    /// debited from one shared allowance. Codec, reopen, feature-map, feature-resolution
    /// and intent stages are bounded by `max_elapsed_ms` and bytes, not by this count.
    pub max_work_steps: u64,
    pub max_elapsed_ms: u64,
    pub max_exports: usize,
    pub feature: FeatureLimits,
    pub intent: IntentLimits,
    pub codec: CodecLimits,
    pub feature_map: FeatureMapLimits,
    pub check: CheckOptions,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}
impl Default for ExportLimits {
    fn default() -> Self {
        let mut check = CheckOptions::default();
        check.scope = ShellScope::World;
        check.intersections.as_mut().unwrap().scope = IntersectionScope::AllObjects;
        Self {
            max_request_bytes: 1024 * 1024,
            max_admitted_bytes: 2 * 1024 * 1024 * 1024,
            max_output_bytes: 1024 * 1024 * 1024,
            max_work_steps: 1_000_000_000,
            max_elapsed_ms: 180_000,
            max_exports: 100_000,
            feature: FeatureLimits::default(),
            intent: IntentLimits::default(),
            codec: CodecLimits::default(),
            feature_map: FeatureMapLimits::default(),
            check,
            cancellation: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportRequest {
    pub schema: String,
    pub model: ModelBinding,
    pub format: CodecFormat,
    pub attribute_loss: AttributeLossPolicy,
    pub max_stl_position_error_mm: Option<f64>,
    #[serde(default)]
    pub additional_requirements: Vec<Requirement>,
    #[serde(default)]
    pub limits: ExportLimits,
}

struct Guard<'a> {
    start: Instant,
    limits: &'a ExportLimits,
}
impl Guard<'_> {
    fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(fail(
                "model_export_cancelled",
                "cancellation",
                "Export cancelled",
                130,
            ));
        }
        if self.start.elapsed() >= Duration::from_millis(self.limits.max_elapsed_ms) {
            return Err(budget("max_elapsed_ms", "Export deadline exhausted"));
        }
        Ok(())
    }
    fn remaining_ms(&self, child: u64) -> ModelResult<u64> {
        self.check()?;
        let left = self
            .limits
            .max_elapsed_ms
            .saturating_sub(self.start.elapsed().as_millis().min(u64::MAX as u128) as u64);
        if left == 0 {
            return Err(budget("max_elapsed_ms", "Export deadline exhausted"));
        }
        Ok(child.min(left))
    }
}

/// Conservative live-memory admission, not an RSS measurement. A retained
/// reservation remains charged; a transient is considered only at its peak.
#[derive(Default)]
struct Admission {
    retained: u64,
    peak: u64,
    max: u64,
}
impl Admission {
    fn new(max: u64) -> ModelResult<Self> {
        if max == 0 {
            return Err(budget(
                "max_admitted_bytes",
                "Require a positive byte budget",
            ));
        }
        Ok(Self {
            max,
            ..Self::default()
        })
    }
    fn hold(&mut self, bytes: u64, field: &str) -> ModelResult<()> {
        self.retained = self
            .retained
            .checked_add(bytes)
            .ok_or_else(|| budget(field, "Admission byte count overflow"))?;
        self.transient(0, field)
    }
    fn transient(&mut self, bytes: u64, field: &str) -> ModelResult<()> {
        let live = self
            .retained
            .checked_add(bytes)
            .ok_or_else(|| budget(field, "Admission byte count overflow"))?;
        if live > self.max {
            return Err(budget(
                field,
                format!("Need {live} admitted bytes; cap {}", self.max),
            ));
        }
        self.peak = self.peak.max(live);
        Ok(())
    }
    fn remaining(&self) -> u64 {
        self.max.saturating_sub(self.retained)
    }
}

fn checked_add(values: &[u64], field: &str) -> ModelResult<u64> {
    values.iter().try_fold(0_u64, |sum, n| {
        sum.checked_add(*n)
            .ok_or_else(|| budget(field, "Byte or count arithmetic overflow"))
    })
}
fn mul(a: u64, b: u64, field: &str) -> ModelResult<u64> {
    a.checked_mul(b)
        .ok_or_else(|| budget(field, "Byte or count arithmetic overflow"))
}

fn validate_request(request: &ExportRequest, revision: Option<&str>) -> ModelResult<()> {
    if request.schema != REQUEST_SCHEMA {
        return Err(invalid("schema", "Expected 3dp/model-export-request/1"));
    }
    if revision.is_some_and(|r| r != request.model.revision) {
        return Err(changed(
            "revision",
            "Requested revision differs from the exact model binding",
        ));
    }
    if request.limits.max_request_bytes == 0
        || request.limits.max_admitted_bytes == 0
        || request.limits.max_output_bytes == 0
        || request.limits.max_work_steps == 0
        || request.limits.max_elapsed_ms == 0
        || request.limits.max_exports == 0
    {
        return Err(invalid(
            "limits",
            "Every aggregate resource limit must be positive",
        ));
    }
    let limits = &request.limits;
    let intersection = limits.check.intersections.as_ref().ok_or_else(|| {
        invalid(
            "limits.check.intersections",
            "All-object intersections are required",
        )
    })?;
    for (field, value) in [
        ("feature.max_features", limits.feature.max_features as u64),
        ("feature.max_total_faces", limits.feature.max_total_faces),
        (
            "feature.max_working_bytes",
            limits.feature.max_working_bytes,
        ),
        ("feature.max_elapsed_ms", limits.feature.max_elapsed_ms),
        (
            "feature.selection.max_faces",
            limits.feature.selection.max_faces,
        ),
        (
            "feature.selection.max_bytes",
            limits.feature.selection.max_bytes,
        ),
        (
            "feature.selection.max_manifest_bytes",
            limits.feature.selection.max_manifest_bytes,
        ),
        (
            "feature.selection.max_elapsed_ms",
            limits.feature.selection.max_elapsed_ms,
        ),
        ("intent.max_documents", limits.intent.max_documents as u64),
        ("intent.max_features", limits.intent.max_features as u64),
        (
            "intent.max_requirements",
            limits.intent.max_requirements as u64,
        ),
        ("intent.max_total_bytes", limits.intent.max_total_bytes),
        (
            "intent.max_admitted_bytes",
            limits.intent.max_admitted_bytes,
        ),
        ("intent.max_elapsed_ms", limits.intent.max_elapsed_ms),
        ("codec.max_objects", limits.codec.max_objects as u64),
        ("codec.max_triangles", limits.codec.max_triangles as u64),
        ("codec.max_vertices", limits.codec.max_vertices as u64),
        ("codec.max_output_bytes", limits.codec.max_output_bytes),
        ("codec.max_input_bytes", limits.codec.max_input_bytes),
        ("codec.max_decoded_bytes", limits.codec.max_decoded_bytes),
        ("codec.max_xml_bytes", limits.codec.max_xml_bytes),
        ("codec.max_elapsed_ms", limits.codec.max_elapsed_ms),
        (
            "feature_map.max_features",
            limits.feature_map.max_features as u64,
        ),
        (
            "feature_map.max_mapped_faces",
            limits.feature_map.max_mapped_faces,
        ),
        ("feature_map.max_bytes", limits.feature_map.max_bytes),
        (
            "feature_map.max_elapsed_ms",
            limits.feature_map.max_elapsed_ms,
        ),
        (
            "check.max_triangles",
            limits.check.limits.max_triangles as u64,
        ),
        ("check.max_bytes", limits.check.limits.max_bytes),
        (
            "check.max_examples",
            limits.check.limits.max_examples as u64,
        ),
        (
            "check.max_shell_records",
            limits.check.limits.max_shell_records as u64,
        ),
        (
            "check.max_containment_visits",
            limits.check.limits.max_containment_visits,
        ),
        ("check.max_elapsed_ms", limits.check.limits.max_elapsed_ms),
        (
            "check.intersections.max_triangles",
            intersection.limits.max_triangles as u64,
        ),
        (
            "check.intersections.max_bytes",
            intersection.limits.max_bytes,
        ),
        (
            "check.intersections.max_nodes",
            intersection.limits.max_nodes as u64,
        ),
        (
            "check.intersections.max_candidate_tests",
            intersection.limits.max_candidate_tests,
        ),
        (
            "check.intersections.max_node_visits",
            intersection.limits.max_node_visits,
        ),
        (
            "check.intersections.max_elapsed_ms",
            intersection.limits.max_elapsed_ms,
        ),
        (
            "check.intersections.leaf_size",
            intersection.limits.leaf_size as u64,
        ),
        (
            "check.intersections.max_examples",
            intersection.max_examples as u64,
        ),
    ] {
        if value == 0 {
            return Err(invalid(
                &format!("limits.{field}"),
                "Resource limit must be positive",
            ));
        }
    }
    match request.format {
        CodecFormat::BinaryStl => {
            if !request
                .max_stl_position_error_mm
                .is_some_and(|v| v.is_finite() && v >= 0.0)
            {
                return Err(invalid(
                    "max_stl_position_error_mm",
                    "STL requires a finite nonnegative position error allowance",
                ));
            }
        }
        CodecFormat::Plain3mf if request.max_stl_position_error_mm.is_some() => {
            return Err(invalid(
                "max_stl_position_error_mm",
                "This field applies only to STL",
            ));
        }
        _ => {}
    }
    if request.limits.check.scope != ShellScope::World
        || intersection.scope != IntersectionScope::AllObjects
    {
        return Err(invalid(
            "limits.check",
            "Checked export requires world shell scope and all-objects intersections",
        ));
    }
    Ok(())
}

fn read_bounded(path: &Path, limit: u64, guard: Option<&Guard<'_>>) -> ModelResult<Vec<u8>> {
    if let Some(g) = guard {
        g.check()?;
    }
    let meta = fs::symlink_metadata(path).map_err(|e| io(path, e))?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(invalid("path", "Expected a regular non-symlink file"));
    }
    if meta.len() > limit {
        return Err(budget("max_request_bytes", "Input file exceeds byte limit"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| io(path, e))?;
    let actual = file.metadata().map_err(|e| io(path, e))?;
    if !actual.is_file() || actual.len() != meta.len() {
        return Err(changed("path", "Input changed between stat and open"));
    }
    let cap = usize::try_from(actual.len().saturating_add(1))
        .map_err(|_| budget("input", "Input byte length is not addressable"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(cap)
        .map_err(|_| budget("input", "Cannot reserve bounded input"))?;
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| io(path, e))?;
    if bytes.len() as u64 > limit {
        return Err(budget("input", "Input grew beyond byte limit"));
    }
    if bytes.len() as u64 != actual.len() {
        return Err(changed("path", "Input length changed during read"));
    }
    if let Some(g) = guard {
        g.check()?;
    }
    Ok(bytes)
}

fn asset_triangles(record: &RevisionRecord) -> ModelResult<u64> {
    record.objects.iter().try_fold(0_u64, |count, object| {
        let mesh = record
            .meshes
            .get(object.mesh)
            .ok_or_else(|| invalid("record.objects.mesh", "Object mesh index is invalid"))?;
        count
            .checked_add(mesh.triangles.count)
            .ok_or_else(|| budget("triangles", "Expanded face count overflow"))
    })
}

/// Classify a completed native check report. Findings, or inconclusive geometry with
/// the kernel having run, fail the geometry gate (exit 1). A section that stopped
/// without any finding or inconclusive result (aggregate refusal, byte, time or work
/// stop, skipped kernel) is a resource refusal (exit 2) naming the section and the
/// checker's own reason: the geometry was not judged, so it must not read as "bad mesh".
fn check_clear(report: &CheckReport, label: &str) -> ModelResult<()> {
    let geometry = |message: String| fail("model_export_geometry_failed", label, message, 1);
    if report.scope != ShellScope::World || report.checks.len() != CHECK_NAMES.len() {
        return Err(geometry(format!(
            "{label} check report does not carry exactly the eight world-scope sections"
        )));
    }
    let mut incomplete: Option<String> = None;
    for name in CHECK_NAMES {
        let mut matches = report.checks.iter().filter(|section| section.check == name);
        let (Some(section), None) = (matches.next(), matches.next()) else {
            return Err(geometry(
                "Missing or duplicate geometric check section".into(),
            ));
        };
        if section.findings != 0 {
            return Err(geometry(format!(
                "{name:?} found {} {}",
                section.findings, section.unit
            )));
        }
        if section.inconclusive != 0 {
            return Err(fail(
                "model_export_geometry_unresolved",
                label,
                format!(
                    "{name:?} has {} inconclusive {}; the geometry is not qualified",
                    section.inconclusive, section.unit
                ),
                1,
            ));
        }
        if (section.status != CheckStatus::Completed || section.covered != section.total)
            && incomplete.is_none()
        {
            incomplete = Some(format!(
                "{name:?}: {}",
                section
                    .reason
                    .as_deref()
                    .unwrap_or("incomplete coverage without a finding")
            ));
        }
    }
    if let Some(reason) = incomplete {
        return Err(budget(
            &format!("{label}_check"),
            format!(
                "{label} geometry check did not complete ({reason}); raise the check allowance"
            ),
        ));
    }
    if report.verdict != Verdict::Clear || !report.all_clear {
        return Err(geometry(format!(
            "{label} check verdict is not clear although every section completed"
        )));
    }
    Ok(())
}

fn world_face(
    asset: &ModelAsset,
    object_index: usize,
    face_index: usize,
) -> ModelResult<[[f64; 3]; 3]> {
    let object = asset
        .objects
        .get(object_index)
        .ok_or_else(|| changed("object", "Export range names a missing source object"))?;
    let mesh = asset
        .meshes
        .get(object.mesh)
        .ok_or_else(|| changed("mesh", "Source object names a missing mesh"))?;
    let face = mesh
        .triangles
        .get(face_index)
        .ok_or_else(|| changed("face", "Export range names a missing source face"))?;
    let mut world = [[0.0; 3]; 3];
    for (corner, &index) in face.iter().enumerate() {
        let p = *mesh
            .positions
            .get(index as usize)
            .ok_or_else(|| changed("face", "Source face has a missing position"))?;
        world[corner] = std::array::from_fn(|axis| {
            object.transform[axis][0] * p[0]
                + object.transform[axis][1] * p[1]
                + object.transform[axis][2] * p[2]
                + object.transform[axis][3]
        });
        if world[corner].iter().any(|v| !v.is_finite()) {
            return Err(invalid("source.geometry", "Nonfinite world position"));
        }
    }
    Ok(world)
}

/// Named 3MF triangle sets for every directly mapped feature: name, feature ID and runs.
fn triangle_sets_of(map: &feature_map::FeatureMap) -> Vec<codec::TriangleSet> {
    map.features
        .iter()
        .filter_map(|f| match &f.mapping {
            feature_map::ExportMapping::Direct { runs, .. } if !runs.is_empty() => {
                Some(codec::TriangleSet {
                    name: f.name.clone(),
                    identifier: f.feature_id.clone(),
                    runs: runs.clone(),
                })
            }
            _ => None,
        })
        .collect()
}

/// Cross-check every actual decoded face against the source revision, using
/// independent source indexing and transform arithmetic, not the codec hash.
fn compare_reopened(
    source: &ModelAsset,
    written: &CodecWriteReport,
    reopened: &ReopenedExport,
    format: CodecFormat,
    max_stl_error: Option<f64>,
    guard: &Guard<'_>,
) -> ModelResult<[[f64; 3]; 2]> {
    if reopened.format != format
        || reopened.triangles.len() as u64 != written.triangle_count
        || reopened.geometry_sha256 != written.geometry_sha256
        || reopened.bounds_mm != written.bounds_mm
        || written.object_ranges.len() != source.objects.len()
    {
        return Err(changed(
            "mesh",
            "Reopened geometry differs from codec declaration",
        ));
    }
    let mut expected_index = 0_u64;
    let mut original_bounds = [[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]];
    let mut largest_error = 0.0_f64;
    for (object_index, range) in written.object_ranges.iter().enumerate() {
        guard.check()?;
        let object = &source.objects[object_index];
        let mesh = source
            .meshes
            .get(object.mesh)
            .ok_or_else(|| changed("mesh", "Source object mesh is missing"))?;
        if range.object != object_index
            || range.mesh != object.mesh
            || range.first_face != expected_index
            || range.face_count != mesh.triangles.len() as u64
            || range.winding_reversed
        {
            return Err(changed(
                "codec.object_ranges",
                "Codec range omits, repeats or reorders source faces",
            ));
        }
        for face_index in 0..mesh.triangles.len() {
            if face_index & 4095 == 0 {
                guard.check()?;
            }
            let world = world_face(source, object_index, face_index)?;
            let actual = reopened
                .triangles
                .get(expected_index as usize)
                .ok_or_else(|| changed("mesh", "Reopened face is missing"))?;
            for corner in 0..3 {
                let mut delta = [0.0_f64; 3];
                for axis in 0..3 {
                    let original = world[corner][axis];
                    original_bounds[0][axis] = original_bounds[0][axis].min(original);
                    original_bounds[1][axis] = original_bounds[1][axis].max(original);
                    let expected = match format {
                        CodecFormat::BinaryStl => (original as f32) as f64,
                        CodecFormat::Plain3mf => original,
                    };
                    if actual[corner][axis].to_bits() != expected.to_bits() {
                        return Err(changed(
                            "mesh",
                            format!(
                                "Reopened triangle {expected_index}, corner {corner}, axis {axis} differs from the source face"
                            ),
                        ));
                    }
                    delta[axis] = original - actual[corner][axis];
                }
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
                largest_error = largest_error.max(distance);
            }
            expected_index += 1;
        }
    }
    if expected_index != written.triangle_count {
        return Err(changed(
            "codec.object_ranges",
            "Codec face range total differs from source",
        ));
    }
    if format == CodecFormat::BinaryStl {
        let allowed = max_stl_error
            .ok_or_else(|| invalid("max_stl_position_error_mm", "STL tolerance missing"))?;
        if !largest_error.is_finite() || largest_error > allowed {
            return Err(fail(
                "model_export_position_error",
                "max_stl_position_error_mm",
                format!("STL position error {largest_error} mm exceeds declared {allowed} mm"),
                1,
            ));
        }
        let reported = written.stl_quantization.as_ref().ok_or_else(|| {
            changed(
                "codec.stl_quantization",
                "STL quantization report is missing",
            )
        })?;
        if reported.max_position_error_mm.to_bits() != largest_error.to_bits() {
            return Err(changed(
                "codec.stl_quantization",
                "Independent STL position error differs from codec report",
            ));
        }
        for axis in 0..3 {
            for side in 0..2 {
                if (original_bounds[side][axis] - reopened.bounds_mm[side][axis]).abs() > allowed {
                    return Err(changed(
                        "bounds_mm",
                        "Reopened STL bounds exceed declared source quantization",
                    ));
                }
            }
        }
    } else if original_bounds != reopened.bounds_mm || written.stl_quantization.is_some() {
        return Err(changed(
            "bounds_mm",
            "3MF bounds differ from exact source world coordinates",
        ));
    }
    guard.check()?;
    Ok(original_bounds)
}

fn reopened_asset(reopened: &ReopenedExport, guard: &Guard<'_>) -> ModelResult<ModelAsset> {
    let faces = reopened.triangles.len();
    let vertices = faces
        .checked_mul(3)
        .filter(|n| *n <= u32::MAX as usize)
        .ok_or_else(|| budget("codec.max_vertices", "Reopened face indices overflow"))?;
    let mut positions = Vec::new();
    let mut triangles = Vec::new();
    let mut face_materials = Vec::new();
    positions
        .try_reserve_exact(vertices)
        .map_err(|_| budget("max_admitted_bytes", "Cannot reserve reopened positions"))?;
    triangles
        .try_reserve_exact(faces)
        .map_err(|_| budget("max_admitted_bytes", "Cannot reserve reopened faces"))?;
    face_materials.try_reserve_exact(faces).map_err(|_| {
        budget(
            "max_admitted_bytes",
            "Cannot reserve reopened face materials",
        )
    })?;
    for (index, triangle) in reopened.triangles.iter().enumerate() {
        if index & 4095 == 0 {
            guard.check()?;
        }
        let first = u32::try_from(index * 3)
            .map_err(|_| budget("codec.max_vertices", "Reopened index overflow"))?;
        positions.extend_from_slice(triangle);
        triangles.push([first, first + 1, first + 2]);
        face_materials.push(None);
    }
    Ok(ModelAsset {
        meshes: vec![Mesh {
            id: "reopened-export".into(),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials,
        }],
        objects: vec![ModelObject {
            id: "export".into(),
            name: "export".into(),
            mesh: 0,
            transform: IDENTITY,
        }],
        materials: Vec::new(),
        textures: Vec::new(),
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: Vec::new(),
    })
}

fn stage_bytes(stage: &Path, name: &str, bytes: &[u8], max: u64) -> ModelResult<Artifact> {
    if bytes.is_empty() || bytes.len() as u64 > max {
        return Err(budget(
            "max_output_bytes",
            "Staged member exceeds output allowance",
        ));
    }
    let path = stage.join(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| io(&path, e))?;
    file.write_all(bytes).map_err(|e| io(&path, e))?;
    file.sync_all().map_err(|e| io(&path, e))?;
    Ok(Artifact {
        path,
        sha256: evidence::digest_bytes(bytes),
    })
}

/// Write buffer for staged JSON members: one write per 64 KiB, not per token.
const STAGE_BUFFER_BYTES: usize = 64 * 1024;

/// Serialize one staged member through a bounded write buffer, sync it and hash the
/// actual bytes. `retained_elsewhere` is true when the serialized value is already held
/// by its producer (check reports in `run_check`, the feature map by `retained_bytes`),
/// so its live charge is not taken twice; otherwise the value's estimate is held here
/// until the export operation ends.
fn stage_json<T: Serialize>(
    stage: &Path,
    name: &str,
    value: &T,
    max: u64,
    admission: &mut Admission,
    guard: &Guard<'_>,
    retained_elsewhere: bool,
) -> ModelResult<Artifact> {
    guard.check()?;
    let reserve = transaction_budget::json_reserve(value, max)?;
    admission.transient(
        checked_add(
            &[reserve.peak_bytes, STAGE_BUFFER_BYTES as u64],
            "max_admitted_bytes",
        )?,
        "max_admitted_bytes",
    )?;
    let path = stage.join(name);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| io(&path, e))?;
    let mut writer = BufWriter::with_capacity(STAGE_BUFFER_BYTES, file);
    serde_json::to_writer(&mut writer, value)
        .map_err(|e| fail("model_export_io", name, e.to_string(), 4))?;
    // `into_inner` flushes and surfaces a failed final write instead of dropping it.
    let file = writer.into_inner().map_err(|e| io(&path, e.into_error()))?;
    file.sync_all().map_err(|e| io(&path, e))?;
    drop(file);
    guard.check()?;
    let hash = evidence::digest(&path).map_err(|e| io(&path, e))?;
    if !retained_elsewhere {
        admission.hold(reserve.peak_bytes, "max_admitted_bytes")?;
    }
    Ok(Artifact { path, sha256: hash })
}

fn future_artifact(stage: &ExportStage, actual: &Artifact) -> ModelResult<Artifact> {
    let directory = stage
        .destination()
        .file_name()
        .ok_or_else(|| invalid("export", "Published export lacks directory name"))?;
    let name = actual
        .path
        .file_name()
        .ok_or_else(|| invalid("export", "Staged file lacks name"))?;
    Ok(Artifact {
        path: PathBuf::from("exports").join(directory).join(name),
        sha256: actual.sha256.clone(),
    })
}

fn output_room(max: u64, used: u64) -> ModelResult<u64> {
    max.checked_sub(used).filter(|n| *n > 0).ok_or_else(|| {
        budget(
            "max_output_bytes",
            "No room remains for a complete export member",
        )
    })
}
fn count_output(used: &mut u64, item: &Artifact, max: u64) -> ModelResult<()> {
    let bytes = fs::metadata(&item.path)
        .map_err(|e| io(&item.path, e))?
        .len();
    *used = checked_add(&[*used, bytes], "max_output_bytes")?;
    if *used > max {
        return Err(budget(
            "max_output_bytes",
            "Aggregate export files exceed output cap",
        ));
    }
    Ok(())
}

#[derive(Serialize)]
struct SourceCheckSidecar<'a> {
    model: &'a ModelBinding,
    implementation_sha256: &'a str,
    checks: &'a CheckReport,
}
#[derive(Serialize)]
struct ReopenedCheckSidecar<'a> {
    mesh: &'a Artifact,
    implementation_sha256: &'a str,
    checks: &'a CheckReport,
}

fn format_name(format: CodecFormat) -> &'static str {
    match format {
        CodecFormat::BinaryStl => "stl",
        CodecFormat::Plain3mf => "3mf",
    }
}
fn member_name(format: CodecFormat) -> &'static str {
    match format {
        CodecFormat::BinaryStl => "model.stl",
        CodecFormat::Plain3mf => "model.3mf",
    }
}
fn child_intent(
    limits: &IntentLimits,
    guard: &Guard<'_>,
    remaining: u64,
) -> ModelResult<IntentLimits> {
    let mut out = limits.clone();
    out.max_elapsed_ms = guard.remaining_ms(out.max_elapsed_ms)?;
    out.max_total_bytes = out.max_total_bytes.min(remaining);
    out.max_admitted_bytes = out.max_admitted_bytes.min(remaining);
    out.cancellation = guard.limits.cancellation.clone();
    Ok(out)
}
fn child_codec(
    limits: &CodecLimits,
    guard: &Guard<'_>,
    remaining: u64,
    output: u64,
) -> ModelResult<CodecLimits> {
    let mut out = limits.clone();
    out.max_elapsed_ms = guard.remaining_ms(out.max_elapsed_ms)?;
    out.max_input_bytes = out.max_input_bytes.min(output);
    out.max_output_bytes = out.max_output_bytes.min(output);
    out.max_decoded_bytes = out.max_decoded_bytes.min(remaining);
    out.cancellation = guard.limits.cancellation.clone();
    Ok(out)
}
fn child_check(
    limits: &CheckOptions,
    guard: &Guard<'_>,
    remaining: u64,
) -> ModelResult<CheckOptions> {
    let mut out = limits.clone();
    out.limits.max_elapsed_ms = guard.remaining_ms(out.limits.max_elapsed_ms)?;
    out.limits.max_bytes = out.limits.max_bytes.min(remaining);
    out.limits.cancellation = guard.limits.cancellation.clone();
    if let Some(ref mut intersections) = out.intersections {
        // `check_asset` builds and drops the intersection index before topology and
        // shells run, and clamps it to the aggregate `max_bytes` itself. The explicit
        // clamp here keeps that bound visible: one sequential peak, never a sum.
        intersections.limits.max_bytes = intersections.limits.max_bytes.min(out.limits.max_bytes);
        intersections.limits.max_elapsed_ms = intersections
            .limits
            .max_elapsed_ms
            .min(out.limits.max_elapsed_ms);
        intersections.limits.cancellation = guard.limits.cancellation.clone();
    }
    Ok(out)
}
/// One native check under the shared work allowance. Its working memory (topology and
/// shells, or the earlier intersection index, which is dropped first) is admitted as a
/// single transient peak of `child.limits.max_bytes`; the returned report stays live
/// until the export ends and is held at its JSON-shape estimate.
fn run_check(
    asset: &ModelAsset,
    options: &CheckOptions,
    remaining_work: &mut u64,
    admission: &mut Admission,
    guard: &Guard<'_>,
    label: &str,
) -> ModelResult<CheckReport> {
    let child = child_check(options, guard, admission.remaining())?;
    admission.transient(child.limits.max_bytes, "max_admitted_bytes")?;
    let (result, consumed) = check::check_asset_observed(asset, &child, *remaining_work);
    // Observed work is debited once, whatever the outcome.
    *remaining_work = remaining_work.saturating_sub(consumed.total_steps());
    // Cancellation and the export deadline take precedence over any partial report.
    guard.check()?;
    if consumed.aggregate_exhausted {
        return Err(budget(
            "max_work_steps",
            format!(
                "{label} geometry check exhausted the check work allowance; the geometry was not judged"
            ),
        ));
    }
    let report = result.map_err(|error| {
        if error.code == "check_budget_exceeded" {
            budget(
                "max_work_steps",
                format!("{label} geometry check: {}", error.message),
            )
        } else {
            error
        }
    })?;
    check_clear(&report, label)?;
    let retained = transaction_budget::json_reserve(&report, guard.limits.max_output_bytes)?;
    admission.hold(retained.peak_bytes, "max_admitted_bytes")?;
    Ok(report)
}

/// Index of the first object whose placement mirrors (negative determinant of its
/// linear part, scaled by the largest entry so tiny or huge well-conditioned transforms
/// keep their sign). Singular or nonfinite placements are left to the codec's refusal.
fn mirrored_object(asset: &ModelAsset) -> Option<usize> {
    asset.objects.iter().position(|object| {
        let m = object.transform;
        let scale = m[..3]
            .iter()
            .flat_map(|row| row[..3].iter())
            .fold(0.0_f64, |s, v| s.max(v.abs()));
        if !scale.is_finite() || scale == 0.0 {
            return false;
        }
        let a: [[f64; 3]; 3] = std::array::from_fn(|r| std::array::from_fn(|c| m[r][c] / scale));
        let det = a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
            - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
            + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]);
        det < 0.0
    })
}

fn read_revision_bytes(
    document: &Path,
    binding: &ModelBinding,
    guard: &Guard<'_>,
) -> ModelResult<Vec<u8>> {
    let relative = format!("revisions/{}/record.json", binding.revision);
    let file = store::open_document_file(document, &relative)?;
    let size = file
        .metadata()
        .map_err(|e| io(&document.join(&relative), e))?
        .len();
    if size == 0 || size > MAX_MANIFEST_BYTES {
        return Err(budget(
            "revision",
            "Revision metadata is empty or exceeds bound",
        ));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(
            usize::try_from(size + 1)
                .map_err(|_| budget("revision", "Revision length is not addressable"))?,
        )
        .map_err(|_| budget("revision", "Cannot reserve bounded revision bytes"))?;
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io(&document.join(&relative), e))?;
    if bytes.len() as u64 != size || evidence::digest_bytes(&bytes) != binding.revision_sha256 {
        return Err(changed("revision", "Revision bytes changed during export"));
    }
    guard.check()?;
    Ok(bytes)
}

/// Bind an exact immutable revision and exact request bytes, qualify source and
/// reopened geometry, resolve every semantic carrier, then atomically publish
/// one complete export directory. HEAD and source geometry never move.
pub fn export_from_request(
    document: &Path,
    revision: Option<&str>,
    request_path: &Path,
    import_limits: &ImportLimits,
) -> ModelResult<Value> {
    let request_bytes = read_bounded(request_path, MAX_MANIFEST_BYTES, None)?;
    let request: ExportRequest =
        serde_json::from_slice(&request_bytes).map_err(|e| invalid("request", e.to_string()))?;
    validate_request(&request, revision)?;
    if request_bytes.len() as u64 > request.limits.max_request_bytes {
        return Err(budget(
            "max_request_bytes",
            "Request exceeds its declared byte cap",
        ));
    }
    let guard = Guard {
        start: Instant::now(),
        limits: &request.limits,
    };
    guard.check()?;
    let mut admission = Admission::new(request.limits.max_admitted_bytes)?;
    admission.hold(
        mul(request_bytes.len() as u64, 64, "max_admitted_bytes")?,
        "max_admitted_bytes",
    )?;
    // This admits metadata and one decoded asset before any array is loaded. Preserved
    // source verification runs under the export's remaining deadline and cancellation
    // (fresh limits per call), not a restarted default source-hash deadline.
    let preflight = transaction_budget::preflight_revision_with_intent_limits(
        document,
        &request.model,
        import_limits,
        admission.remaining(),
        &child_intent(&request.limits.intent, &guard, admission.remaining())?,
    )?;
    admission.hold(preflight.minimum_load_peak_bytes, "max_admitted_bytes")?;
    guard.check()?;
    let (manifest, record) = store::read_records_with_intent_limits(
        document,
        Some(&request.model.revision),
        import_limits,
        &child_intent(&request.limits.intent, &guard, admission.remaining())?,
    )?;
    if manifest.document_id != request.model.document_id
        || record.revision != request.model.revision
        || manifest
            .revisions
            .get(&record.revision)
            .is_none_or(|r| r.sha256 != request.model.revision_sha256)
    {
        return Err(changed(
            "model",
            "Document identity changed after preflight",
        ));
    }
    let expanded = asset_triangles(&record)?;
    if expanded == 0 || expanded > request.limits.codec.max_triangles as u64 {
        return Err(budget(
            "codec.max_triangles",
            "Expanded source face count is empty or over cap",
        ));
    }
    let expanded_vertices = mul(expanded, 3, "codec.max_vertices")?;
    if expanded_vertices > request.limits.codec.max_vertices as u64
        || expanded_vertices > u32::MAX as u64
    {
        return Err(budget(
            "codec.max_vertices",
            "Flattened export vertex count exceeds cap",
        ));
    }
    // Precharge the exact decoded reopened triangles and their one-mesh
    // check representation before codec output or source checking begins.
    let reopen_resident = mul(expanded, 72, "max_admitted_bytes")?;
    let converted_resident = mul(expanded, 96, "max_admitted_bytes")?;
    admission.transient(
        checked_add(&[reopen_resident, converted_resident], "max_admitted_bytes")?,
        "max_admitted_bytes",
    )?;
    let revision_bytes = read_revision_bytes(document, &request.model, &guard)?;
    let revision_artifact = Artifact {
        path: PathBuf::from("revisions")
            .join(&request.model.revision)
            .join("record.json"),
        sha256: request.model.revision_sha256.clone(),
    };
    let (asset, status) = store::load_document_with_status_with_intent_limits(
        document,
        Some(&request.model.revision),
        import_limits,
        &child_intent(&request.limits.intent, &guard, admission.remaining())?,
    )?;
    guard.check()?;
    // The loaded asset must be the exact bound revision, not whatever the path resolved to.
    if status["document_id"] != request.model.document_id.as_str()
        || status["revision"] != request.model.revision.as_str()
        || status["revision_sha256"] != request.model.revision_sha256.as_str()
    {
        return Err(changed(
            "model",
            "Loaded asset identity differs from the exact export binding",
        ));
    }
    // Explicit scope: triangles are written in stored winding in world space, so a
    // mirroring placement would publish an inside-out solid (and world-scope checks read
    // it as inverted). This export does not rewind mirrored instances.
    if let Some(object) = mirrored_object(&asset) {
        return Err(fail(
            "model_export_mirrored_unsupported",
            "objects.transform",
            format!(
                "Object {object} has a mirroring placement (negative determinant). Checked export does not rewind mirrored instances; declare an explicit unmirrored revision first."
            ),
            2,
        ));
    }

    let mut feature_limits = request.limits.feature.clone();
    feature_limits.max_elapsed_ms = guard.remaining_ms(feature_limits.max_elapsed_ms)?;
    feature_limits.max_working_bytes = feature_limits.max_working_bytes.min(admission.remaining());
    feature_limits.selection.max_bytes = feature_limits
        .selection
        .max_bytes
        .min(feature_limits.max_working_bytes);
    feature_limits.selection.cancellation = request.limits.cancellation.clone();
    admission.hold(feature_limits.max_working_bytes, "max_admitted_bytes")?;
    let resolved =
        feature::resolve_features(document, &record, &request.model, &asset, &feature_limits)?;
    guard.check()?;
    let mut work_remaining = request.limits.max_work_steps;
    let source_report = run_check(
        &asset,
        &request.limits.check,
        &mut work_remaining,
        &mut admission,
        &guard,
        "source",
    )?;
    if source_report.inventory.triangles != expanded {
        return Err(changed(
            "source_check",
            "Source check triangle inventory differs from export",
        ));
    }

    let mut intents = child_intent(&request.limits.intent, &guard, admission.remaining())?;
    // The immutable source reader retains exact bytes; its own total cap is
    // clamped to the outer remaining allowance before any file allocation.
    intents.max_total_bytes = intents.max_total_bytes.min(admission.remaining());
    let source_bytes = intent_store::read_sources(document, &record.intent_sources, &intents)?;
    let source_raw = source_bytes.iter().try_fold(0_u64, |sum, bytes| {
        sum.checked_add(bytes.len() as u64)
            .ok_or_else(|| budget("max_admitted_bytes", "Intent byte count overflow"))
    })?;
    admission.hold(source_raw, "max_admitted_bytes")?;
    let documents: Vec<_> = record
        .intent_sources
        .iter()
        .zip(&source_bytes)
        .map(|(source, bytes)| IntentDocument { source, bytes })
        .collect();
    let feature_intents: Vec<_> = record
        .features
        .iter()
        .map(|feature| FeatureIntent {
            id: &feature.id,
            protect: feature.protect,
            constraints: &feature.constraints,
            source_bindings: &feature.source_bindings,
        })
        .collect();
    let local_count = record.features.iter().try_fold(0_usize, |n, f| {
        n.checked_add(f.constraints.len())
            .ok_or_else(|| budget("intent.max_requirements", "Constraint count overflow"))
    })?;
    if local_count
        .checked_add(request.additional_requirements.len())
        .is_none_or(|n| n > intents.max_requirements)
    {
        return Err(budget(
            "intent.max_requirements",
            "Aggregate requirement count exceeds cap",
        ));
    }
    let mut requirements =
        intent::materialize_constraints(&revision_artifact, &feature_intents, &intents)?;
    requirements.extend(request.additional_requirements.iter().cloned());
    // The materialized plus additional requirements live until they move into the
    // record, and the audit until the end: both are held, not just peaked.
    let requirements_reserve =
        transaction_budget::json_reserve(&requirements, request.limits.max_output_bytes)?;
    admission.hold(requirements_reserve.peak_bytes, "max_admitted_bytes")?;
    let audit = intent::verify_intent(
        &revision_artifact,
        &revision_bytes,
        &documents,
        &feature_intents,
        &requirements,
        &intents,
    )?;
    admission.transient(audit.admitted_peak_bytes, "max_admitted_bytes")?;
    let audit_reserve = transaction_budget::json_reserve(&audit, request.limits.max_output_bytes)?;
    admission.hold(audit_reserve.peak_bytes, "max_admitted_bytes")?;
    if requirements.is_empty()
        && (audit.source_feature_bindings != 0
            || record
                .features
                .iter()
                .any(|f| f.protect || !f.constraints.is_empty()))
    {
        return Err(fail(
            "intent_lost",
            "requirements",
            "Zero requirements cannot represent a nonempty intent inventory",
            1,
        ));
    }
    guard.check()?;

    // Publication creates a private stage only after source admission and
    // qualification. It never holds the model lock while checks or encoding run.
    let stage = ExportStage::new(
        document,
        &request.model,
        import_limits,
        request.limits.max_exports,
        || guard.check(),
    )?;
    let request_file = stage_bytes(
        stage.stage(),
        "request.json",
        &request_bytes,
        request.limits.max_output_bytes,
    )?;
    let mut output_used = request_bytes.len() as u64;
    let implementation = requests::implementation_sha256()?;
    let source_sidecar = SourceCheckSidecar {
        model: &request.model,
        implementation_sha256: &implementation,
        checks: &source_report,
    };
    let source_check_file = stage_json(
        stage.stage(),
        "source-check.json",
        &source_sidecar,
        output_room(request.limits.max_output_bytes, output_used)?,
        &mut admission,
        &guard,
        true, // the report is held by run_check
    )?;
    count_output(
        &mut output_used,
        &source_check_file,
        request.limits.max_output_bytes,
    )?;

    let output_path = stage.stage().join(member_name(request.format));
    let mut sink = OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .open(&output_path)
        .map_err(|e| io(&output_path, e))?;
    let codec_limits = child_codec(
        &request.limits.codec,
        &guard,
        admission.remaining(),
        output_room(request.limits.max_output_bytes, output_used)?,
    )?;
    // 3MF: carry every directly mapped feature as a named triangle set over the exporter's
    // triangle order. The runs come from the same feature-map builder as the sidecar and are
    // re-derived from the final map and from the reopened bytes below.
    let triangle_sets = if request.format == CodecFormat::Plain3mf {
        let ranges = codec::plan_ranges(&asset, &codec_limits)?;
        let total: u64 = ranges.iter().map(|r| r.face_count).sum();
        let provisional = ExportIdentity {
            format: format_name(request.format).into(),
            sha256: "0".repeat(64),
            byte_length: 1,
            triangles: total,
        };
        let mut set_limits = request.limits.feature_map.clone();
        set_limits.max_elapsed_ms = guard.remaining_ms(set_limits.max_elapsed_ms)?;
        set_limits.max_bytes = set_limits.max_bytes.min(admission.remaining());
        set_limits.cancellation = request.limits.cancellation.clone();
        let planned = feature_map::build_feature_map(
            &record,
            &request.model,
            &asset,
            &ranges,
            &provisional,
            &resolved,
            &set_limits,
        )?;
        triangle_sets_of(&planned)
    } else {
        Vec::new()
    };
    let written =
        codec::write_with_sets(&asset, request.format, &mut sink, &codec_limits, &triangle_sets)?;
    sink.sync_all().map_err(|e| io(&output_path, e))?;
    drop(sink);
    guard.check()?;
    let size = fs::metadata(&output_path)
        .map_err(|e| io(&output_path, e))?
        .len();
    if size != written.bytes_written {
        return Err(changed(
            "mesh",
            "Encoded file length differs from codec declaration",
        ));
    }
    output_used = checked_add(&[output_used, size], "max_output_bytes")?;
    if output_used > request.limits.max_output_bytes {
        return Err(budget(
            "max_output_bytes",
            "Encoded mesh exhausted aggregate output cap",
        ));
    }
    if request.attribute_loss == AttributeLossPolicy::RequireNone
        && written.losses != codec::AttributeLoss::default()
    {
        return Err(fail(
            "model_export_attribute_loss",
            "attribute_loss",
            "Export format discards source attributes under require_none policy",
            1,
        ));
    }
    let decode_bytes = checked_add(&[size, reopen_resident], "max_admitted_bytes")?;
    admission.transient(decode_bytes, "max_admitted_bytes")?;
    let mut reopen_limits = child_codec(
        &request.limits.codec,
        &guard,
        admission.remaining(),
        request.limits.max_output_bytes,
    )?;
    reopen_limits.max_input_bytes = reopen_limits.max_input_bytes.min(size);
    let reopened = codec::reopen_file(&output_path, request.format, &reopen_limits)?;
    if evidence::digest(&output_path).map_err(|e| io(&output_path, e))? != reopened.bytes_sha256 {
        return Err(changed(
            "mesh",
            "Actual staged bytes changed after codec reopen",
        ));
    }
    let original_bounds = compare_reopened(
        &asset,
        &written,
        &reopened,
        request.format,
        request.max_stl_position_error_mm,
        &guard,
    )?;
    admission.hold(reopen_resident, "max_admitted_bytes")?;
    admission.transient(converted_resident, "max_admitted_bytes")?;
    let reopened_model = reopened_asset(&reopened, &guard)?;
    // The decoded export is an intentionally unindexed triangle soup. Its
    // vertices obey the explicit flattened codec cap; import_limits admitted
    // the source's indexed native document.
    let mut reopened_validation = import_limits.clone();
    reopened_validation.max_vertices = codec_limits.max_vertices;
    reopened_validation.max_triangles = codec_limits.max_triangles;
    reopened_validation.max_objects = 1;
    reopened_validation.max_decoded_bytes = codec_limits.max_decoded_bytes;
    validate_asset(&reopened_model, &reopened_validation)?;
    admission.hold(converted_resident, "max_admitted_bytes")?;
    let reopened_report = run_check(
        &reopened_model,
        &request.limits.check,
        &mut work_remaining,
        &mut admission,
        &guard,
        "reopened",
    )?;
    if reopened_report.inventory.triangles != written.triangle_count {
        return Err(changed(
            "reopened_check",
            "Reopened check triangle inventory differs from export",
        ));
    }
    drop(reopened_model);
    let mesh_file = Artifact {
        path: output_path,
        sha256: reopened.bytes_sha256.clone(),
    };
    let mesh_relative = future_artifact(&stage, &mesh_file)?;
    let reopened_sidecar = ReopenedCheckSidecar {
        mesh: &mesh_relative,
        implementation_sha256: &implementation,
        checks: &reopened_report,
    };
    let reopened_check_file = stage_json(
        stage.stage(),
        "reopened-check.json",
        &reopened_sidecar,
        output_room(request.limits.max_output_bytes, output_used)?,
        &mut admission,
        &guard,
        true, // the report is held by run_check
    )?;
    count_output(
        &mut output_used,
        &reopened_check_file,
        request.limits.max_output_bytes,
    )?;

    let mut map_limits = request.limits.feature_map.clone();
    map_limits.max_elapsed_ms = guard.remaining_ms(map_limits.max_elapsed_ms)?;
    map_limits.max_bytes = map_limits.max_bytes.min(admission.remaining());
    map_limits.cancellation = request.limits.cancellation.clone();
    let identity = ExportIdentity {
        format: format_name(request.format).into(),
        sha256: reopened.bytes_sha256.clone(),
        byte_length: size,
        triangles: written.triangle_count,
    };
    let map = feature_map::build_feature_map(
        &record,
        &request.model,
        &asset,
        &written.object_ranges,
        &identity,
        &resolved,
        &map_limits,
    )?;
    admission.hold(map.retained_bytes, "max_admitted_bytes")?;
    if request.format == CodecFormat::Plain3mf
        && (triangle_sets_of(&map) != triangle_sets || reopened.triangle_sets != triangle_sets)
    {
        return Err(changed(
            "triangle_sets",
            "3MF triangle sets differ from the feature map or did not reopen identically",
        ));
    }
    for feature in &map.features {
        if let feature_map::ExportMapping::Unresolved { .. } = &feature.mapping {
            let required = requirements
                .iter()
                .any(|r| r.feature_ids.iter().any(|id| id == &feature.feature_id));
            if feature.protect || required {
                return Err(fail(
                    "model_export_feature_unresolved",
                    "feature_map",
                    format!(
                        "Required or protected feature {} has no exact export mapping",
                        feature.feature_id
                    ),
                    1,
                ));
            }
        }
    }
    let map_file = stage_json(
        stage.stage(),
        "feature-map.json",
        &map,
        output_room(request.limits.max_output_bytes, output_used)?,
        &mut admission,
        &guard,
        true, // held above as map.retained_bytes
    )?;
    count_output(&mut output_used, &map_file, request.limits.max_output_bytes)?;
    let codec_reserve =
        transaction_budget::json_reserve(&written, request.limits.max_output_bytes)?;
    admission.transient(codec_reserve.peak_bytes, "max_admitted_bytes")?;
    let codec_value =
        serde_json::to_value(&written).map_err(|e| invalid("codec", e.to_string()))?;
    admission.hold(codec_reserve.peak_bytes, "max_admitted_bytes")?;
    // A second, Value-shaped copy of the audit lives in the record.
    admission.transient(audit_reserve.peak_bytes, "max_admitted_bytes")?;
    let intent_value =
        serde_json::to_value(&audit).map_err(|e| invalid("intent_audit", e.to_string()))?;
    admission.hold(audit_reserve.peak_bytes, "max_admitted_bytes")?;
    let mut record = ExportRecord {
        schema: EXPORT_SCHEMA.into(),
        model: request.model.clone(),
        source_revision: revision_artifact,
        request: future_artifact(&stage, &request_file)?,
        mesh: mesh_relative,
        format: format_name(request.format).into(),
        triangles: written.triangle_count,
        geometry_sha256: reopened.geometry_sha256.clone(),
        bounds_mm: reopened.bounds_mm,
        source_check: future_artifact(&stage, &source_check_file)?,
        reopened_check: future_artifact(&stage, &reopened_check_file)?,
        feature_map: future_artifact(&stage, &map_file)?,
        codec: codec_value,
        intent_audit: intent_value,
        requirements,
        implementation_sha256: implementation,
        resource: json!({
            "admitted_peak_bytes": 0,
            "admission_kind": "conservative_estimate_not_rss",
            "check_work_steps": request.limits.max_work_steps - work_remaining,
            "max_admitted_bytes": request.limits.max_admitted_bytes,
            "max_work_steps": request.limits.max_work_steps,
            "source_original_bounds_mm": original_bounds,
        }),
        manufacturing_checks: "unchecked".into(),
    };
    let record_reserve = transaction_budget::json_reserve(
        &record,
        output_room(request.limits.max_output_bytes, output_used)?,
    )?;
    admission.transient(
        checked_add(&[record_reserve.peak_bytes, 64], "max_admitted_bytes")?,
        "max_admitted_bytes",
    )?;
    record.resource["admitted_peak_bytes"] = json!(admission.peak);
    let record_file = stage_json(
        stage.stage(),
        "record.json",
        &record,
        output_room(request.limits.max_output_bytes, output_used)?,
        &mut admission,
        &guard,
        false,
    )?;
    count_output(
        &mut output_used,
        &record_file,
        request.limits.max_output_bytes,
    )?;
    let published = stage.finish(
        &[
            request_file,
            mesh_file,
            source_check_file,
            reopened_check_file,
            map_file,
            record_file,
        ],
        import_limits,
        request.limits.max_output_bytes,
        || guard.check(),
    )?;
    Ok(json!({
        "record": published,
        "model": request.model,
        "format": format_name(request.format),
        "triangles": written.triangle_count,
        "source_checks": "clear",
        "reopened_checks": "clear",
        "manufacturing_checks": "unchecked",
        "resource": record.resource,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn one_face() -> ModelAsset {
        ModelAsset {
            meshes: vec![Mesh {
                id: "triangle".into(),
                positions: vec![[0.1, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
            objects: vec![ModelObject {
                id: "object".into(),
                name: "object".into(),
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

    fn closed_box() -> ModelAsset {
        let positions = (0..8)
            .map(|i| {
                [
                    if i & 1 == 0 { 0.0 } else { 1.0 },
                    if i & 2 == 0 { 0.0 } else { 1.0 },
                    if i & 4 == 0 { 0.0 } else { 1.0 },
                ]
            })
            .collect();
        let triangles = vec![
            [0, 2, 3],
            [0, 3, 1],
            [4, 5, 7],
            [4, 7, 6],
            [0, 1, 5],
            [0, 5, 4],
            [2, 6, 7],
            [2, 7, 3],
            [0, 4, 6],
            [0, 6, 2],
            [1, 3, 7],
            [1, 7, 5],
        ];
        let mut asset = one_face();
        asset.meshes[0].positions = positions;
        asset.meshes[0].triangles = triangles;
        asset.meshes[0].face_materials = vec![None; 12];
        asset
    }

    #[test]
    fn native_world_checks_clear_source_and_actual_reopened_box() {
        let source = closed_box();
        let options = ExportLimits::default().check;
        let source_report = check::check_asset(&source, &options).unwrap();
        check_clear(&source_report, "source").unwrap();
        let mut sink = Cursor::new(Vec::new());
        codec::write(
            &source,
            CodecFormat::BinaryStl,
            &mut sink,
            &CodecLimits::default(),
        )
        .unwrap();
        let reopened = codec::reopen_bytes(
            sink.get_ref(),
            CodecFormat::BinaryStl,
            &CodecLimits::default(),
        )
        .unwrap();
        let limits = ExportLimits::default();
        let guard = Guard {
            start: Instant::now(),
            limits: &limits,
        };
        let restored = reopened_asset(&reopened, &guard).unwrap();
        let reopened_report = check::check_asset(&restored, &options).unwrap();
        check_clear(&reopened_report, "reopened").unwrap();
        let mut damaged = restored;
        damaged.meshes[0].triangles.pop();
        damaged.meshes[0].face_materials.pop();
        let failed = check::check_asset(&damaged, &options).unwrap();
        assert_eq!(
            check_clear(&failed, "reopened").unwrap_err().code,
            "model_export_geometry_failed"
        );
    }

    #[test]
    fn actual_codec_bytes_reopen_to_each_original_world_corner() {
        let source = one_face();
        let limits = CodecLimits::default();
        let export_limits = ExportLimits::default();
        let guard = Guard {
            start: Instant::now(),
            limits: &export_limits,
        };
        for format in [CodecFormat::BinaryStl, CodecFormat::Plain3mf] {
            let mut sink = Cursor::new(Vec::new());
            let written = codec::write(&source, format, &mut sink, &limits).unwrap();
            let reopened = codec::reopen_bytes(sink.get_ref(), format, &limits).unwrap();
            compare_reopened(&source, &written, &reopened, format, Some(0.001), &guard).unwrap();
            let mut wrong = reopened;
            wrong.triangles[0][1][1] += 0.25;
            let error = compare_reopened(&source, &written, &wrong, format, Some(0.001), &guard)
                .unwrap_err();
            assert_eq!(error.code, "model_artifact_changed");
            assert_eq!(error.field.as_deref(), Some("mesh"));
        }
    }

    #[test]
    fn stl_rounding_requires_declared_error_allowance() {
        let source = one_face();
        let limits = CodecLimits::default();
        let export_limits = ExportLimits::default();
        let guard = Guard {
            start: Instant::now(),
            limits: &export_limits,
        };
        let mut sink = Cursor::new(Vec::new());
        let written = codec::write(&source, CodecFormat::BinaryStl, &mut sink, &limits).unwrap();
        let reopened =
            codec::reopen_bytes(sink.get_ref(), CodecFormat::BinaryStl, &limits).unwrap();
        let error = compare_reopened(
            &source,
            &written,
            &reopened,
            CodecFormat::BinaryStl,
            Some(0.0),
            &guard,
        )
        .unwrap_err();
        assert_eq!(error.code, "model_export_position_error");
        assert_eq!(error.field.as_deref(), Some("max_stl_position_error_mm"));
    }

    #[test]
    fn stopped_checks_are_budget_refusals_and_real_defects_stay_geometry_failures() {
        let limits = ExportLimits::default();
        let guard = Guard {
            start: Instant::now(),
            limits: &limits,
        };
        let options = &limits.check;
        let mut admission = Admission::new(limits.max_admitted_bytes).unwrap();
        // Too little shared check work to finish: the geometry was never judged.
        let mut work = 5;
        let e = run_check(
            &closed_box(),
            options,
            &mut work,
            &mut admission,
            &guard,
            "source",
        )
        .unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code, e.field.as_deref()),
            ("model_export_budget_exceeded", 2, Some("max_work_steps"))
        );
        assert!(work <= 5);
        // The same kind of partial report, classified directly, is a budget stop too.
        let (partial, observed) = check::check_asset_observed(&closed_box(), options, 11);
        assert!(observed.aggregate_exhausted);
        let e = check_clear(&partial.unwrap(), "source").unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("model_export_budget_exceeded", 2)
        );
        // An open box with ample work is a real geometric failure.
        let mut open = closed_box();
        open.meshes[0].triangles.pop();
        open.meshes[0].face_materials.pop();
        let mut work = limits.max_work_steps;
        let e = run_check(&open, options, &mut work, &mut admission, &guard, "source").unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.exit_code),
            ("model_export_geometry_failed", 1)
        );
        // A clear box passes, and its report stays held for the rest of the export.
        let before = admission.retained;
        let report = run_check(
            &closed_box(),
            options,
            &mut work,
            &mut admission,
            &guard,
            "source",
        )
        .unwrap();
        assert_eq!(report.verdict, Verdict::Clear);
        assert!(admission.retained > before);
    }

    #[test]
    fn intersection_index_is_bounded_by_the_one_admitted_check_allowance() {
        let limits = ExportLimits::default();
        let guard = Guard {
            start: Instant::now(),
            limits: &limits,
        };
        let requested = limits
            .check
            .intersections
            .as_ref()
            .unwrap()
            .limits
            .max_bytes;
        assert!(requested > 4096);
        let child = child_check(&limits.check, &guard, 4096).unwrap();
        assert_eq!(child.limits.max_bytes, 4096);
        assert!(child.intersections.as_ref().unwrap().limits.max_bytes <= 4096);
    }

    #[test]
    fn staged_json_is_buffered_exact_and_charged_once() {
        let dir = std::env::temp_dir().join(format!("fm05-stage-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let limits = ExportLimits::default();
        let guard = Guard {
            start: Instant::now(),
            limits: &limits,
        };
        let value: Vec<u64> = (0..200_000).collect();
        let expected = serde_json::to_vec(&value).unwrap();
        let mut admission = Admission::new(limits.max_admitted_bytes).unwrap();
        let held = stage_json(
            &dir,
            "held.json",
            &value,
            1 << 24,
            &mut admission,
            &guard,
            false,
        )
        .unwrap();
        let after_held = admission.retained;
        assert!(after_held > 0);
        let shared = stage_json(
            &dir,
            "shared.json",
            &value,
            1 << 24,
            &mut admission,
            &guard,
            true,
        )
        .unwrap();
        assert_eq!(
            admission.retained, after_held,
            "a value held elsewhere is not charged twice"
        );
        assert!(admission.peak >= after_held + STAGE_BUFFER_BYTES as u64);
        for item in [&held, &shared] {
            assert_eq!(fs::read(&item.path).unwrap(), expected);
            assert_eq!(item.sha256, evidence::digest_bytes(&expected));
        }
        // An existing member is never replaced.
        let e = stage_json(
            &dir,
            "held.json",
            &value,
            1 << 24,
            &mut admission,
            &guard,
            false,
        )
        .unwrap_err();
        assert_eq!(e.exit_code, 4);
        assert_eq!(fs::read(&held.path).unwrap(), expected);
        // A value beyond the member allowance is refused before any file is created.
        assert!(
            stage_json(
                &dir,
                "big.json",
                &value,
                1024,
                &mut admission,
                &guard,
                false
            )
            .is_err()
        );
        assert!(!dir.join("big.json").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mirrored_placements_are_refused_explicitly_and_scaled_or_rotated_ones_are_not() {
        let mut asset = closed_box();
        assert_eq!(mirrored_object(&asset), None);
        // The raw determinant underflows; the scaled sign stays positive.
        let tiny = 1e-200;
        asset.objects[0].transform = [
            [tiny, 0., 0., 5.],
            [0., tiny, 0., 0.],
            [0., 0., tiny, 0.],
            [0., 0., 0., 1.],
        ];
        assert_eq!(mirrored_object(&asset), None);
        asset.objects[0].transform[0][0] = -tiny;
        assert_eq!(mirrored_object(&asset), Some(0));
        // A quarter turn about Z (det +1) is not a mirror; swapping X and Y (det -1) is.
        asset.objects[0].transform = [
            [0., -1., 0., 0.],
            [1., 0., 0., 0.],
            [0., 0., 1., 0.],
            [0., 0., 0., 1.],
        ];
        assert_eq!(mirrored_object(&asset), None);
        asset.objects[0].transform[0][1] = 1.0;
        assert_eq!(mirrored_object(&asset), Some(0));
    }

    #[test]
    fn aggregate_admission_and_scope_refuse_before_work() {
        let mut admission = Admission::new(100).unwrap();
        admission.hold(60, "max_admitted_bytes").unwrap();
        admission.transient(40, "max_admitted_bytes").unwrap();
        assert_eq!(admission.peak, 100);
        assert_eq!(
            admission
                .transient(41, "max_admitted_bytes")
                .unwrap_err()
                .code,
            "model_export_budget_exceeded"
        );
        let mut request = ExportRequest {
            schema: REQUEST_SCHEMA.into(),
            model: ModelBinding {
                document_id: "00000000-0000-4000-8000-000000000001".into(),
                revision: "r0001".into(),
                revision_sha256: "a".repeat(64),
            },
            format: CodecFormat::BinaryStl,
            attribute_loss: AttributeLossPolicy::AllowReported,
            max_stl_position_error_mm: Some(0.0),
            additional_requirements: vec![],
            limits: ExportLimits::default(),
        };
        validate_request(&request, Some("r0001")).unwrap();
        request.limits.check.scope = ShellScope::PerObject;
        assert_eq!(
            validate_request(&request, None)
                .unwrap_err()
                .field
                .as_deref(),
            Some("limits.check")
        );
        request.limits.check.scope = ShellScope::World;
        request.max_stl_position_error_mm = None;
        assert_eq!(
            validate_request(&request, None)
                .unwrap_err()
                .field
                .as_deref(),
            Some("max_stl_position_error_mm")
        );
        request.max_stl_position_error_mm = Some(0.0);
        assert_eq!(
            validate_request(&request, Some("r0002"))
                .unwrap_err()
                .exit_code,
            5
        );
    }
}
